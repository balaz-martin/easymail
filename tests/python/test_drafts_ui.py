"""Drafts folder and composer draft lifecycle in the UI (§12, §29 step 7)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.main_window as main_window
from easymail.ui.composer_window import MessageComposerWindow
from easymail.ui.main_window import EasyMailMainWindow, format_local_timestamp

ACCT = "acc:jan@seznam.cz"
DRAFT = {"id": "d-1", "account_id": ACCT, "revision": 3, "to": ["Eva <eva@firma.cz>"], "cc": [], "bcc": [],
         "subject": "Nabídka", "body": "Dobrý den,\nposílám nabídku.", "attachments": [],
         "updated_at": "2026-11-19T10:05:00.123456789+00:00"}


class InlineThread:
    """Runs the worker immediately: tests never pump the wx event loop."""

    def __init__(self, target=None, args=(), daemon=None, **_):
        self._target, self._args = target, args

    def start(self):
        self._target(*self._args)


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
    core.list_messages.return_value = "[]"
    core.get_cached_message_body.return_value = None
    drafts = [dict(DRAFT)]

    def query(kind, params=None):
        if kind == "draft.list":
            return json.dumps(drafts)
        return "[]"

    core.query.side_effect = query
    w = EasyMailMainWindow(core=core)
    # Patched only after construction: the deferred startup wizard is modal and
    # must never run inline (it would block the test run).
    monkeypatch.setattr(main_window.threading, "Thread", InlineThread)
    monkeypatch.setattr(main_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    yield w, core, drafts
    w.Destroy()


def status(w):
    return w.GetStatusBar().GetStatusText(0)


def test_drafts_tree_node_has_drafts_role(win):
    w, _core, _ = win
    node = w._add_account_to_tree({"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"})
    roles = []
    child, cookie = w.tree_folders.GetFirstChild(node)
    while child.IsOk():
        roles.append((w.tree_folders.GetItemText(child), (w.tree_folders.GetItemData(child) or {}).get("role")))
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    assert ("Koncepty", "drafts") in roles


def test_drafts_view_lists_stored_drafts_for_the_account(win):
    w, core, _ = win
    w.show_drafts_view(ACCT)
    core.query.assert_any_call("draft.list", json.dumps({"account_id": ACCT}))
    assert len(w.messages) == 1
    row = w.messages[0]
    assert row["status"] == "Koncept"
    assert row["sender"] == "Komu: Eva <eva@firma.cz>"
    assert row["subject"] == "Nabídka"
    assert w.list_messages.GetItemCount() == 1
    assert "1 koncept" in status(w)


def test_empty_drafts_view_says_so(win):
    w, _core, drafts = win
    drafts.clear()
    w.show_drafts_view(ACCT)
    assert w.messages == []
    assert w.txt_preview_headers.GetLabel() == "Žádné koncepty."


def test_selecting_a_draft_previews_it_without_server_fetch(win):
    w, core, _ = win
    w.show_drafts_view(ACCT)
    w.on_message_selected(SimpleNamespace(GetIndex=lambda: 0))
    assert w.txt_preview.GetValue() == DRAFT["body"]
    assert w.txt_preview_headers.GetLabel().startswith("Koncept |")
    core.get_or_fetch_message_body.assert_not_called()


def test_enter_on_a_draft_reopens_it_in_the_composer(win, monkeypatch):
    w, _core, _ = win
    opened = []
    monkeypatch.setattr(w, "open_new_composer",
                        lambda initial_draft=None, title="": opened.append((initial_draft, title)))
    w.show_drafts_view(ACCT)
    w.open_message_reader(w.messages[0])
    assert opened == [(DRAFT, "Koncept")]


def test_server_actions_are_refused_for_drafts(win, monkeypatch):
    w, _core, _ = win
    w.show_drafts_view(ACCT)
    called = []
    monkeypatch.setattr(w, "reply_to_selected", lambda reply_all=False: called.append("reply"))
    monkeypatch.setattr(w, "toggle_current_read_state", lambda: called.append("read"))
    w.on_action("msg.reply")
    w.on_action("msg.toggle_read")
    assert called == []
    assert "není pro koncepty dostupná" in status(w)


def test_deleting_a_draft_requires_confirmation(win, monkeypatch):
    w, core, drafts = win
    w.show_drafts_view(ACCT)
    w.list_messages.Select(0)
    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: wx.NO)
    w.delete_selected_message()
    assert not any(c.args and c.args[0] == "composer.delete_draft" for c in core.execute.call_args_list)

    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: wx.YES)
    core.execute.side_effect = lambda *a: drafts.clear()
    w.delete_selected_message()
    core.execute.assert_called_with("composer.delete_draft", json.dumps({"draft_id": "d-1"}))
    assert w.messages == [], "list reloads after deletion"


def test_draft_saved_event_refreshes_open_drafts_view(win):
    w, _core, drafts = win
    w.show_drafts_view(ACCT)
    drafts.append(dict(DRAFT, id="d-2", subject="Druhý"))
    w.handle_backend_event(SimpleNamespace(event_type="draft.saved", request_id=None, account_id=None,
                                           payload=json.dumps({"draft_id": "d-2"})))
    assert [m["draft"]["id"] for m in w.messages] == ["d-1", "d-2"]


def test_local_timestamp_handles_nanoseconds_and_garbage():
    assert format_local_timestamp("2026-11-19T10:05:00.123456789+00:00")[:10] in ("19.11.2026", "20.11.2026")
    assert format_local_timestamp("nesmysl") == "nesmysl"


# --- composer ---------------------------------------------------------------

class RecordingCore:
    def __init__(self, fail=False):
        self.commands, self.fail = [], fail

    def execute(self, cmd, params=None):
        if self.fail:
            raise RuntimeError("STORAGE_CORRUPT: draft.save_failed")
        self.commands.append((cmd, json.loads(params)))
        return "req"

    def query(self, *_a, **_k):
        return "[]"


ACCOUNTS = [{"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"}]


def test_repeated_saves_keep_one_draft_id(wx_app):
    core = RecordingCore()
    c = MessageComposerWindow(None, core=core, accounts=ACCOUNTS)
    try:
        c.txt_body.SetValue("a")
        assert c.save_draft() is True
        c.txt_body.SetValue("ab")
        assert c.save_draft() is True
        ids = {p["draft_id"] for _cmd, p in core.commands}
        assert len(ids) == 1 and None not in ids
        assert c.draft_id in ids
        assert not c.is_dirty
    finally:
        c.Destroy()


def test_reopened_draft_keeps_its_id(wx_app):
    core = RecordingCore()
    c = MessageComposerWindow(None, core=core, accounts=ACCOUNTS, initial_draft=DRAFT)
    try:
        assert not c.is_dirty, "loading a draft is not an edit"
        c.txt_body.AppendText(" Doplněno.")
        c.save_draft()
        assert core.commands[-1][1]["draft_id"] == "d-1"
    finally:
        c.Destroy()


def test_edit_arms_one_shot_inactivity_autosave(wx_app):
    c = MessageComposerWindow(None, core=RecordingCore(), accounts=ACCOUNTS)
    try:
        assert not c.autosave_timer.IsRunning(), "an untouched editor does not autosave"
        c.txt_subject.SetValue("Předmět")
        assert c.autosave_timer.IsRunning()
        assert c.autosave_timer.IsOneShot()
        assert c.autosave_timer.GetInterval() == 30_000
        c.save_draft()
        assert not c.autosave_timer.IsRunning()
    finally:
        c.Destroy()


def test_failed_save_is_reported_and_keeps_changes(wx_app, monkeypatch):
    shown = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: shown.append(a[0]) or wx.OK)
    c = MessageComposerWindow(None, core=RecordingCore(fail=True), accounts=ACCOUNTS)
    try:
        c.txt_body.SetValue("text")
        assert c.save_draft(manual=True) is False
        assert c.is_dirty
        assert shown and shown[0].startswith("Chyba při ukládání konceptu")
    finally:
        c.Destroy()


def test_without_backend_or_account_nothing_is_claimed_saved(wx_app):
    c = MessageComposerWindow(None, core=None, accounts=ACCOUNTS)
    try:
        c.txt_body.SetValue("text")
        assert c.save_draft() is False
        assert "nelze uložit" in c.lbl_status.GetLabel()
    finally:
        c.Destroy()
    c = MessageComposerWindow(None, core=RecordingCore(), accounts=[])
    try:
        assert c.save_draft() is False
        assert "přidejte e-mailový účet" in c.lbl_status.GetLabel()
    finally:
        c.Destroy()


def test_search_in_drafts_looks_at_the_drafts_not_the_server_index(win):
    w, core, drafts = win
    drafts.append(dict(DRAFT, id="d-2", subject="Pozvánka", body="Přijďte na oslavu", to=["petr@firma.cz"]))
    w.show_drafts_view(ACCT)
    w.txt_search.SetValue("oslavu")
    w.on_search_enter(None)
    assert [m["draft"]["id"] for m in w.messages] == ["d-2"]
    assert "v Konceptech: 1 výsledek z 2" in w.GetStatusBar().GetStatusText(0)
    core.search_messages.assert_not_called()
    w.txt_search.SetValue("petr@firma")
    w.on_search_enter(None)
    assert len(w.messages) == 1, "recipients are searched too"
    w.txt_search.SetValue("")
    w.on_search_enter(None)
    assert len(w.messages) == 2
