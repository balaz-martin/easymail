"""Fast moving through folders and messages (§3.2, §10.5).

* One key press handles the row once (wx sends "selected" and "focused").
* The GUI thread never waits for the database: a busy database is read by a
  worker; a body that is not stored is fetched from the server only once the
  selection rests.
* Opening a folder needs no database call for its folder record, and a folder
  opened again shortly after is not synchronised again.
"""

import json
import time
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

import easymail.easymail_python as em
import easymail.ui.main_window as mw
from easymail.ui.main_window import EasyMailMainWindow

ACCT = "acc:jan@example.test"
CUSTOM = {"id": f"{ACCT}:Projekty", "account_id": ACCT, "remote_name": "Projekty", "display_name": "Projekty",
          "special_use": None, "selectable": True}


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def rows(n):
    return [{"id": f"{ACCT}:INBOX:{u}", "uid": u, "account_id": ACCT, "folder_id": f"{ACCT}:INBOX",
             "folder": "INBOX", "subject": f"Zpráva {u}", "sender": "Eva <eva@example.test>",
             "date": "Mon, 17 Nov 2026 10:00:00 +0100", "flags": [], "is_read": True, "has_attachments": False}
            for u in range(n, 0, -1)]


@pytest.fixture
def win(wx_app):
    core = MagicMock()
    core.list_accounts.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.query.return_value = "[]"
    core.peek_cached_message.return_value = json.dumps({"body": None})
    core.is_offline.return_value = False
    w = EasyMailMainWindow(core=core)
    w._trigger_background_list_messages = lambda force=False: None
    w._apply_loaded_view(w._prepare_loaded_view(rows(50), w._view_snapshot(), w._order_state(), {}))
    yield w, core
    w.Destroy()


def select(w, i):
    """A key press in the list: wx selects and focuses the row (two events)."""
    w.list_messages.Select(i)
    w.list_messages.Focus(i)


def body_requests(core):
    return [c for c in core.execute.call_args_list if c.args and c.args[0] == "message.get_body"]


def test_one_key_press_handles_the_row_once(win):
    w, core = win
    core.peek_cached_message.return_value = json.dumps({"body": "Text"})
    core.peek_cached_message.reset_mock()  # loading the list selected the first row
    select(w, 3)  # EVT_LIST_ITEM_SELECTED and EVT_LIST_ITEM_FOCUSED
    w.on_message_selected(SimpleNamespace(GetIndex=lambda: 3))  # a list refresh re-selects it
    assert core.peek_cached_message.call_count == 1
    assert w.txt_preview.GetValue() == "Text"


def test_cached_body_needs_no_server_request(win):
    w, core = win
    core.peek_cached_message.return_value = json.dumps(
        {"body": "Uložený text", "authentication": {"verdict": "pass", "short_cs": "Odesílatel ověřen"}})
    select(w, 1)
    assert w.txt_preview.GetValue() == "Uložený text"
    assert w.messages[1]["authentication"]["verdict"] == "pass"
    assert w.txt_preview_headers.GetLabel().endswith("| Odesílatel ověřen")
    assert not body_requests(core)


def test_body_from_the_server_only_once_the_selection_rests(win, monkeypatch):
    w, core = win
    timers = []

    class FakeCallLater:
        def __init__(self, ms, fn, *a):
            self.ms, self.fn, self.stopped = ms, fn, False
            timers.append(self)

        def Stop(self):
            self.stopped = True

    monkeypatch.setattr(wx, "CallLater", FakeCallLater)
    for i in (1, 2, 3):  # arrowing past three messages that are not stored
        select(w, i)
    assert not body_requests(core), "nothing is downloaded while moving"
    assert [t.ms for t in timers] == [w.BODY_FETCH_DELAY_MS] * 3
    assert [t.stopped for t in timers] == [True, True, False]
    timers[-1].fn()  # the selection rested on the third message
    calls = body_requests(core)
    assert len(calls) == 1 and json.loads(calls[0].args[1])["message_id"] == w.messages[3]["id"]
    timers[0].fn()  # a stale timer that fired anyway must not fetch a message the user left
    assert len(body_requests(core)) == 1


def test_busy_database_never_blocks_the_gui_thread(win, monkeypatch):
    w, core = win
    core.peek_cached_message.return_value = json.dumps({"busy": True})
    started = []

    class Deferred:
        def __init__(self, target=None, daemon=None, **_):
            self.target = target

        def start(self):
            started.append(self.target)

    monkeypatch.setattr(mw.threading, "Thread", Deferred)
    monkeypatch.setattr(wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))

    def slow_load(_msg_id):
        time.sleep(0.2)  # the database is held by a folder load
        return json.dumps({"body": "Text z mezipaměti"})

    core.load_cached_message.side_effect = slow_load
    start = time.perf_counter()
    select(w, 4)
    gui_ms = (time.perf_counter() - start) * 1000
    assert gui_ms < 50, f"GUI thread waited {gui_ms:.0f} ms"
    assert w.txt_preview.GetValue() == "Načítám tělo zprávy..."
    started[0]()  # the worker runs (here: in the test thread)
    assert w.txt_preview.GetValue() == "Text z mezipaměti"
    assert not body_requests(core)

    # The user moved on before the worker finished: its result is dropped.
    select(w, 5)
    select(w, 6)
    started[1]()
    assert w.txt_preview.GetValue() == "Načítám tělo zprávy..."


def test_opening_folders_reads_folder_records_once_and_syncs_once(win):
    w, core = win
    core.list_folders.return_value = json.dumps([CUSTOM])
    data = {"account_id": ACCT, "remote_name": "Projekty"}
    for _ in range(3):  # back and forth
        assert w.server_folder_for_node(ACCT, data)["id"] == CUSTOM["id"]
        w.show_server_folder_view(ACCT, CUSTOM)
    assert core.list_folders.call_count == 1, "folder record from the cache"
    syncs = [c for c in core.execute.call_args_list if c.args and c.args[0] == "sync.folder"]
    assert len(syncs) == 1, "reopened within FOLDER_RESYNC_SECONDS: not synchronised again"
    assert w.sync_open_folder(force=True)
    # A sync batch with the same folders keeps the cache; a new folder drops it.
    same = {"account_id": ACCT, "folders": [{"remote_name": "Projekty"}]}
    w._note_folder_changes("folder.synced", same, ACCT)
    assert ACCT in w._folder_cache
    w._note_folder_changes("folder.synced", {"account_id": ACCT, "folders": ["Projekty", "Nová"]}, ACCT)
    assert ACCT not in w._folder_cache


def test_folder_selection_delay_is_short():
    assert EasyMailMainWindow.FOLDER_SELECT_DELAY_MS <= 120
    assert EasyMailMainWindow.BODY_FETCH_DELAY_MS <= 150


def test_keyboard_moves_with_a_real_core_stay_fast(wx_app, tmp_path):
    """A row change with the real core (encrypted database, cache lookup) costs little."""
    core = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    core.start()
    w = EasyMailMainWindow(core=core)
    try:
        w._trigger_background_list_messages = lambda force=False: None
        w._apply_loaded_view(w._prepare_loaded_view(rows(400), w._view_snapshot(), w._order_state(), {}))
        assert json.loads(core.peek_cached_message("neexistuje")) == {"body": None}
        assert json.loads(core.load_cached_message("neexistuje")) == {"body": None}
        times = []
        for i in range(1, 101):
            start = time.perf_counter()
            select(w, i)
            times.append((time.perf_counter() - start) * 1000)
        times.sort()
        p95 = times[94]
        print(f"\nrow change with the real core: p95 {p95:.2f} ms")
        assert p95 < 20
    finally:
        w.Destroy()
        core.shutdown(1000)

