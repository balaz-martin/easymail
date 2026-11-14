//! Integration tests for Stage 0: safe event delivery and shutdown.

use easymail_core::{CommandDto, CoreConfig, EasyMailCore, EventEnvelope, QueryDto};

#[test]
fn test_event_envelope_schema() {
    let evt = EventEnvelope::new("test.event", Some("req-123".to_string()));
    assert_eq!(evt.schema_version, 1);
    assert!(!evt.event_id.is_empty());
    assert_eq!(evt.request_id.as_deref(), Some("req-123"));
    assert!(evt.account_id.is_none());
    assert!(!evt.occurred_at.is_empty());
    assert_eq!(evt.event_type, "test.event");

    // Verify serialization includes all required fields per section 3.4
    let json = serde_json::to_string(&evt).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(value.get("schema_version").is_some());
    assert!(value.get("event_id").is_some());
    assert!(value.get("request_id").is_some());
    assert!(value.get("account_id").is_some());
    assert!(value.get("occurred_at").is_some());
    assert!(value.get("type").is_some());
    assert!(value.get("payload").is_some());
}

#[test]
fn test_execute_returns_immediately() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    let start = std::time::Instant::now();
    let request_id = core.execute(cmd).unwrap();
    let elapsed = start.elapsed();
    assert!(!request_id.is_empty());
    assert!(
        elapsed < std::time::Duration::from_millis(100),
        "execute must not block; took {:?}",
        elapsed
    );
    core.shutdown(1000).unwrap();
}

#[test]
fn test_execute_returns_valid_uuid() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    let request_id = core.execute(cmd).unwrap();
    uuid::Uuid::parse_str(&request_id).expect("request_id must be a valid UUID");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_poll_events_returns_events() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    let request_id = core.execute(cmd).unwrap();
    // Wait for the spawned task to complete
    std::thread::sleep(std::time::Duration::from_millis(50));
    let events = core.poll_events(100, 0);
    assert!(!events.is_empty(), "Expected at least one event");
    assert!(
        events
            .iter()
            .any(|e| e.request_id.as_deref() == Some(request_id.as_str())),
        "Expected event with matching request_id"
    );
    core.shutdown(1000).unwrap();
}

#[test]
fn test_cancel_known_request() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    let request_id = core.execute(cmd).unwrap();
    let result = core.cancel(&request_id);
    assert!(result.is_ok(), "cancel should succeed for known request_id");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_cancel_unknown_request_fails() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let result = core.cancel("nonexistent");
    assert!(result.is_err(), "cancel should fail for unknown request_id");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_shutdown_completes_within_timeout() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let start = std::time::Instant::now();
    core.shutdown(10_000).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(10_000),
        "shutdown must complete within timeout; took {:?}",
        elapsed
    );
}

#[test]
fn test_execute_after_shutdown_fails() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    core.shutdown(1000).unwrap();
    let cmd = CommandDto::new("test.ping");
    let result = core.execute(cmd);
    assert!(result.is_err(), "execute should fail after shutdown");
}

#[test]
fn test_events_contain_no_secrets() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    core.execute(cmd).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let events = core.poll_events(100, 0);
    for evt in &events {
        let json = serde_json::to_string(evt).unwrap();
        let lower = json.to_lowercase();
        assert!(
            !lower.contains("password"),
            "Event must not contain password: {}",
            json
        );
        assert!(
            !lower.contains("token"),
            "Event must not contain token: {}",
            json
        );
        assert!(
            !lower.contains("secret"),
            "Event must not contain secret: {}",
            json
        );
    }
    core.shutdown(1000).unwrap();
}

#[test]
fn test_query_returns_ok() {
    let mut core = EasyMailCore::new(CoreConfig::default());
    core.start().unwrap();
    let q = QueryDto::new("test.query");
    let result = core.query(q);
    assert!(result.is_ok(), "query should return Ok");
    core.shutdown(1000).unwrap();
}
