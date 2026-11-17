"""Python tests for the PyO3 facade (specification section 30.6).

Prerequisite: the Rust extension must be built and installed into this
virtual environment first:

    cd crates/easymail-python
    ../../.venv/Scripts/python.exe -m maturin develop

Run from the repository root:

    .venv/Scripts/python.exe -m pytest tests/python
"""

import datetime
import json
import time

import pytest

try:
    # pyproject.toml builds the extension as `easymail.easymail_python`.
    import easymail.easymail_python as em
except ImportError:
    em = None

if em is None:
    em = pytest.importorskip(
        "easymail_python",
        reason=(
            "Rust extension 'easymail_python' not built. "
            "Run: .venv/Scripts/maturin.exe develop (from the repository root)"
        ),
    )


def wait_for_event(core, request_id, timeout_s=5.0):
    """Poll until an event with the given request_id appears."""
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        for evt in core.poll_events(100, 0):
            if evt.request_id == request_id:
                return evt
        time.sleep(0.02)
    return None


def test_facade_exposes_core_and_event_classes():
    assert hasattr(em, "EasyMailCorePy")
    assert hasattr(em, "EventEnvelopePy")


def test_constructor_accepts_database_path():
    core = em.EasyMailCorePy(":memory:")
    core.start()
    core.shutdown(1000)


def test_execute_delivers_event_with_matching_request_id():
    core = em.EasyMailCorePy()
    try:
        core.start()
        request_id = core.execute("test.ping")
        assert isinstance(request_id, str) and request_id
        evt = wait_for_event(core, request_id)
        assert evt is not None, "expected an event for the submitted request_id"
        assert evt.schema_version == 1
        assert evt.event_id
        assert evt.request_id == request_id
        assert evt.event_type == "test.ping.completed"
        assert evt.occurred_at
        # Verify occurred_at is a valid RFC3339 timestamp
        datetime.datetime.fromisoformat(evt.occurred_at.replace("Z", "+00:00"))
        assert isinstance(evt.payload, str)
    finally:
        core.shutdown(1000)


def test_execute_accepts_params_json():
    core = em.EasyMailCorePy()
    try:
        core.start()
        request_id = core.execute("test.ping", '{"delay_ms": 10}')
        evt = wait_for_event(core, request_id)
        assert evt is not None
        assert evt.event_type == "test.ping.completed"
    finally:
        core.shutdown(1000)


def test_execute_invalid_params_json_raises_value_error():
    core = em.EasyMailCorePy()
    try:
        core.start()
        with pytest.raises(ValueError):
            core.execute("test.ping", "{not json")
    finally:
        core.shutdown(1000)


def test_cancel_known_request_succeeds():
    core = em.EasyMailCorePy()
    try:
        core.start()
        request_id = core.execute("test.ping")
        core.cancel(request_id)  # must not raise
    finally:
        core.shutdown(1000)


def test_cancel_before_completion_emits_cancelled_event():
    core = em.EasyMailCorePy()
    try:
        core.start()
        request_id = core.execute("test.slow", '{"delay_ms": 5000}')
        core.cancel(request_id)
        evt = wait_for_event(core, request_id)
        assert evt is not None, "expected an event for the cancelled request"
        assert evt.event_type == "command.cancelled"
    finally:
        core.shutdown(1000)


def test_cancel_unknown_request_raises():
    core = em.EasyMailCorePy()
    try:
        core.start()
        try:
            core.cancel("nonexistent")
        except RuntimeError:
            pass
        else:
            raise AssertionError("cancel of unknown request_id must raise")
    finally:
        core.shutdown(1000)


def test_error_carries_stable_code_and_fields():
    core = em.EasyMailCorePy()
    core.start()
    core.shutdown(1000)
    with pytest.raises(RuntimeError) as excinfo:
        core.execute("test.ping")
    err = excinfo.value
    assert err.code == "INTERNAL_ERROR"
    assert err.message_key == "core.shutdown_in_progress"
    assert err.retryable is False
    assert err.correlation_id


def test_cancel_unknown_request_error_has_code():
    core = em.EasyMailCorePy()
    try:
        core.start()
        with pytest.raises(RuntimeError) as excinfo:
            core.cancel("nonexistent")
        assert excinfo.value.code == "INTERNAL_ERROR"
    finally:
        core.shutdown(1000)


def test_execute_after_shutdown_raises():
    core = em.EasyMailCorePy()
    core.start()
    core.shutdown(1000)
    try:
        core.execute("test.ping")
    except RuntimeError:
        pass
    else:
        raise AssertionError("execute after shutdown must raise")


def test_shutdown_completes_within_bounded_time():
    core = em.EasyMailCorePy()
    core.start()
    core.execute("test.ping", '{"delay_ms": 200}')
    start = time.monotonic()
    core.shutdown(1000)
    elapsed = time.monotonic() - start
    assert elapsed < 1.0, f"shutdown must stay bounded; took {elapsed:.3f}s"


def test_events_contain_no_secrets():
    core = em.EasyMailCorePy()
    try:
        core.start()
        core.execute("test.ping")
        time.sleep(0.05)
        events = core.poll_events(100, 0)
        for evt in events:
            blob = json.dumps(
                {
                    "schema_version": evt.schema_version,
                    "event_id": evt.event_id,
                    "request_id": evt.request_id,
                    "account_id": evt.account_id,
                    "occurred_at": evt.occurred_at,
                    "type": evt.event_type,
                    "payload": evt.payload,
                }
            ).lower()
            for forbidden in ("password", "token", "secret"):
                assert forbidden not in blob, f"event leaks {forbidden}: {blob}"
    finally:
        core.shutdown(1000)


def test_query_returns_json_string():
    core = em.EasyMailCorePy()
    try:
        core.start()
        result = core.query("test.query")
        assert isinstance(result, str)
        json.loads(result)  # must be valid JSON
    finally:
        core.shutdown(1000)


def test_facade_never_exposes_passwords():
    assert not hasattr(em.EasyMailCorePy, "get_account_password")
    core = em.EasyMailCorePy()
    try:
        core.start()
        assert core.has_account_credential("acc:nobody@example.cz") is False
        accounts = json.loads(core.query("account.list"))
        for acct in accounts:
            assert "password" not in acct
    finally:
        core.shutdown(1000)


def test_oauth_providers_report_build_configuration_and_fail_safely():
    core = em.EasyMailCorePy(":memory:")
    try:
        core.start()
        providers = json.loads(core.query("oauth.providers"))
        assert {p["provider"] for p in providers} == {"google", "microsoft"}
        assert all(p["configured"] is False for p in providers), "no client registration in tests"
        rid = core.execute("oauth.start", json.dumps({"provider": "google"}))
        evt = wait_for_event(core, rid)
        assert evt is not None and evt.event_type == "oauth.failed"
        assert json.loads(evt.payload)["state"] == "not_configured"
    finally:
        core.shutdown(1000)


def test_restart_loads_persisted_accounts_into_core(tmp_path):
    db = str(tmp_path / "easymail.db")
    core = em.EasyMailCorePy(db)
    core.start()
    try:
        # No credential: the core registers the account without contacting a server.
        core.execute("account.create", json.dumps({
            "id": "acc:restart@example.cz", "email_address": "restart@example.cz",
            "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
        }))
        deadline = time.time() + 5
        created = False
        while time.time() < deadline and not created:
            created = any(e.event_type == "account.created" for e in core.poll_events(50, 50))
        assert created
    finally:
        core.shutdown(1000)

    core2 = em.EasyMailCorePy(db)
    core2.start()
    try:
        deadline = time.time() + 5
        seen = []
        while time.time() < deadline and "account.created" not in seen:
            seen += [e.event_type for e in core2.poll_events(50, 50)]
        assert "account.created" in seen, "persisted accounts must be loaded into the started core"
    finally:
        core2.shutdown(1000)
