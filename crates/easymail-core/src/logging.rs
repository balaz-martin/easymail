//! Structured logging for the EasyMail core (specification section 16).
//!
//! Every log line is one JSON object containing: `timestamp`, `severity`,
//! `component`, `event_code`, `correlation_id`, `message` and optional
//! `params`.
//!
//! Security rules (specification sections 16 and 30.7):
//! * Passwords, OAuth tokens, message bodies and subjects are never logged.
//! * `LogEvent::add_param` rejects parameter names that look like secret
//!   carriers or message metadata (subject, body, sender, recipient, ...)
//!   instead of silently dropping them, so a caller cannot accidentally leak
//!   protected data through a misspelled key.
//! * Values are NOT inspected; callers must pass only safe values.
//!
//! Stage 1 prototype: logs to a pluggable sink (stderr by default).
//! Production adds rotation and a size limit (specification section 16).

use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{CoreError, CoreResult};

/// Substrings that mark a parameter key as a potential secret carrier or as
/// protected message metadata. Matching is case-insensitive and
/// substring-based, so `api_token`, `X-Auth-Token`, `Subject` and `body_html`
/// are all rejected.
pub const SENSITIVE_KEY_MARKERS: &[&str] = &[
    // Secrets (specification sections 16 and 30.7).
    "password",
    "passwd",
    "token",
    "secret",
    "authorization",
    "credential",
    "api_key",
    "apikey",
    "private_key",
    // Message content and identity metadata are never logged by default
    // (specification section 16: bodies and subjects are not logged).
    "subject",
    "body",
    "content",
    "text_body",
    "sender",
    "recipient",
];

/// Returns true if the key looks like it could carry a secret or protected
/// message metadata.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEY_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Minimum severities, ordered from least to most severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Canonical lowercase name used in the serialized log line.
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            _ => Err(format!("unknown log level: {s}")),
        }
    }
}

impl Serialize for LogLevel {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for LogLevel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        LogLevel::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// One structured log record. Contains only safe, non-secret data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub timestamp: String,
    pub severity: LogLevel,
    pub component: String,
    pub event_code: String,
    pub correlation_id: String,
    pub message: String,
    pub params: Map<String, Value>,
}

impl LogEvent {
    /// Create a log event with the current UTC timestamp and no params.
    pub fn new(
        severity: LogLevel,
        component: impl Into<String>,
        event_code: impl Into<String>,
        correlation_id: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            timestamp: chrono::Utc::now().to_rfc3339(),
            severity,
            component: component.into(),
            event_code: event_code.into(),
            correlation_id: correlation_id.into(),
            message: message.into(),
            params: Map::new(),
        }
    }

    /// Add a safe supplemental parameter.
    ///
    /// Rejects keys that look like secret carriers or message metadata
    /// instead of silently dropping them, so a misspelled key cannot leak
    /// a secret, a subject or a body.
    pub fn add_param(&mut self, key: impl Into<String>, value: impl Serialize) -> CoreResult<()> {
        let key = key.into();
        if is_sensitive_key(&key) {
            return Err(CoreError::new(
                "INTERNAL_ERROR",
                "log.sensitive_key_rejected",
            ));
        }
        let value = serde_json::to_value(value)
            .map_err(|_| CoreError::new("INTERNAL_ERROR", "log.serialization_failed"))?;
        self.params.insert(key, value);
        Ok(())
    }
}

/// Destination for serialized log lines.
pub trait LogSink: Send + Sync {
    fn write(&self, line: &str);
}

/// Writes each log line to stderr.
pub struct StderrSink;

impl LogSink for StderrSink {
    fn write(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// Emits log events at or above the configured severity.
pub struct Logger {
    level: LogLevel,
    sink: Arc<dyn LogSink>,
}

impl Logger {
    /// Create a logger writing to stderr.
    pub fn new(level: LogLevel) -> Self {
        Self::with_sink(level, Arc::new(StderrSink))
    }

    /// Create a logger with an explicit sink (used by tests).
    pub fn with_sink(level: LogLevel, sink: Arc<dyn LogSink>) -> Self {
        Self { level, sink }
    }

    /// Minimum severity that will be emitted.
    pub fn level(&self) -> LogLevel {
        self.level
    }

    /// Emit the event if its severity reaches the logger level.
    /// Never panics: serialization failure is logged as a safe fallback line.
    pub fn log(&self, event: &LogEvent) {
        if event.severity < self.level {
            return;
        }
        match serde_json::to_string(event) {
            Ok(line) => self.sink.write(&line),
            Err(_) => {
                let fallback = serde_json::json!({
                    "timestamp": chrono::Utc::now().to_rfc3339(),
                    "severity": "error",
                    "component": "core",
                    "event_code": "log.serialization_failed",
                    "correlation_id": "",
                    "message": "log event could not be serialized",
                    "params": {},
                });
                self.sink.write(&fallback.to_string());
            }
        }
    }
}
