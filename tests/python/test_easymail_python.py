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
        while time.time() < deadline and "account.registered" not in seen:
            seen += [e.event_type for e in core2.poll_events(50, 50)]
        assert "account.registered" in seen, "persisted accounts must be loaded into the started core"
        # Startup only registers the account; it must not start a full re-sync.
        assert "account.created" not in seen and "folder.synced" not in seen
    finally:
        core2.shutdown(1000)


def test_slow_server_never_blocks_poll_events_on_gui_thread():
    """Regression: a network call inside the core must not freeze the GUI timer."""
    import socket
    import threading

    silent = socket.socket()
    silent.bind(("127.0.0.1", 0))
    silent.listen(5)
    port = silent.getsockname()[1]

    def _serve():
        conns = []
        silent.settimeout(5)
        try:
            for _ in range(3):
                conn, _addr = silent.accept()
                conns.append(conn)  # accept, then say nothing (slow server)
        except OSError:
            pass
        time.sleep(3)
        for c in conns:
            c.close()
        silent.close()

    threading.Thread(target=_serve, daemon=True).start()

    core = em.EasyMailCorePy(":memory:")
    core.start()
    try:
        core.execute("account.create", json.dumps({
            "id": "acc:slow@example.cz", "email_address": "slow@example.cz", "password": "x",
            "imap_host": "127.0.0.1", "imap_port": port, "smtp_host": "127.0.0.1", "smtp_port": port,
        }))
        time.sleep(0.3)
        worker = threading.Thread(
            target=lambda: _ignore(core.list_message_attachments, "acc:slow@example.cz:INBOX:1"), daemon=True)
        worker.start()
        time.sleep(0.3)  # the worker is now blocked inside the core on the silent server
        started = time.monotonic()
        core.poll_events(50, 0)
        elapsed = time.monotonic() - started
        assert elapsed < 0.5, f"poll_events blocked for {elapsed:.2f}s behind a network call"
        worker.join(10)
    finally:
        core.shutdown(1000)


def _ignore(fn, *args):
    try:
        fn(*args)
    except Exception:
        pass


def test_search_messages_returns_fts_result_object_and_tolerates_fts_syntax(tmp_path):
    """§14: search runs in the encrypted DB; user text cannot break the FTS5 query."""
    core = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    core.start()
    try:
        for text in ("faktura", 'NEAR( "x', "a OR b*", "subject:test", "***"):
            res = json.loads(core.search_messages(text, folder_id="INBOX", only_unread=True))
            assert res["messages"] == [] and res["total_matches"] == 0
            assert res["returned"] == 0 and res["bodies_not_searched"] == 0
            assert res["scope_known"] is True
        unknown_sent = json.loads(core.search_messages("x", folder_id="acc:nikdo@example.cz:SENT"))
        assert unknown_sent["scope_known"] is False
    finally:
        core.shutdown(1000)


def _create_offline_account(core, account_id, email):
    core.execute("account.create", json.dumps({
        "id": account_id, "email_address": email,
        "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
    }))
    deadline = time.time() + 5
    while time.time() < deadline:
        core.poll_events(50, 50)
        # Events reach the database on a background thread, and account.list
        # answers from the core's memory while the database is still empty;
        # only the database answer carries "has_credential".
        if any(a["id"] == account_id and "has_credential" in a for a in json.loads(core.query("account.list"))):
            return
    pytest.fail("account was not persisted")


def test_draft_survives_restart_and_autosave_never_duplicates(tmp_path):
    """§12 / §29 steps 7 and 10: a saved draft is in the encrypted DB after restart."""
    db = str(tmp_path / "easymail.db")
    acct = "acc:koncept@example.cz"
    core = em.EasyMailCorePy(db)
    core.start()
    try:
        _create_offline_account(core, acct, "koncept@example.cz")
        draft = {"draft_id": "d-42", "account_id": acct, "to": ["eva@firma.cz"], "cc": [], "bcc": [],
                 "subject": "Nabídka", "body": "první verze", "attachments": []}
        core.execute("composer.save_draft", json.dumps(draft))
        core.execute("composer.save_draft", json.dumps(dict(draft, body="druhá verze")))
    finally:
        core.shutdown(1000)

    core2 = em.EasyMailCorePy(db)
    core2.start()
    try:
        drafts = json.loads(core2.query("draft.list", json.dumps({"account_id": acct})))
        assert [d["id"] for d in drafts] == ["d-42"]
        assert drafts[0]["body"] == "druhá verze"
        assert drafts[0]["to"] == ["eva@firma.cz"]
        assert drafts[0]["revision"] == 2
        assert json.loads(core2.query("draft.get", json.dumps({"draft_id": "d-42"})))["subject"] == "Nabídka"

        core2.execute("composer.delete_draft", json.dumps({"draft_id": "d-42"}))
        assert json.loads(core2.query("draft.list")) == []
    finally:
        core2.shutdown(1000)


def test_queued_message_survives_restart_and_cancel_is_durable(tmp_path):
    """§7.1 / §29 steps 9–10: the outbox is in the encrypted DB; nothing is sent twice."""
    db = str(tmp_path / "easymail.db")
    acct = "acc:fronta@example.cz"
    message = {"account_id": acct, "to": ["eva@firma.cz"], "cc": [], "bcc": ["skryta@firma.cz"],
               "subject": "Ve frontě", "body": "text", "send_delay_seconds": 30}
    core = em.EasyMailCorePy(db)
    core.start()
    try:
        _create_offline_account(core, acct, "fronta@example.cz")
        kept = json.loads(core.enqueue_outbox(json.dumps(message)))
        cancelled = json.loads(core.enqueue_outbox(json.dumps(dict(message, subject="Zrušená"))))
        assert kept["status"] == "QUEUED" and kept["send_delay_seconds"] == 30
        core.execute("outbox.cancel_send", json.dumps({"outbox_id": cancelled["outbox_id"]}))
        with pytest.raises(RuntimeError):
            core.enqueue_outbox(json.dumps(dict(message, account_id="acc:neexistuje")))
    finally:
        core.shutdown(1000)

    core2 = em.EasyMailCorePy(db)
    core2.start()
    try:
        items = {i["id"]: i for i in json.loads(core2.query("outbox.list"))}
        assert set(items) == {kept["outbox_id"], cancelled["outbox_id"]}
        assert items[kept["outbox_id"]]["status"] == "QUEUED"
        assert items[kept["outbox_id"]]["recipients"] == ["eva@firma.cz", "skryta@firma.cz"]
        assert items[cancelled["outbox_id"]]["status"] == "CANCELLED"
        assert "serialized_message" not in items[kept["outbox_id"]]
    finally:
        core2.shutdown(1000)


def test_direct_smtp_send_is_no_longer_exposed():
    assert not hasattr(em.EasyMailCorePy, "send_composed_message")


def test_settings_rules_and_contacts_persist_in_the_encrypted_db(tmp_path):
    db = str(tmp_path / "easymail.db")
    acct = "acc:pravidla@example.cz"
    vcf = tmp_path / "in.vcf"
    vcf.write_text("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Eva Nová\r\nEMAIL:eva@firma.cz\r\nEND:VCARD\r\n"
                   "BEGIN:VCARD\r\nFN:Bez adresy\r\nEND:VCARD\r\n", encoding="utf-8")
    core = em.EasyMailCorePy(db)
    core.start()
    try:
        _create_offline_account(core, acct, "pravidla@example.cz")
        core.save_settings(json.dumps({"schema_version": 1, "composer.send_delay": 9}))
        rid = core.save_rule(json.dumps({"id": "", "name": "Banka", "account_id": acct, "order": 1,
                                         "conditions": [{"field": "from", "op": "contains", "value": "banka"}],
                                         "action": {"type": "star"}}))
        with pytest.raises(RuntimeError):
            core.save_rule(json.dumps({"id": "", "name": "x", "conditions": [], "action": {"type": "star"}}))
        preview = json.loads(core.analyze_vcf(str(vcf)))
        assert [c["status"] for c in preview["contacts"]] == ["new"] and preview["invalid"] == 1
        assert json.loads(core.import_vcf(str(vcf), False))["added"] == 1
        assert json.loads(core.analyze_vcf(str(vcf)))["contacts"][0]["status"] == "duplicate"
        core.execute("contact.create", json.dumps({"email_address": "eva@firma.cz", "display_name": "Eva Nová",
                                                   "is_favorite": True}))
    finally:
        core.shutdown(1000)

    core2 = em.EasyMailCorePy(db)
    core2.start()
    try:
        assert json.loads(core2.get_settings())["composer.send_delay"] == 9
        assert [r["id"] for r in json.loads(core2.list_rules())] == [rid]
        contacts = json.loads(core2.query("contact.list"))
        assert [(c["email_address"], c["is_favorite"]) for c in contacts] == [("eva@firma.cz", True)]
        out = tmp_path / "out.vcf"
        assert core2.export_vcf(str(out)) == 1
        assert "EMAIL;TYPE=INTERNET:eva@firma.cz" in out.read_text(encoding="utf-8")
        mbox = tmp_path / "a.mbox"
        mbox.write_bytes(b"From a@x.cz Thu Nov 19 10:00:00 2026\nFrom: a@x.cz\nSubject: A\n\nText\n\n"
                         b"From b@x.cz Thu Nov 19 10:00:00 2026\nnot a message\n")
        assert json.loads(core2.analyze_mbox(str(mbox), "mboxrd")) == {
            "messages": 1, "malformed": 1, "oversized": 0, "total_bytes": mbox.stat().st_size}
    finally:
        core2.shutdown(1000)


def test_draft_save_failure_is_reported_not_acknowledged(tmp_path):
    core = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    core.start()
    try:
        with pytest.raises(RuntimeError):
            core.execute("composer.save_draft", json.dumps({"account_id": "acc:neexistuje", "body": "x"}))
        assert json.loads(core.query("draft.list")) == []
    finally:
        core.shutdown(1000)


def test_search_page_and_counts_can_be_read_separately(tmp_path):
    core = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    core.start()
    try:
        page = json.loads(core.search_messages("faktura", with_counts=False))
        assert page["messages"] == [] and page["counts_pending"] is True
        counts = json.loads(core.search_counts("faktura"))
        assert counts == {"total_matches": 0, "bodies_not_searched": 0, "scope_known": True}
        whole = json.loads(core.search_messages("faktura"))
        assert whole["counts_pending"] is False and whole["total_matches"] == 0
    finally:
        core.shutdown(1000)
