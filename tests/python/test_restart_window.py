"""Main window: restart to apply a scheduled restore (§27.4 Úložiště)."""

import pytest
import wx

import easymail.ui.main_window as main_window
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


class Composer:
    def __init__(self, keeps_open):
        self.keeps_open = keeps_open

    def Close(self):
        return not self.keeps_open  # wx: False when the close was vetoed


class Window:
    def __init__(self, composers):
        self.open_composers = composers
        self.closed = False
        self.status = ""

    def SetStatusText(self, text, _field=0):
        self.status = text

    def Close(self):
        self.closed = True


def test_restart_closes_the_window_and_marks_the_app(wx_app, monkeypatch):
    app = wx.GetApp()
    app.restart_requested = False
    try:
        win = Window([Composer(keeps_open=False)])
        assert EasyMailMainWindow.restart_application(win)
        assert win.closed and app.restart_requested
    finally:
        app.restart_requested = False


def test_an_editor_kept_open_cancels_the_restart(wx_app, monkeypatch):
    app = wx.GetApp()
    app.restart_requested = False
    boxes = []
    monkeypatch.setattr(main_window.wx, "MessageBox", lambda *a, **k: boxes.append(a[0]))
    win = Window([Composer(keeps_open=True), Composer(keeps_open=False)])
    assert EasyMailMainWindow.restart_application(win) is False
    assert not win.closed and not app.restart_requested
    assert "Restart zrušen" in win.status and boxes
