//! Tests for structured logging (specification section 16).

use std::sync::{Arc, Mutex};

use easymail_core::logging::{LogEvent, LogLevel, LogSink, Logger, RotatingFileSink, is_sensitive_key, mask_emails};

#[test]
fn emails_are_masked_and_other_text_kept() {
    assert_eq!(mask_emails("účet=acc:jan.novak@firma.cz ok"), "účet=acc:j…@firma.cz ok");
    assert_eq!(mask_emails("a@b.cz, x"), "a@b.cz, x");
    assert_eq!(mask_emails("bez adresy @ nic"), "bez adresy @ nic");
}

#[test]
fn file_sink_rotates_and_keeps_a_bounded_number_of_files() {
    let dir = std::env::temp_dir().join(format!("easymail-log-test-{}", uuid::Uuid::new_v4()));
    let sink = RotatingFileSink::new(&dir, 100, 2);
    for i in 0..40 {
        sink.write(&format!("radek {i:02} {}", "x".repeat(20)));
    }
    let files: Vec<String> =
        std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    assert_eq!(files.len(), 3, "current + 2 rotated: {files:?}");
    for f in &files {
        assert!(std::fs::metadata(dir.join(f)).unwrap().len() <= 100, "{f} too large");
    }
    let recent = sink.recent_lines(5);
    assert_eq!(recent.len(), 5);
    assert!(recent.last().unwrap().starts_with("radek 39"), "{recent:?}");
    assert!(recent[0].starts_with("radek 35"), "oldest first: {recent:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Test sink that captures every serialized line.
#[derive(Default)]
struct CapturingSink {
    lines: Mutex<Vec<String>>,
}

impl CapturingSink {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl LogSink for CapturingSink {
    fn write(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_string());
    }
}

#[test]
fn log_event_serializes_all_required_fields() {
    let evt = LogEvent::new(LogLevel::Info, "core", "core.start", "corr-1", "started");
    let json = serde_json::to_string(&evt).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();

    for key in ["timestamp", "severity", "component", "event_code", "correlation_id", "message", "params"] {
        assert!(value.get(key).is_some(), "missing field {key} in {json}");
    }

    assert_eq!(value["severity"], "info");
    assert_eq!(value["component"], "core");
    assert_eq!(value["event_code"], "core.start");
    assert_eq!(value["correlation_id"], "corr-1");
    assert_eq!(value["message"], "started");
    assert_eq!(value["params"], serde_json::json!({}));

    let timestamp = value["timestamp"].as_str().unwrap();
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .unwrap_or_else(|_| panic!("timestamp must be RFC3339: {timestamp}"));
}

#[test]
fn sensitive_param_keys_are_rejected_not_silently_dropped() {
    for key in [
        // Secrets.
        "password",
        "Password",
        "api_token",
        "Authorization",
        "x-credential",
        "private_key",
        "refresh_token",
        "client_secret",
        // Message content and identity metadata (section 16).
        "Subject",
        "subject",
        "body",
        "Body",
        "message_body",
        "body_html",
        "content",
        "Content-Type",
        "sender",
        "Sender",
        "recipient",
        "recipients",
    ] {
        assert!(is_sensitive_key(key), "key must be treated as sensitive: {key}");

        let mut evt = LogEvent::new(LogLevel::Warn, "core", "core.test", "c", "m");
        let result = evt.add_param(key, "value");
        assert!(result.is_err(), "add_param must reject key: {key}");
        assert!(evt.params.is_empty(), "rejected param must not be stored: {key}");
    }
}

#[test]
fn safe_params_are_kept_and_serialized() {
    let mut evt = LogEvent::new(LogLevel::Info, "sync", "sync.folder", "corr-2", "folder synced");
    evt.add_param("folder", "Inbox").unwrap();
    evt.add_param("account_id", "acct-1").unwrap();

    let json = serde_json::to_string(&evt).unwrap();
    assert!(json.contains("Inbox"), "{json}");
    assert!(json.contains("acct-1"), "{json}");
    assert!(!json.to_lowercase().contains("password"), "log line must not contain a password: {json}");
}

#[test]
fn logger_suppresses_below_configured_level() {
    let sink = Arc::new(CapturingSink::default());
    let logger = Logger::with_sink(LogLevel::Warn, sink.clone());

    logger.log(&LogEvent::new(LogLevel::Debug, "core", "core.debug", "c", "debug"));
    logger.log(&LogEvent::new(LogLevel::Info, "core", "core.info", "c", "info"));
    logger.log(&LogEvent::new(LogLevel::Warn, "core", "core.warn", "c", "warn"));
    logger.log(&LogEvent::new(LogLevel::Error, "core", "core.error", "c", "error"));

    let lines = sink.lines();
    assert_eq!(lines.len(), 2, "expected only Warn and Error lines, got: {lines:?}");
    assert!(
        lines.iter().all(|l| !l.contains("core.debug") && !l.contains("core.info")),
        "lower severities must be suppressed: {lines:?}"
    );
}

#[test]
fn sensitive_key_detection_is_case_insensitive() {
    // Secrets.
    assert!(is_sensitive_key("PASSWORD"));
    assert!(is_sensitive_key("X-Auth-Token"));
    assert!(is_sensitive_key("APIKey"));

    // Message content and identity metadata (section 16).
    assert!(is_sensitive_key("Subject"));
    assert!(is_sensitive_key("BODY"));
    assert!(is_sensitive_key("Sender"));
    assert!(is_sensitive_key("Recipient"));

    // Safe operational keys.
    assert!(!is_sensitive_key("folder"));
    assert!(!is_sensitive_key("message_id"));
    assert!(!is_sensitive_key("unread_count"));
    assert!(!is_sensitive_key("account_id"));
}

#[test]
fn log_line_never_contains_subject_or_body_param() {
    let sink = Arc::new(CapturingSink::default());
    let logger = Logger::with_sink(LogLevel::Info, sink.clone());

    let mut evt = LogEvent::new(LogLevel::Info, "mail", "mail.open", "corr-3", "opened");
    assert!(evt.add_param("subject", "secret subject").is_err());
    assert!(evt.add_param("body", "secret body").is_err());
    evt.add_param("folder", "Inbox").unwrap();

    logger.log(&evt);

    let lines = sink.lines();
    assert_eq!(lines.len(), 1, "expected exactly one line: {lines:?}");
    let lower = lines[0].to_lowercase();
    assert!(!lower.contains("secret subject"), "subject leaked: {}", lines[0]);
    assert!(!lower.contains("secret body"), "body leaked: {}", lines[0]);
}
