"""Tab reaches every pane of the main window, in reading order (§11).

Regression (Fedora 43, GTK): the panes sat directly in the frame, so Tab
moved only between native GTK widgets and skipped the folder tree and the
message list. They now sit on a root wx.Panel, which runs wx's keyboard
navigation on every platform.
"""

import os
import sys
import time
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui.main_window import EasyMailMainWindow


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


@pytest.fixture
def win(wx_app, monkeypatch):
    # No accounts would open the modal account wizard on the first event loop run.
    monkeypatch.setattr(EasyMailMainWindow, "show_account_wizard", lambda self, *a, **k: None)
    core = MagicMock()
    core.list_accounts.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.query.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    w._trigger_background_list_messages = lambda force=False: None
    # The event loop runs in these tests: no background polling of the mock core.
    for value in vars(w).values():
        if isinstance(value, wx.Timer):
            value.Stop()
    yield w
    # The window's wx.Timers must not fire after the test (their handlers would
    # outlive the MagicMock core); conftest then destroys leftover windows.
    for timer in [v for v in vars(w).values() if isinstance(v, wx.Timer)]:
        timer.Stop()
    w.Destroy()


def _settle(until=None, timeout=2.0):
    """Run the event loop: GTK moves the focus asynchronously (window manager,
    GtkTreeView of the native folder tree). Stops early once `until()` holds."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        wx.Yield()
        if until is not None and until():
            return
        time.sleep(0.02)


def test_panes_sit_on_a_root_panel(win):
    w = win
    assert isinstance(w.root_panel, wx.Panel)
    assert w.root_panel.HasFlag(wx.TAB_TRAVERSAL)
    assert w.splitter_horizontal.GetParent() is w.root_panel
    children = list(w.splitter_horizontal.GetChildren())
    assert children.index(w.tree_folders) < children.index(w.splitter_vertical), "folders come first"


@pytest.mark.skipif(sys.platform != "win32" and not os.environ.get("EASYMAIL_FOCUS_TESTS"),
                    reason="needs real keyboard focus: on Linux run on the desktop with EASYMAIL_FOCUS_TESTS=1 "
                           "(Xvfb has no window manager)")
def test_tab_moves_tree_search_list_preview(win):
    w = win
    w.Show()
    w.Raise()
    _settle(lambda: w.IsActive(), timeout=3.0)
    w.tree_folders.SetFocus()
    _settle(lambda: wx.Window.FindFocus() is w.tree_folders)
    order = [w.tree_folders]
    for _ in range(3):
        before = wx.Window.FindFocus()
        before.Navigate(wx.NavigationKeyEvent.IsForward)
        _settle(lambda: wx.Window.FindFocus() is not before)
        order.append(wx.Window.FindFocus())

    def name(win_):
        return win_.GetName() if win_ else None

    assert order[1] is w.txt_search, name(order[1])
    assert order[2] is w.list_messages, name(order[2])
    assert order[3] is w.txt_preview, name(order[3])
    # Shift+Tab goes back.
    w.txt_preview.Navigate(wx.NavigationKeyEvent.IsBackward)
    _settle(lambda: wx.Window.FindFocus() is not w.txt_preview)
    assert wx.Window.FindFocus() is w.list_messages
