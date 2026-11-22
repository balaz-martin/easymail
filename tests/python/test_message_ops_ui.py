"""Delete, permanent delete, move and copy in the UI: server first, list after (§4.3)."""

import json
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.main_window as main_window
from easymail.ui.main_window import EasyMailMainWindow, message_source_folder, remote_error_text

ACCT = "acc:jan@seznam.cz"


class InlineThread:
    def __init__(self, target=None, args=(), daemon=None, **_):
        self._target, self._args = target, args

    def start(self):
        self._target(*self._args)


class CoreError(RuntimeError):
    def __init__(self, code, key):
        super().__init__(f"{code}: {key}")
        self.code, self.message_key = code, key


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
def win(wx_app, monkeypatch):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.delete_message.return_value = json.dumps({"outcome": "done"})
    core.move_message.return_value = json.dumps({"outcome": "done"})
    core.list_folders.return_value = json.dumps([
        {"remote_name": "INBOX", "display_name": "INBOX", "special_use": "\\Inbox"},
        {"remote_name": "Archiv", "display_name": "Archiv", "special_use": None},
    ])
    w = EasyMailMainWindow(core=core)
    w._trigger_background_list_messages = lambda force=False: None
    monkeypatch.setattr(main_window.threading, "Thread", InlineThread)
    monkeypatch.setattr(main_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    boxes = []
    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: boxes.append(a) or wx.YES)
    w.show_folder_view("inbox")
    w._merge_incoming_messages([
        {"id": f"{ACCT}:INBOX:{u}", "uid": u, "account_id": ACCT, "subject": f"S{u}", "sender": "Eva", "date": "dnes"}
        for u in (1, 2)
    ])
    w.list_messages.Select(0)
    yield w, core, boxes
    w.Destroy()


def ids(w):
    return [m["id"] for m in w.messages]


def test_delete_moves_to_trash_and_removes_row_after_server_confirms(win):
    w, core, boxes = win
    first = w.messages[0]["id"]
    w.delete_selected_message()
    core.delete_message.assert_called_once_with(first, False)
    assert first not in ids(w)
    assert "přesunuta do koše" in w.GetStatusBar().GetStatusText(0)
    assert boxes == [], "delete to Trash needs no confirmation"


def test_failed_delete_keeps_the_message_and_explains(win):
    w, core, boxes = win
    core.delete_message.side_effect = CoreError("MESSAGE_NOT_FOUND", "folder.trash_not_found")
    before = ids(w)
    w.delete_selected_message()
    assert ids(w) == before
    assert "nebyl nalezen koš" in boxes[-1][0] and "Nic nebylo smazáno" in boxes[-1][0]


def test_permanent_delete_always_asks_first(win, monkeypatch):
    w, core, _ = win
    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: wx.NO)
    w.delete_selected_message(permanent=True)
    core.delete_message.assert_not_called()

    asked = []
    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: asked.append(a[0]) or wx.YES)
    target = w.messages[0]["id"]
    w.delete_selected_message(permanent=True)
    assert "trvale" in asked[0] and "nelze vrátit" in asked[0]
    core.delete_message.assert_called_once_with(target, True)


def test_unsafe_expunge_and_unknown_results_are_reported_not_hidden(win):
    w, core, boxes = win
    core.delete_message.side_effect = CoreError("IMAP_CONFLICT", "imap.expunge_unsafe")
    w.delete_selected_message(permanent=True)
    assert "nic se nesmazalo" in boxes[-1][0]
    core.delete_message.side_effect = CoreError("IMAP_CONFLICT", "imap.result_unknown")
    w.delete_selected_message()
    assert "není jisté" in boxes[-1][0]
    assert len(w.messages) == 2


def test_move_offers_real_folders_and_removes_row_only_on_success(win, monkeypatch):
    w, core, _ = win
    shown = {}

    class FakeDialog:
        def __init__(self, parent, is_copy=False, folders=None, source_remote_name=None):
            shown.update(folders=folders, source=source_remote_name, is_copy=is_copy)
            self.selected_folder, self.selected_label = "Archiv", "Archiv"

        def ShowModal(self):
            return wx.ID_OK

        def Destroy(self):
            pass

    monkeypatch.setattr(main_window, "MoveMessageDialog", FakeDialog)
    target = w.messages[0]["id"]
    w.move_selected_message()
    core.list_folders.assert_called_with(ACCT)
    assert shown["source"] == "INBOX"
    assert [f["remote_name"] for f in shown["folders"]] == ["INBOX", "Archiv"]
    core.move_message.assert_called_once_with(target, "Archiv", False)
    assert target not in ids(w)

    copied = w.messages[0]["id"]
    w.list_messages.Select(0)
    w.move_selected_message(is_copy=True)
    core.move_message.assert_called_with(copied, "Archiv", True)
    assert copied in ids(w), "a copy keeps the original"


def test_move_fallback_tells_the_user_the_original_is_only_marked(win, monkeypatch):
    w, core, _ = win
    core.move_message.return_value = json.dumps({"outcome": "marked_deleted"})
    w._on_remote_message_op_done("x", "marked_deleted", None, "Zpráva byla přesunuta.", False)
    assert "označena ke smazání" in w.GetStatusBar().GetStatusText(0)


def test_error_texts_and_source_folder():
    assert "Shift+Delete" in remote_error_text(CoreError("IMAP_CONFLICT", "message.already_in_trash"))
    assert "Přihlaste se" in remote_error_text(CoreError("AUTH_REQUIRED", "x"))
    assert message_source_folder({"id": f"{ACCT}:SENT:4", "folder": "Odeslan&AOE-"}) == "Odeslan&AOE-"
    assert message_source_folder({"id": f"{ACCT}:INBOX:4"}) == "INBOX"
