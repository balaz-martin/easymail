"""Full-text search in the main window (§14): core result, scope, count, stale results."""

import json
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui import main_window
from easymail.ui.main_window import EasyMailMainWindow, czech_count, search_summary_text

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
    w._trigger_background_list_messages = lambda force=False: None
    yield w, core
    w.Destroy()


class _InlineThread:
    """Runs the worker on the calling thread (no event loop needed in tests)."""

    def __init__(self, target, daemon=None, args=(), **_kw):
        self._target, self._args = target, args

    def start(self):
        self._target(*self._args)


def run_search(w, term, monkeypatch):
    """Run on_search_enter with the worker and CallAfter executed inline.

    Pumping the real event loop (wx.Yield) would also run the deferred
    startup account wizard, which is modal.
    """
    monkeypatch.setattr(main_window.threading, "Thread", _InlineThread)
    monkeypatch.setattr(main_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    w.txt_search.SetValue(term)
    w.on_search_enter(None)


def result(messages, total=None, missing=0, scope_known=True):
    return json.dumps({
        "messages": messages, "returned": len(messages),
        "total_matches": len(messages) if total is None else total,
        "bodies_not_searched": missing, "scope_known": scope_known,
    })


def test_czech_plural_forms():
    assert czech_count(1, "zpráva", "zprávy", "zpráv") == "1 zpráva"
    assert czech_count(3, "zpráva", "zprávy", "zpráv") == "3 zprávy"
    assert czech_count(0, "zpráva", "zprávy", "zpráv") == "0 zpráv"
    assert czech_count(12, "zpráva", "zprávy", "zpráv") == "12 zpráv"


def test_summary_names_scope_count_truncation_and_unsearched_bodies():
    text = search_summary_text("faktura", "Doručená pošta", {
        "messages": [{}] * 2, "returned": 2, "total_matches": 7, "bodies_not_searched": 3,
    })
    assert "„faktura“" in text and "Doručená pošta" in text
    assert "nalezeno 7 zpráv" in text and "zobrazeno prvních 2" in text
    assert "u 3 zpráv není staženo tělo, prohledány byly jen hlavičky" in text
    single = search_summary_text("x", "Odeslaná pošta", {"messages": [{}], "total_matches": 1})
    assert single == "Hledání „x“ v rozsahu Odeslaná pošta: nalezeno 1 zpráva."


def test_search_uses_core_result_for_current_view(win, monkeypatch):
    w, core = win
    w.all_messages = [{"id": f"{ACCT}:INBOX:5", "subject": "faktura v seznamu"}]
    hit = {"id": f"{ACCT}:INBOX:1", "uid": 1, "account_id": ACCT, "subject": "Faktura", "sender": "Eva"}
    core.search_messages.return_value = result([hit], missing=1)

    run_search(w, "faktura", monkeypatch)

    args, kwargs = core.search_messages.call_args
    assert args == ("faktura",) and kwargs["folder_id"] == "INBOX"
    assert kwargs["limit"] == EasyMailMainWindow.SEARCH_RESULT_LIMIT
    # Only what the core found — no Python-side substring matching is merged in.
    assert [m["id"] for m in w.messages] == [hit["id"]]
    assert w.last_search_summary.startswith("Hledání „faktura“ v rozsahu Doručená pošta: nalezeno 1 zpráva")
    assert "u 1 zprávy není staženo tělo" in w.last_search_summary
    assert w.GetStatusBar().GetStatusText(0) == w.last_search_summary


def test_first_page_is_shown_before_the_counts_and_then_the_summary_is_completed(win, monkeypatch):
    w, core = win
    hits = [{"id": f"{ACCT}:INBOX:{u}", "uid": u, "account_id": ACCT, "subject": "Faktura"} for u in (9, 8)]
    page = json.loads(result(hits))
    page.update(total_matches=2, counts_pending=True)
    core.search_messages.return_value = json.dumps(page)
    core.search_counts.return_value = json.dumps({"total_matches": 640, "bodies_not_searched": 12, "scope_known": True})
    shown = []
    real = w._on_search_completed

    def spy(*args):
        real(*args)
        shown.append((list(m["id"] for m in w.messages), w.last_search_summary))

    monkeypatch.setattr(w, "_on_search_completed", spy)
    run_search(w, "faktura", monkeypatch)

    assert core.search_messages.call_args.kwargs["with_counts"] is False
    ids, first_summary = shown[0]
    assert ids == [h["id"] for h in hits], "the page is listed before the counts exist"
    assert "zobrazeno 2 výsledky, celkový počet se zjišťuje" in first_summary
    core.search_counts.assert_called_once_with("faktura", folder_id="INBOX")
    assert "nalezeno 640 zpráv" in w.last_search_summary and "zobrazeno prvních 2" in w.last_search_summary
    assert "u 12 zpráv není staženo tělo" in w.last_search_summary
    assert w.GetStatusBar().GetStatusText(0) == w.last_search_summary


def test_late_counts_of_a_superseded_search_are_dropped_and_failures_are_said(win):
    w, _core = win
    page = dict(json.loads(result([{"id": "a"}])), counts_pending=True)
    w._search_generation = 3
    w.last_search_summary = "novější hledání"
    w._on_search_counts(2, w._current_folder_id, "x", "Doručená pošta", page, {"total_matches": 9})
    assert w.last_search_summary == "novější hledání"
    w._on_search_counts(3, w._current_folder_id, "x", "Doručená pošta", page, None)
    assert w.last_search_summary.endswith("zobrazeno 1 výsledek, celkový počet se nepodařilo zjistit.")


def test_search_in_sent_view_passes_sent_scope(win, monkeypatch):
    w, core = win
    w.show_folder_view("sent", ACCT)
    core.search_messages.return_value = result([], scope_known=False)
    run_search(w, "nabídka", monkeypatch)
    assert core.search_messages.call_args.kwargs["folder_id"] == f"{ACCT}:SENT"
    assert "Odeslaná pošta" in w.last_search_summary
    assert "složka zatím nebyla synchronizována" in w.last_search_summary


def test_superseded_or_cancelled_search_result_is_dropped(win):
    w, _core = win
    w.all_messages = [{"id": "keep"}]
    w.messages = [{"id": "keep"}]
    w._search_generation = 4
    w.cancel_search()  # Escape
    w._on_search_completed(4, w._current_folder_id, "x", "Doručená pošta", json.loads(result([{"id": "stale"}])), None)
    assert [m["id"] for m in w.messages] == ["keep"]

    generation = w._search_generation
    w.show_folder_view("sent", ACCT)  # folder switch also supersedes
    w._on_search_completed(generation, "INBOX", "x", "Doručená pošta", json.loads(result([{"id": "stale"}])), None)
    assert all(m.get("id") != "stale" for m in w.messages)


def test_search_failure_is_reported_with_code_not_swallowed(win, monkeypatch):
    w, core = win
    w.messages = [{"id": "keep"}]
    err = RuntimeError("STORAGE_CORRUPT: search.exec_failed")
    err.code = "STORAGE_CORRUPT"
    core.search_messages.side_effect = err
    run_search(w, "tajne heslo", monkeypatch)
    status = w.GetStatusBar().GetStatusText(0)
    assert "Vyhledávání se nezdařilo" in status and "STORAGE_CORRUPT" in status
    assert "tajne" not in status
    assert [m["id"] for m in w.messages] == ["keep"]


def test_empty_term_restores_folder_without_calling_core(win):
    w, core = win
    w.all_messages = [{"id": "a"}, {"id": "b"}]
    w.messages = []
    w.txt_search.SetValue("   ")
    w.on_search_enter(None)
    core.search_messages.assert_not_called()
    assert [m["id"] for m in w.messages] == ["a", "b"]


ROWS = [{"id": "acc:INBOX:1", "uid": 1, "subject": "Faktura", "sender": "Eva"},
        {"id": "acc:INBOX:2", "uid": 2, "subject": "Oběd", "sender": "Jan"}]


def test_clearing_the_box_shows_the_whole_folder_again(win, monkeypatch):
    w, core = win
    w.all_messages = [dict(r) for r in ROWS]
    core.search_messages.return_value = result([ROWS[0]])
    run_search(w, "faktura", monkeypatch)
    assert [m["subject"] for m in w.messages] == ["Faktura"]
    assert w.messages[0] is w.all_messages[0], "the result row is the folder's row"
    w.txt_search.SetValue("")  # the user deletes the text
    w._run_search(focus_results=False)  # what the typing timer runs
    assert sorted(m["subject"] for m in w.messages) == ["Faktura", "Oběd"], "the whole folder again"
    assert w._active_search == ""


def test_typing_searches_after_a_pause_without_leaving_the_box(win, monkeypatch):
    w, core = win
    w.all_messages = [dict(r) for r in ROWS]
    core.search_messages.return_value = result([ROWS[1]])
    monkeypatch.setattr(main_window.threading, "Thread", _InlineThread)
    monkeypatch.setattr(main_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    w.txt_search.SetValue("oběd")  # text event: the timer starts
    assert w._search_timer.IsRunning() and not core.search_messages.called
    w._search_timer.Stop()
    w._run_search(focus_results=False)
    assert [m["subject"] for m in w.messages] == ["Oběd"]


def test_a_sync_during_a_search_keeps_the_result(win, monkeypatch):
    w, core = win
    w.all_messages = [dict(r) for r in ROWS]
    core.search_messages.return_value = result([ROWS[0]])
    run_search(w, "faktura", monkeypatch)
    # New mail arrives while the search is shown: it is not mixed in, the
    # search runs again instead.
    w._merge_incoming_messages([{"uid": 3, "account_id": "acc", "folder_role": "inbox", "subject": "Nové",
                                 "sender": "X", "date": "", "flags": []}])
    assert [m["subject"] for m in w.messages] == ["Faktura"]
    assert w._search_timer.IsRunning(), "the search follows the new data"
    w._search_timer.Stop()


def test_switching_the_folder_ends_the_search(win, monkeypatch):
    w, core = win
    w.all_messages = [dict(r) for r in ROWS]
    core.search_messages.return_value = result([ROWS[0]])
    run_search(w, "faktura", monkeypatch)
    w.show_folder_view("sent", "acc")
    assert w.txt_search.GetValue() == "" and w._active_search == ""
    assert not w._search_timer.IsRunning(), "emptying the box does not start a search"


def test_the_search_box_can_be_hidden_and_comes_back_with_ctrl_e(win, monkeypatch):
    w, core = win
    w.all_messages = [dict(r) for r in ROWS]
    core.search_messages.return_value = result([ROWS[0]])
    run_search(w, "faktura", monkeypatch)
    item = w.GetMenuBar().items_by_action["view.toggle_search"][0]
    assert item.IsCheckable() and item.IsChecked()

    w.on_action("view.toggle_search")
    assert not w.search_visible and not w.txt_search.IsShown()
    assert len(w.messages) == 2, "hiding the box ends the search"
    assert not item.IsChecked()
    assert json.loads(core.save_settings.call_args[0][0])["display.show_search"] is False
    assert "Ctrl+Shift+F" in w.GetStatusBar().GetStatusText(0)

    w.focus_search()  # Ctrl+Shift+F
    assert w.search_visible and w.txt_search.IsShown() and item.IsChecked()
    assert json.loads(core.save_settings.call_args[0][0])["display.show_search"] is True
