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


_SHOWN_WINDOW_CHECK = r"""
import json, os, sys, time
from unittest.mock import MagicMock
import wx
sys.path.insert(0, os.environ["EASYMAIL_TESTS_DIR"])
from test_performance_ui import rows, N
from easymail.ui.main_window import EasyMailMainWindow

app = wx.App()
core = MagicMock()
core.list_accounts.return_value = "[]"
core.list_messages.return_value = "[]"
w = EasyMailMainWindow(core=core)
w._trigger_background_list_messages = lambda force=False: None
w.Show()
wx.SafeYield(w)  # realized, as in the running app (and GTK's AT-SPI bridge loaded with a screen reader)
w._apply_loaded_view(w._prepare_loaded_view(rows(0, N), w._view_snapshot(), w._order_state(), {}))
w.list_messages.Select(500)
selected = w.messages[500]
start = time.perf_counter()
w._merge_incoming_messages(rows(N, N + 200))
live_new = (time.perf_counter() - start) * 1000
out = {"live_new": live_new, "selected_kept": w.messages[w.list_messages.GetFirstSelected()] is selected,
       "count": w.list_messages.GetItemCount(), "first_uid": w.messages[0]["uid"]}
doomed = w.messages[700]
after = w.messages[701]
w.list_messages.Select(700)
start = time.perf_counter()
w._remove_message_from_list_and_refocus(str(doomed["id"]))
out["delete"] = (time.perf_counter() - start) * 1000
out["next_selected"] = w.messages[w.list_messages.GetFirstSelected()] is after
out["count_after_delete"] = w.list_messages.GetItemCount()
out["gone"] = all(m is not doomed for m in w.all_messages)
w.Destroy()
print(json.dumps(out))
"""


@pytest.mark.skipif(wx.Platform != "__WXGTK__", reason="GtkTreeView model updates (Linux)")
def test_shown_list_new_mail_and_delete_stay_within_budget():
    """The message list as in the running app: shown and realized. With
    GTK's AT-SPI bridge loaded (a screen reader runs) a model Reset rebuilt
    every row: 106 ms for 20,000 messages, 483 ms for 100,000. New mail on
    top and one deleted message are now told to GTK as just that change.
    In its own process: the event loop it needs must not change the timing
    of the other tests."""
    import json
    import subprocess
    import sys

    here = os.path.dirname(os.path.abspath(__file__))
    env = dict(os.environ, EASYMAIL_TESTS_DIR=here,
               PYTHONPATH=os.path.join(here, "..", "..", "python") + os.pathsep + os.environ.get("PYTHONPATH", ""))
    done = subprocess.run([sys.executable, "-c", _SHOWN_WINDOW_CHECK], env=env, capture_output=True,
                          text=True, timeout=300)
    assert done.returncode == 0, done.stderr[-2000:]
    out = json.loads(done.stdout.strip().splitlines()[-1])
    print(f"\n§10.5 shown list, {N} messages: live 200 new {out['live_new']:.1f} ms, "
          f"delete one {out['delete']:.1f} ms")
    assert out["count"] == N + 200 and out["first_uid"] == N + 200
    assert out["selected_kept"], "the selected message stays selected when new mail arrives"
    assert out["count_after_delete"] == N + 199 and out["gone"]
    assert out["next_selected"], "after a delete the next message is selected"
    assert out["live_new"] < GUI_BUDGET_MS, f"live new: {out['live_new']:.1f} ms"
    assert out["delete"] < GUI_BUDGET_MS, f"delete: {out['delete']:.1f} ms"
