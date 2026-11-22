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
//! Sinks: stderr, or `RotatingFileSink` (the application's log files, with
//! rotation and a total size limit, specification section 16).

use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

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
    SENSITIVE_KEY_MARKERS.iter().any(|marker| lower.contains(marker))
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
            return Err(CoreError::new("INTERNAL_ERROR", "log.sensitive_key_rejected"));
        }
        let value =
            serde_json::to_value(value).map_err(|_| CoreError::new("INTERNAL_ERROR", "log.serialization_failed"))?;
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

/// Writes lines to `dir/easymail.log`. When the next line would make the file
/// larger than `max_bytes`, it becomes `easymail.1.log` (older ones move up)
/// and only `keep` rotated files are kept, so the logs never take more than
/// about `(keep + 1) * max_bytes`. Write errors are ignored: logging must
/// never make an operation fail.
pub struct RotatingFileSink {
    dir: PathBuf,
    max_bytes: u64,
    keep: usize,
    lock: Mutex<()>,
}

impl RotatingFileSink {
    pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024;
    pub const DEFAULT_KEEP: usize = 5;

    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64, keep: usize) -> Self {
        Self { dir: dir.into(), max_bytes: max_bytes.max(1), keep, lock: Mutex::new(()) }
    }

    /// The application's log files in `dir` with the default limits.
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self::new(dir, Self::DEFAULT_MAX_BYTES, Self::DEFAULT_KEEP)
    }

    fn path(&self, n: usize) -> PathBuf {
        if n == 0 { self.dir.join("easymail.log") } else { self.dir.join(format!("easymail.{n}.log")) }
    }

    fn rotate(&self) {
        let _ = std::fs::remove_file(self.path(self.keep));
        for n in (0..self.keep).rev() {
            let from = self.path(n);
            if from.exists() {
                let _ = std::fs::rename(&from, self.path(n + 1));
            }
        }
        if self.keep == 0 {
            let _ = std::fs::remove_file(self.path(0));
        }
    }

    /// The last `max_lines` lines, oldest first, from the current and rotated files.
    pub fn recent_lines(&self, max_lines: usize) -> Vec<String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<String> = Vec::new();
        for n in 0..=self.keep {
            if out.len() >= max_lines {
                break;
            }
            let Ok(text) = std::fs::read_to_string(self.path(n)) else { continue };
            let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
            let take = (max_lines - out.len()).min(lines.len());
            let mut newest: Vec<String> = lines.split_off(lines.len() - take);
            newest.extend(out);
            out = newest;
        }
        out
    }
}

impl LogSink for RotatingFileSink {
    fn write(&self, line: &str) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::create_dir_all(&self.dir);
        let size = std::fs::metadata(self.path(0)).map(|m| m.len()).unwrap_or(0);
        if size > 0 && size + line.len() as u64 + 1 > self.max_bytes {
            self.rotate();
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.path(0)) {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Mask e-mail addresses: `jan.novak@firma.cz` → `j…@firma.cz`. Applied to
/// account identifiers in log lines and to everything a diagnostic report shows.
pub fn mask_emails(text: &str) -> String {
    let is_local = |c: char| c.is_ascii_alphanumeric() || "._%+-".contains(c);
    let is_domain = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' && i + 1 < chars.len() && is_domain(chars[i + 1]) {
            // Walk back over the local part already copied to `out`.
            let mut start = i;
            while start > 0 && is_local(chars[start - 1]) {
                start -= 1;
            }
            if start < i {
                let local_len = i - start;
                for _ in 0..local_len {
                    out.pop();
                }
                out.push(chars[start]);
                if local_len > 1 {
                    out.push('…');
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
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
