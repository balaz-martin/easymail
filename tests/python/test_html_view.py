"""Experimental HTML view (ADR 0010): navigation policy, reader integration,
opt-in confirmation and the shared link check."""

import json
from unittest.mock import MagicMock

import pytest
import wx

from easymail.settings import Settings
from easymail.ui import html_view, message_tools, reader_window, settings_dialog
from easymail.ui.html_view import SafeHtmlView
from easymail.ui.reader_window import MessageReaderWindow


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


class Nav:
    def __init__(self, url):
        self.url, self.vetoed = url, False

    def GetURL(self):
        return self.url

    def Veto(self):
        self.vetoed = True


def bare_view(opened):
    view = SafeHtmlView.__new__(SafeHtmlView)  # the policy only, no browser control
    view.open_link = opened.append
    view._loading_own_page = False
    return view


def test_the_view_never_leaves_its_page(monkeypatch):
    monkeypatch.setattr(html_view.wx, "CallAfter", lambda fn, *a: fn(*a))
    opened = []
    view = bare_view(opened)
    view._loading_own_page = True
    own = Nav("about:blank")
    view.on_navigating(own)
    assert not own.vetoed, "our own sanitized page loads"
    view.on_loaded(None)
    for url in ("https://firma.cz/faktura", "javascript:alert(1)", "file:///C:/Windows/win.ini", "about:blank"):
        ev = Nav(url)
        view.on_navigating(ev)
        assert ev.vetoed, url
    assert opened == ["https://firma.cz/faktura", "javascript:alert(1)", "file:///C:/Windows/win.ini"], \
        "links go to the shared check (which refuses unsafe schemes); a reload of the page is just stopped"
    popup = Nav("https://evil.example")
    view.on_new_window(popup)
    assert popup.vetoed and opened[-1] == "https://evil.example"


def test_shared_link_check_refuses_unsafe_schemes_and_warns(wx_app, monkeypatch):
    boxes, browsed = [], []
    monkeypatch.setattr(message_tools.wx, "MessageBox", lambda *a, **k: boxes.append(a[0]))
    monkeypatch.setattr(message_tools.webbrowser, "open", browsed.append)
    assert not message_tools.open_link_safely(None, "javascript:alert(1)", {"is_suspicious": True})
    assert not message_tools.open_link_safely(None, "file:///C:/x", {})
    assert browsed == [] and len(boxes) == 2
    assert message_tools.open_link_safely(None, "https://firma.cz", {"is_suspicious": False})
    assert browsed == ["https://firma.cz"]


class FakeView:
    def __init__(self, parent, open_link):
        self.ctrl = wx.Panel(parent)
        self.open_link = open_link
        self.shown = None

    def show(self, document):
        self.shown = document

    def set_keys(self, keys, on_key):
        self.keys = (keys, on_key)


class Parent(wx.Frame):
    def __init__(self, html_on):
        super().__init__(None)
        self.settings = Settings({"security.html_view": html_on})


def reader(parent, core):
    return MessageReaderWindow(parent, {"id": "acc:INBOX:5", "subject": "S", "sender": "Eva", "body": "Text"},
                               core=core)


def test_reader_shows_html_and_switches_back(wx_app, monkeypatch):
    monkeypatch.setattr(html_view, "create_html_view", lambda parent, open_link: FakeView(parent, open_link))
    monkeypatch.setattr(reader_window.threading, "Thread",
                        lambda target, daemon=None: type("T", (), {"start": lambda self: target()})())
    monkeypatch.setattr(reader_window.wx, "CallAfter", lambda fn, *a: fn(*a))
    core = MagicMock()
    core.get_message_html.return_value = "<!doctype html><p>Ahoj <a href='https://firma.cz'>odkaz</a></p>"
    parent = Parent(True)
    r = reader(parent, core)
    try:
        assert r.showing_html and "odkaz" in r.html_view.shown
        assert r.html_view.ctrl.IsShown() and not r.txt_body.IsShown()
        assert "Ctrl+Shift+H" in r.lbl_status.GetLabel()
        r.toggle_html()
        assert not r.showing_html and r.txt_body.IsShown()
        r.toggle_html()
        assert r.showing_html
    finally:
        r.Destroy()
        parent.Destroy()


def test_reader_without_html_part_or_switched_off(wx_app, monkeypatch):
    monkeypatch.setattr(html_view, "create_html_view", lambda parent, open_link: FakeView(parent, open_link))
    monkeypatch.setattr(reader_window.threading, "Thread",
                        lambda target, daemon=None: type("T", (), {"start": lambda self: target()})())
    monkeypatch.setattr(reader_window.wx, "CallAfter", lambda fn, *a: fn(*a))
    core = MagicMock()
    core.get_message_html.return_value = None
    parent = Parent(True)
    r = reader(parent, core)
    try:
        assert not r.showing_html and "nemá HTML" in r.lbl_status.GetLabel()
    finally:
        r.Destroy()
        parent.Destroy()
    core.get_message_html.reset_mock()
    parent = Parent(False)
    r = reader(parent, core)
    try:
        assert r.html_view is None and not core.get_message_html.called, "off by default: nothing is asked for"
        r.toggle_html()
        assert "vypnuté" in r.lbl_status.GetLabel()
    finally:
        r.Destroy()
        parent.Destroy()


def test_switching_html_on_needs_a_yes(wx_app, monkeypatch):
    asked = []
    monkeypatch.setattr(settings_dialog.wx, "MessageBox", lambda text, *a, **k: asked.append(text) or wx.NO)
    dlg = settings_dialog.SettingsDialog(None, settings=Settings(), accounts=[])
    try:
        dlg.controls["security.html_view"].SetValue(True)
        assert not dlg.confirm_sensitive(dlg.collect())
        assert "neprošla nezávislým bezpečnostním auditem" in asked[-1]
        assert Settings().get("security.html_view") is False, "off by default"
    finally:
        dlg.Destroy()
    assert json.loads(Settings({"security.html_view": True}).to_json())["security.html_view"] is True


def test_html_mode_in_the_view_menu_asks_and_is_remembered(wx_app, monkeypatch):
    from easymail.ui import main_actions
    from easymail.ui.main_window import EasyMailMainWindow

    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    try:
        item = w.GetMenuBar().items_by_action["view.html_mode"][0]
        assert item.IsCheckable() and not item.IsChecked(), "off by default"
        monkeypatch.setattr(main_actions.wx, "MessageBox", lambda *a, **k: wx.NO)
        w.on_action("view.html_mode")
        assert not w.settings.get("security.html_view") and not item.IsChecked(), "a 'no' keeps it off"
        monkeypatch.setattr(main_actions.wx, "MessageBox", lambda *a, **k: wx.YES)
        w.on_action("view.html_mode")
        assert w.settings.get("security.html_view") and item.IsChecked()
        assert json.loads(core.save_settings.call_args[0][0])["security.html_view"] is True
        w.on_action("view.html_mode")  # off again: no question needed
        assert not w.settings.get("security.html_view")
    finally:
        w.Destroy()


def test_window_shortcuts_reach_the_window_from_inside_the_page(wx_app, monkeypatch):
    from easymail.ui.html_view import key_script, normalize_shortcut

    assert normalize_shortcut("shift+ctrl+h") == "CTRL+SHIFT+H" and normalize_shortcut("Alt+2") == "ALT+2"
    script = key_script(["Ctrl+Shift+H", "Alt+2"])
    assert '"ALT+2"' in script and '"CTRL+SHIFT+H"' in script and '"ESCAPE"' in script
    assert "CTRL+C" not in script, "copying stays with the page"

    monkeypatch.setattr(html_view, "create_html_view", lambda parent, open_link: FakeView(parent, open_link))
    monkeypatch.setattr(reader_window.threading, "Thread",
                        lambda target, daemon=None: type("T", (), {"start": lambda self: target()})())
    monkeypatch.setattr(reader_window.wx, "CallAfter", lambda fn, *a: fn(*a))
    core = MagicMock()
    core.get_message_html.return_value = "<p>x</p>"
    parent = Parent(True)
    r = reader(parent, core)
    try:
        keys, on_key = r.html_view.keys
        assert "ESCAPE" in keys and "CTRL+SHIFT+H" in keys and "ALT+2" in keys
        on_key("CTRL+SHIFT+H")
        assert not r.showing_html, "the shortcut acted on the window"
        closed = []
        r._page_keys["ESCAPE"] = lambda: closed.append(True)
        on_key("ESCAPE")
        assert closed == [True]
        on_key("CTRL+C")  # not a window key: nothing happens
    finally:
        r.Destroy()
        parent.Destroy()
