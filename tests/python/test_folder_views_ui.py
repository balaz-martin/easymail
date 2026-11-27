"""Folder views (Doručená / Odeslaná), message identity and body cache (§4.2, §10.5)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui.main_window import EasyMailMainWindow

ACCT = "acc:jan@seznam.cz"


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


@pytest.fixture
def win(wx_app):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.get_cached_message_body.return_value = None
    w = EasyMailMainWindow(core=core)
    w._trigger_background_list_messages = lambda force=False: None  # no threads in tests
    yield w, core
    w.Destroy()


def header(uid, role="inbox", folder="INBOX"):
    return {"uid": uid, "uidvalidity": 5, "sender": "Eva <eva@firma.cz>", "recipients": "Petr <petr@firma.cz>",
            "subject": f"S{uid}", "date": "dnes", "folder": folder, "folder_role": role}


def synced(w, msgs, account=ACCT):
    w.handle_backend_event(SimpleNamespace(
        event_type="folder.synced", request_id="sync-1", account_id=account,
        payload=json.dumps({"account_id": account, "messages": msgs, "has_more": False})))


def test_live_headers_get_database_ids_and_never_duplicate(win):
    w, _core = win
    w.show_folder_view("inbox")
    # Stored copy (as listed from the database) and the same header arriving live.
    w._merge_incoming_messages([{"id": f"{ACCT}:INBOX:1", "uid": 1, "account_id": ACCT,
                                 "subject": "S1", "sender": "Eva", "date": "dnes"}])
    synced(w, [header(1), header(2)])
    ids = sorted(m["id"] for m in w.messages)
    assert ids == [f"{ACCT}:INBOX:1", f"{ACCT}:INBOX:2"]


def test_sent_headers_do_not_leak_into_inbox_view(win):
    w, _core = win
    w.show_folder_view("inbox")
    synced(w, [header(1), header(9, "sent", "Odeslan&AOE-")])
    assert [m["id"] for m in w.messages] == [f"{ACCT}:INBOX:1"]


def test_sent_view_shows_recipients_and_only_that_account(win):
    w, _core = win
    w.show_folder_view("sent", ACCT)
    assert w._current_folder_id == f"{ACCT}:SENT"
    synced(w, [header(9, "sent", "Odeslan&AOE-"), header(1)])
    synced(w, [header(4, "sent", "Sent")], account="acc:jiny@firma.cz")
    assert [m["id"] for m in w.messages] == [f"{ACCT}:SENT:9"]
    assert w.messages[0]["sender"] == "Komu: Petr <petr@firma.cz>"
    assert w.messages[0]["folder"] == "Odeslan&AOE-", "body fetch needs the real mailbox"


def test_tree_nodes_carry_account_and_role(win):
    w, _core = win
    node = w._add_account_to_tree({"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"})
    roles = {}
    child, cookie = w.tree_folders.GetFirstChild(node)
    while child.IsOk():
        roles[w.tree_folders.GetItemText(child)] = w.tree_folders.GetItemData(child)
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    assert roles["Odeslaná pošta"] == {"account_id": ACCT, "role": "sent"}
    assert roles["Doručená pošta"]["role"] == "inbox"
    # Trash and Junk carry their role (folder properties, empty trash); they are not synchronised views.
    assert roles["Koš"]["role"] == "trash"
    assert roles["Nevyžádaná pošta (Spam)"]["role"] == "junk"


def test_stale_background_result_is_ignored(win):
    w, _core = win
    w.show_folder_view("inbox")
    old_generation = w._list_generation
    w.show_folder_view("sent", ACCT)
    w._on_background_messages_loaded([{"id": f"{ACCT}:INBOX:1", "uid": 1, "account_id": ACCT}], old_generation)
    assert w.messages == []


def test_cached_body_is_shown_without_network_request(win):
    w, core = win
    w.show_folder_view("inbox")
    core.get_cached_message_body.return_value = "Text z mezipaměti"
    synced(w, [header(1)])  # list refresh selects the first message
    core.execute.reset_mock()
    w._current_selected_msg_id = f"{ACCT}:INBOX:1"
    w._request_message_body(w.messages[0])
    assert not any(c.args and c.args[0] == "message.get_body" for c in core.execute.call_args_list)
    assert w.messages[0]["body"] == "Text z mezipaměti"


def test_uncached_body_is_requested_once_with_real_mailbox(win):
    w, core = win
    w.show_folder_view("sent", ACCT)
    synced(w, [header(9, "sent", "Odeslan&AOE-")])
    # Further list refreshes during sync re-select the message; still one request.
    synced(w, [header(8, "sent", "Odeslan&AOE-")])
    w._request_message_body(next(m for m in w.messages if m["uid"] == 9))
    calls = [c for c in core.execute.call_args_list
             if c.args and c.args[0] == "message.get_body" and '"uid": 9' in c.args[1]]
    assert len(calls) == 1
    params = json.loads(calls[0].args[1])
    assert params["message_id"] == f"{ACCT}:SENT:9" and params["folder"] == "Odeslan&AOE-"
    assert not core.get_or_fetch_message_body.called, "no blocking direct fetch"


def test_body_can_be_requested_again_after_completion(win):
    w, core = win
    w.show_folder_view("inbox")
    synced(w, [header(1)])
    msg = w.messages[0]
    w._request_message_body(msg)
    w.handle_backend_event(SimpleNamespace(
        event_type="message.body_failed", request_id="r", account_id=ACCT,
        payload=json.dumps({"message_id": msg["id"]})))
    core.execute.reset_mock()
    w._request_message_body(msg)
    assert [c.args[0] for c in core.execute.call_args_list] == ["message.get_body"]


def test_missing_sent_folder_is_explained_with_server_folder_names(win):
    w, _core = win
    w.show_folder_view("sent", ACCT)
    w.handle_backend_event(SimpleNamespace(
        event_type="folder.sent_not_found", request_id="sync-1", account_id=ACCT,
        payload=json.dumps({"account_id": ACCT, "sent_folder": None, "folders": ["INBOX", "Archiv", "Odchozí"]})))
    text = w.txt_preview_headers.GetLabel()
    assert "nebyla nalezena" in text and "Odchozí" in text
    assert "nebyla nalezena" in w.GetStatusBar().GetStatusText(0)


def test_found_sent_folder_is_named(win):
    w, _core = win
    w.handle_backend_event(SimpleNamespace(
        event_type="folder.sent_found", request_id="sync-1", account_id=ACCT,
        payload=json.dumps({"account_id": ACCT, "sent_folder": "Odeslaná", "folders": ["INBOX", "Odeslaná"]})))
    assert "Odeslaná" in w._sent_folder_explanation(ACCT)
    assert "synchronizována" in w._sent_folder_explanation("acc:jiny@x.cz")


def test_failed_sync_is_reported_not_swallowed(win, monkeypatch):
    import easymail.ui.main_window as mw

    w, _core = win
    boxes = []
    monkeypatch.setattr(mw.wx, "MessageBox", lambda text, *a, **k: boxes.append(text))
    w.show_folder_view("sent", ACCT)
    failed = SimpleNamespace(
        event_type="folder.sync_failed", request_id="sync-1", account_id=ACCT,
        payload=json.dumps({"account_id": ACCT, "code": "NETWORK_UNAVAILABLE", "message_key": "imap.read_failed"}))
    w.handle_backend_event(failed)
    assert "nezdařila" in w.GetStatusBar().GetStatusText(0)
    assert len(boxes) == 1 and "imap.read_failed" in boxes[0], "said in a dialog: the status bar is not announced"
    w.handle_backend_event(failed)
    assert len(boxes) == 1, "the same failure of the periodic sync is not said again"
    assert "imap.read_failed" in w.txt_preview_headers.GetLabel()
    w.handle_backend_event(SimpleNamespace(event_type="sync.completed", request_id="sync-1",
                                           account_id=None, payload="{}"))
    assert "nezdařila" in w.GetStatusBar().GetStatusText(0), "error stays visible"
