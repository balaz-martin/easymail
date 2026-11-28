"""Tab reaches every pane of the main window, in reading order (§11).

Regression (Fedora 43, GTK): the panes sat directly in the frame, so Tab
moved only between native GTK widgets and skipped the folder tree and the
message list. They now sit on a root wx.Panel, which runs wx's keyboard
navigation on every platform.
"""

import os
import sys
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
def win(wx_app):
    core = MagicMock()
    core.list_accounts.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.query.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    w._trigger_background_list_messages = lambda force=False: None
    yield w
    w.Destroy()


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
    w.tree_folders.SetFocus()
    order = [w.tree_folders]
    for _ in range(3):
        wx.Window.FindFocus().Navigate(wx.NavigationKeyEvent.IsForward)
        order.append(wx.Window.FindFocus())

    def name(win_):
        return win_.GetName() if win_ else None

    assert order[1] is w.txt_search, name(order[1])
    assert order[2] is w.list_messages, name(order[2])
    assert order[3] is w.txt_preview, name(order[3])
    # Shift+Tab goes back.
    w.txt_preview.Navigate(wx.NavigationKeyEvent.IsBackward)
    assert wx.Window.FindFocus() is w.list_messages
