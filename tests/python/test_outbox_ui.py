"""Outbox in the UI: queue-only sending, undo-send, queue view and ambiguous results (§7.1, §7.2, §29)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.composer_window as composer_window
import easymail.ui.main_window as main_window
from easymail.ui.composer_window import MessageComposerWindow
from easymail.ui.main_window import EasyMailMainWindow, outbox_state_explanation

ACCT = "acc:jan@seznam.cz"
ACCOUNTS = [{"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"}]


class InlineThread:
    """Runs the worker immediately: tests never pump the wx event loop."""

    def __init__(self, target=None, args=(), daemon=None, **_):
        self._target, self._args = target, args

    def start(self):
        self._target(*self._args)


def item(state, **extra):
    base = {"id": "ob-1", "account_id": ACCT, "recipients": ["eva@firma.cz"], "subject": "Nabídka",
            "status": state, "attempt_count": 1, "next_retry_at": None, "last_error": None,
            "draft_id": "d-1", "created_at": "2026-11-19T10:00:00+00:00"}
    base.update(extra)
    return base


# --- composer ------------------------------------------------------------------

class QueueCore:
    def __init__(self, fail=None):
        self.commands, self.enqueued, self.fail = [], [], fail

    def execute(self, cmd, params=None):
        self.commands.append((cmd, json.loads(params)))
        return "req"

    def enqueue_outbox(self, params):
        if self.fail:
            raise RuntimeError(self.fail)
        self.enqueued.append(json.loads(params))
        return json.dumps({"outbox_id": "ob-9", "status": "QUEUED", "send_delay_seconds": 5})

    def query(self, *_a, **_k):
        return "[]"


@pytest.fixture(scope="module")
def wx_app():
    # Destroy the app this module created, like the other modules: queued
    # CallAfter work of destroyed windows must not leak into later modules.
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


@pytest.fixture
def inline(monkeypatch):
    monkeypatch.setattr(composer_window.threading, "Thread", InlineThread)
    monkeypatch.setattr(composer_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))


def fill(c, subject="Nabídka"):
    c.txt_to.SetValue("Eva <eva@firma.cz>")
    c.txt_bcc.SetValue("skryta@firma.cz")
    c.txt_subject.SetValue(subject)
    c.txt_body.SetValue("Dobrý den")


def test_send_saves_draft_then_queues_and_never_sends_directly(wx_app, inline):
    core = QueueCore()
    parent = wx.Frame(None)
    handed_over = []
    parent.on_message_enqueued = lambda *a: handed_over.append(a)
    c = MessageComposerWindow(parent, core=core, accounts=ACCOUNTS)
    c.in_reply_to = "<puvodni@firma.cz>"
    fill(c)
    c.on_send(None)
    try:
        assert core.commands[0][0] == "composer.save_draft", "draft stored before queueing"
        draft_id = core.commands[0][1]["draft_id"]
        assert not any(cmd == "composer.delete_draft" for cmd, _ in core.commands), \
            "draft is kept until the server confirms the message"
        sent = core.enqueued[0]
        assert sent["draft_id"] == draft_id
        assert sent["account_id"] == ACCT
        assert sent["bcc"] == ["skryta@firma.cz"]
        assert sent["in_reply_to"] == "<puvodni@firma.cz>"
        assert sent["send_delay_seconds"] == 5
        assert handed_over == [("ob-9", "Nabídka", 5)]
        assert not hasattr(core, "send_composed_message")
    finally:
        parent.Destroy()


def test_queue_failure_keeps_the_composer_open(wx_app, inline, monkeypatch):
    shown = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: shown.append(a[0]) or wx.OK)
    c = MessageComposerWindow(None, core=QueueCore(fail="ATTACHMENT_BLOCKED: attachment.read_failed"),
                              accounts=ACCOUNTS)
    try:
        fill(c)
        c.on_send(None)
        assert c.btn_send.IsEnabled()
        assert "nic nebylo odesláno" in shown[-1]
        assert "Koncept zůstává uložen" in shown[-1]
    finally:
        c.Destroy()


def test_send_without_backend_reports_failure_and_queues_nothing(wx_app, inline, monkeypatch):
    shown = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: shown.append(a[0]) or wx.OK)
    c = MessageComposerWindow(None, core=None, accounts=ACCOUNTS)
    try:
        fill(c)
        c.on_send(None)
        assert shown and "nelze zařadit k odeslání" in shown[-1]
    finally:
        c.Destroy()


# --- main window -----------------------------------------------------------------

@pytest.fixture
def win(wx_app, monkeypatch):
    core = MagicMock()
    core.poll_events.return_value = []
    core.list_messages.return_value = "[]"
    queue = [item("QUEUED")]
    core.query.side_effect = lambda kind, params=None: json.dumps(queue if kind == "outbox.list" else [])
    w = EasyMailMainWindow(core=core)
    monkeypatch.setattr(main_window.threading, "Thread", InlineThread)
    monkeypatch.setattr(main_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    boxes = []
    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: boxes.append(a[0]) or wx.OK)
    yield w, core, queue, boxes
    w.Destroy()


def status(w):
    return w.GetStatusBar().GetStatusText(0)


def event(w, kind, **payload):
    w.handle_backend_event(SimpleNamespace(event_type=kind, request_id=None, account_id=ACCT,
                                           payload=json.dumps(payload)))


def test_outbox_folder_lists_queue_with_readable_states(win):
    w, core, queue, _ = win
    queue[:] = [item("DELIVERY_UNKNOWN", id="ob-1"), item("QUEUED", id="ob-2", subject="Druhá")]
    w.show_outbox_view(ACCT)
    core.query.assert_any_call("outbox.list", json.dumps({"account_id": ACCT}))
    assert [m["status"] for m in w.messages] == ["Čeká na odeslání", "Nejisté doručení"]
    assert w.messages[1]["sender"] == "Komu: eva@firma.cz"
    assert "2 zprávy" in status(w)


def test_undo_send_cancels_last_queued_message(win):
    w, core, _, _ = win
    w.on_message_enqueued("ob-9", "Nabídka", 5)
    assert "odešle se za 5 s" in status(w)
    w.on_action("msg.undo_send")
    core.execute.assert_called_with("outbox.cancel_send", json.dumps({"outbox_id": "ob-9"}))
    assert "nebyla odeslána" in status(w)
    w.on_action("msg.undo_send")
    assert "Není žádná zpráva" in status(w)


def test_undo_send_too_late_says_server_may_have_it(win):
    w, core, _, boxes = win
    w.on_message_enqueued("ob-9", "Nabídka", 5)
    core.execute.side_effect = RuntimeError("INTERNAL_ERROR: outbox.cannot_cancel_in_current_state")
    w.on_action("msg.undo_send")
    assert "už nelze zrušit" in boxes[-1] and "mohl přijmout" in boxes[-1]


def test_transmission_start_ends_the_undo_window(win):
    w, core, _, _ = win
    w.on_message_enqueued("ob-9", "Nabídka", 5)
    event(w, "outbox.sending", outbox_id="ob-9", status="SENDING")
    w.on_action("msg.undo_send")
    assert not any(c.args and c.args[0] == "outbox.cancel_send" for c in core.execute.call_args_list)
    event(w, "outbox.sent", outbox_id="ob-9", status="SENT")
    assert status(w) == "Zpráva „Nabídka“ byla odeslána."


def test_delivery_unknown_is_announced_as_critical_and_not_resent(win):
    w, core, _, boxes = win
    event(w, "outbox.delivery_unknown", outbox_id="ob-1", status="DELIVERY_UNKNOWN", code="SMTP_DELIVERY_UNKNOWN")
    assert boxes and "Nejisté doručení" in boxes[-1] and "neodešle sama" in boxes[-1]
    assert not core.execute.called


def test_delivery_unknown_resend_needs_two_explicit_confirmations(win, monkeypatch):
    w, core, _, _ = win
    monkeypatch.setattr(w, "_pick", lambda *a, **k: 1)  # "Odeslat znovu…"
    answers = iter(["no"])  # then "Neodesílat"
    asked = []
    monkeypatch.setattr(w, "_ask_choice", lambda msg, *a, **k: asked.append(msg) or next(answers))
    w.handle_outbox_item(item("DELIVERY_UNKNOWN"))
    assert len(asked) == 1 and "dvakrát" in asked[0]
    assert not any(c.args and c.args[0] == "outbox.retry" for c in core.execute.call_args_list)

    answers = iter(["yes"])
    w.handle_outbox_item(item("DELIVERY_UNKNOWN"))
    core.execute.assert_any_call(
        "outbox.retry", json.dumps({"outbox_id": "ob-1", "confirm_possible_duplicate": True}))


def test_failed_message_can_be_retried_or_discarded(win, monkeypatch):
    w, core, _, _ = win
    monkeypatch.setattr(w, "_ask_choice", lambda *a, **k: "yes")
    w.handle_outbox_item(item("FAILED_PERMANENT", last_error="550 Mailbox unavailable"))
    core.execute.assert_any_call("outbox.retry", json.dumps({"outbox_id": "ob-1"}))
    monkeypatch.setattr(w, "_ask_choice", lambda *a, **k: "no")
    w.handle_outbox_item(item("FAILED_PERMANENT"))
    core.execute.assert_any_call("outbox.discard", json.dumps({"outbox_id": "ob-1"}))


def test_queued_item_offers_cancel_and_sending_item_offers_nothing(win, monkeypatch):
    w, core, _, boxes = win
    monkeypatch.setattr(w, "_ask_choice", lambda *a, **k: "yes")
    w.handle_outbox_item(item("QUEUED"))
    core.execute.assert_any_call("outbox.cancel_send", json.dumps({"outbox_id": "ob-1"}))
    calls = len(core.execute.call_args_list)
    w.handle_outbox_item(item("SENDING"))
    assert len(core.execute.call_args_list) == calls
    assert "nelze zrušit" in boxes[-1]


def test_ctrl_m_sends_pending_queue(win):
    w, core, _, _ = win
    w.on_action("sync.outbox")
    core.execute.assert_called_with("outbox.send_pending", json.dumps({}))
    event(w, "outbox.send_pending", count=2)
    assert status(w) == "Odesílám 2 zprávy z fronty."


def test_server_actions_are_refused_in_outbox_view(win, monkeypatch):
    w, _core, _, _ = win
    w.show_outbox_view(ACCT)
    called = []
    monkeypatch.setattr(w, "forward_selected", lambda: called.append("fwd"))
    w.on_action("msg.forward")
    assert called == [] and "frontě k odeslání" in status(w)


def test_draft_of_a_queued_message_is_marked_and_warns_before_reopening(win, monkeypatch):
    w, core, queue, _ = win
    queue[:] = [item("DELIVERY_UNKNOWN", draft_id="d-1")]
    drafts = [{"id": "d-1", "account_id": ACCT, "to": ["eva@firma.cz"], "subject": "Nabídka", "body": "x"}]
    core.query.side_effect = lambda kind, params=None: json.dumps(
        queue if kind == "outbox.list" else drafts if kind == "draft.list" else [])
    w.show_drafts_view(ACCT)
    assert w.messages[0]["status"] == "Koncept, zpráva: nejisté doručení"

    opened = []
    monkeypatch.setattr(w, "open_new_composer", lambda **k: opened.append(k))
    monkeypatch.setattr(w, "_ask_choice", lambda *a, **k: "no")
    w.open_message_reader(w.messages[0])
    assert opened == []
    monkeypatch.setattr(w, "_ask_choice", lambda *a, **k: "yes")
    w.open_message_reader(w.messages[0])
    assert len(opened) == 1


def test_state_explanations_never_overpromise():
    assert "nebyla odeslána" in outbox_state_explanation(item("CANCELLED"))
    unknown = outbox_state_explanation(item("DELIVERY_UNKNOWN", last_error="timeout po DATA"))
    assert "mohl přijmout" in unknown and "timeout po DATA" in unknown
    assert "Server potvrdil" in outbox_state_explanation(item("SENT"))


def test_undo_send_action_is_registered_without_ctrl_z(wx_app):
    from easymail.actions.registry import get_default_registry
    action = get_default_registry().get("msg.undo_send")
    assert action is not None and action.name_cs == "Zrušit odeslání"
    assert action.default_shortcut != "Ctrl+Z"


def test_delivery_unknown_can_be_checked_in_sent(win, monkeypatch):
    w, core, _, boxes = win
    w._in_background = lambda work, done: done(*_run(work))
    monkeypatch.setattr(w, "_pick", lambda *a, **k: 0)
    core.check_outbox_in_sent.return_value = json.dumps({"found": True})
    w.handle_outbox_item(item("DELIVERY_UNKNOWN"))
    core.check_outbox_in_sent.assert_called_once_with("ob-1")
    assert "server ji přijal" in status(w)
    assert not any(c.args and c.args[0] == "outbox.retry" for c in core.execute.call_args_list)

    core.check_outbox_in_sent.return_value = json.dumps({"found": False})
    w.handle_outbox_item(item("DELIVERY_UNKNOWN"))
    assert "Stav zůstává nejistý" in boxes[-1] and "ne každý server" in boxes[-1]

    monkeypatch.setattr(w, "_pick", lambda *a, **k: None)  # Escape: nothing happens
    calls = len(core.check_outbox_in_sent.call_args_list)
    w.handle_outbox_item(item("DELIVERY_UNKNOWN"))
    assert len(core.check_outbox_in_sent.call_args_list) == calls
    assert not any(c.args and c.args[0] == "outbox.discard" for c in core.execute.call_args_list)


def _run(work):
    try:
        return work(), None
    except Exception as e:
        return None, e
