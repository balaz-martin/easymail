//! Integration tests for Stage 0/1: safe event delivery, cancellation and shutdown.

use easymail_core::{CommandDto, CoreConfig, EasyMailCore, EventEnvelope, QueryDto};

/// Keep tests away from the user's real data directory and OS credential store.
fn new_isolated_core() -> EasyMailCore {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let dir = std::env::temp_dir().join(format!("easymail-core-it-{}", std::process::id()));
        std::env::set_var("EASYMAIL_DATA_DIR", dir);
        std::env::set_var("EASYMAIL_SECRET_STORE", "memory");
    });
    EasyMailCore::new(CoreConfig::default())
}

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
    let mut core = new_isolated_core();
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
    let mut core = new_isolated_core();
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    let request_id = core.execute(cmd).unwrap();
    uuid::Uuid::parse_str(&request_id).expect("request_id must be a valid UUID");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_poll_events_returns_events() {
    let mut core = new_isolated_core();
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
    let mut core = new_isolated_core();
    core.start().unwrap();
    let cmd = CommandDto::new("test.ping");
    let request_id = core.execute(cmd).unwrap();
    let result = core.cancel(&request_id);
    assert!(result.is_ok(), "cancel should succeed for known request_id");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_cancel_unknown_request_fails() {
    let mut core = new_isolated_core();
    core.start().unwrap();
    let result = core.cancel("nonexistent");
    assert!(result.is_err(), "cancel should fail for unknown request_id");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_shutdown_completes_within_timeout() {
    let mut core = new_isolated_core();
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
    let mut core = new_isolated_core();
    core.start().unwrap();
    core.shutdown(1000).unwrap();
    let cmd = CommandDto::new("test.ping");
    let result = core.execute(cmd);
    assert!(result.is_err(), "execute should fail after shutdown");
}

#[test]
fn test_events_contain_no_secrets() {
    let mut core = new_isolated_core();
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
    let mut core = new_isolated_core();
    core.start().unwrap();
    let q = QueryDto::new("test.query");
    let result = core.query(q);
    assert!(result.is_ok(), "query should return Ok");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_cancel_before_completion_emits_cancelled_event() {
    let mut core = new_isolated_core();
    core.start().unwrap();
    let mut cmd = CommandDto::new("test.slow");
    cmd.params = serde_json::json!({ "delay_ms": 5000 });
    let request_id = core.execute(cmd).unwrap();
    core.cancel(&request_id).unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut found = None;
    while std::time::Instant::now() < deadline {
        for evt in core.poll_events(100, 0) {
            if evt.request_id.as_deref() == Some(request_id.as_str()) {
                found = Some(evt);
                break;
            }
        }
        if found.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let evt = found.expect("expected an event for the cancelled request");
    assert_eq!(evt.event_type, "command.cancelled");
    core.shutdown(1000).unwrap();
}

#[test]
fn test_poll_events_blocks_until_event_or_timeout() {
    let mut core = new_isolated_core();
    core.start().unwrap();
    let start = std::time::Instant::now();
    let events = core.poll_events(1, 100);
    let elapsed = start.elapsed();
    assert!(events.is_empty(), "queue is empty, expected no events");
    assert!(
        elapsed >= std::time::Duration::from_millis(80),
        "poll must wait for the timeout (with scheduler tolerance); waited {:?}",
        elapsed
    );
    assert!(
        elapsed < std::time::Duration::from_millis(2000),
        "poll must not hang; waited {:?}",
        elapsed
    );
    core.shutdown(1000).unwrap();
}

#[test]
fn test_shutdown_waits_for_in_flight_task() {
    let mut core = new_isolated_core();
    core.start().unwrap();
    let mut cmd = CommandDto::new("test.slow");
    cmd.params = serde_json::json!({ "delay_ms": 200 });
    let request_id = core.execute(cmd).unwrap();

    let start = std::time::Instant::now();
    core.shutdown(2000).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(2000),
        "shutdown must stay bounded; took {:?}",
        elapsed
    );
    assert!(
        elapsed >= std::time::Duration::from_millis(150),
        "shutdown must wait for in-flight task; took {:?}",
        elapsed
    );

    // The task finished before the runtime was dropped, so its event survives.
    let events = core.poll_events(100, 0);
    assert!(
        events
            .iter()
            .any(|e| e.request_id.as_deref() == Some(request_id.as_str())),
        "expected the in-flight task's event after shutdown"
    );
}
