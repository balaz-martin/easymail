"""Performance targets of §10.5 for the message list on the GUI thread.

The GUI thread must not block for more than 50 ms; keyboard response on a
loaded row p95 < 100 ms; large folders stay navigable. The default run uses
20,000 messages; the reference measurement uses 100,000:

    $env:EASYMAIL_PERF_MESSAGES = "100000"; python -m pytest -q tests/python/test_performance_ui.py -s
"""

import os
import time
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui.main_window import EasyMailMainWindow

N = int(os.environ.get("EASYMAIL_PERF_MESSAGES", "20000"))
GUI_BUDGET_MS = 50.0
KEY_P95_MS = 100.0


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def rows(lo, hi):
    return [{"id": f"acc:INBOX:{u}", "uid": u, "account_id": "acc", "folder_id": "acc:INBOX",
             "subject": f"=?utf-8?q?faktura_=C4=8D=C3=ADslo?= {u}", "sender": f"Odesílatel <o{u % 500}@example.test>",
             "date": "Mon, 17 Nov 2026 10:00:00 +0100", "flags": [], "has_attachments": False}
            for u in range(hi, lo, -1)]


def ms(start):
    return (time.perf_counter() - start) * 1000


@pytest.fixture
def window(wx_app):
    core = MagicMock()
    core.list_accounts.return_value = "[]"
    core.list_messages.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    w._trigger_background_list_messages = lambda force=False: None
    yield w
    w.Destroy()


def best_of(times, fn):
    """Smallest of a few runs: the cost of the code, not of a busy machine."""
    out = []
    for _ in range(times):
        start = time.perf_counter()
        fn()
        out.append(ms(start))
    return min(out)


def test_large_folder_never_blocks_the_gui_thread(window):
    w = window
    # Worker part (background thread in the app): decoding and ordering.
    prepared = w._prepare_loaded_view(rows(0, N), w._view_snapshot(), w._order_state(), {})
    load = best_of(3, lambda: w._apply_loaded_view(prepared))
    assert len(w.messages) == N and w.messages[0]["uid"] == N
    assert "číslo" in w.messages[0]["subject"], "headers decoded in the worker"

    known = {w._message_key(m): m for m in w.all_messages}
    again = w._prepare_loaded_view(rows(0, N), w._view_snapshot(), w._order_state(), known)
    assert again["rows"][0] is w.all_messages[0], "rows already shown keep their identity"
    reload = best_of(3, lambda: w._apply_loaded_view(again))

    start = time.perf_counter()
    assert w._merge_incoming_messages(rows(N, N + 200)) == 200
    live_new = ms(start)
    assert w.messages[0]["uid"] == N + 200, "new mail on top"
    live_known = best_of(3, lambda: w._merge_incoming_messages(rows(N - 200, N)))
    assert len(w.messages) == N + 200, "no duplicates"

    print(f"\n§10.5 GUI thread, {N} messages: load {load:.1f} ms, reload {reload:.1f} ms, "
          f"live 200 new {live_new:.1f} ms, live 200 known {live_known:.1f} ms")
    for name, value in [("load", load), ("reload", reload), ("live new", live_new), ("live known", live_known)]:
        assert value < GUI_BUDGET_MS, f"{name}: {value:.1f} ms"


def test_keyboard_moves_through_a_large_folder_quickly(window):
    w = window
    w._apply_loaded_view(w._prepare_loaded_view(rows(0, N), w._view_snapshot(), w._order_state(), {}))
    times = []
    for i in range(1, 41):
        start = time.perf_counter()
        w.list_messages.Select(i)
        w.list_messages.Focus(i)
        times.append(ms(start))
    times.sort()
    p95 = times[int(len(times) * 0.95) - 1]
    print(f"\n§10.5 keyboard row change, {N} messages: p95 {p95:.1f} ms")
    assert p95 < KEY_P95_MS
    assert w.list_messages.GetFirstSelected() == 40


def test_live_merge_keeps_order_when_new_rows_are_not_the_newest(window):
    w = window
    w._apply_loaded_view(w._prepare_loaded_view(rows(10, 20), w._view_snapshot(), w._order_state(), {}))
    # Older mail found later (e.g. a re-sync): must be sorted in, not put on top.
    w._merge_incoming_messages([dict(r, date="Mon, 03 Nov 2026 10:00:00 +0100") for r in rows(0, 2)])
    assert [m["uid"] for m in w.messages][-2:] == [2, 1]
    assert w.messages[0]["uid"] == 20
