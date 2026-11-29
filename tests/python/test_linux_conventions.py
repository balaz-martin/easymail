"""Linux desktop conventions (ADR 0015): Ctrl+Q quits, Settings in the Edit
menu, the left Alt key alone opens the menu bar. Windows keeps the
specification's defaults (§25, §26)."""

from unittest.mock import MagicMock

import pytest
import wx

from easymail.actions.registry import ActionRegistry
from easymail.help_text import chapters
from easymail.ui.alt_menu import ALT_L, AltTap
from easymail.ui.menu import menu_layout, settings_menu_name
from easymail.ui.shortcuts import shortcut_conflicts


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


# --- shortcuts -------------------------------------------------------------------------

def test_ctrl_q_quits_on_linux_and_marks_read_on_windows():
    linux = ActionRegistry(platform="linux")
    assert linux.get("app.exit").default_shortcut == "Ctrl+Q"
    assert linux.get("app.exit").current_shortcut == "Ctrl+Q"
    assert linux.get("msg.mark_read").default_shortcut == "Ctrl+Shift+M"
    windows = ActionRegistry(platform="win32")
    assert windows.get("app.exit").default_shortcut == "Alt+F4"
    assert windows.get("msg.mark_read").default_shortcut == "Ctrl+Q"


@pytest.mark.parametrize("platform", ["linux", "win32"])
def test_platform_shortcuts_do_not_collide(platform):
    # ActionRegistry.validate raises on a collision in overlapping scopes.
    registry = ActionRegistry(platform=platform)
    assert shortcut_conflicts(registry) == {}


# --- menu layout -----------------------------------------------------------------------

def _menu(layout, title):
    return next(entries for t, entries in layout if t == title)


def test_settings_in_edit_menu_on_linux_and_in_tools_on_windows():
    linux = menu_layout("linux")
    assert _menu(linux, "Ú&pravy")[-2:] == [None, "tools.settings"]
    assert "tools.settings" not in _menu(linux, "&Nástroje")
    assert _menu(linux, "&Nástroje")[-1] is not None, "no separator left at the end of Tools"
    windows = menu_layout("win32")
    assert _menu(windows, "&Nástroje")[-1] == "tools.settings"
    assert "tools.settings" not in _menu(windows, "Ú&pravy")
    # Everything else is the same and Settings is in the menu exactly once.
    for layout in (linux, windows):
        flat = [e for _t, entries in layout for e in entries]
        assert flat.count("tools.settings") == 1


def test_manual_names_the_menu_with_settings():
    linux = "\n".join(text for _title, text in chapters(ActionRegistry(platform="linux"), "linux"))
    windows = "\n".join(text for _title, text in chapters(ActionRegistry(platform="win32"), "win32"))
    assert "Nastavení otevřete v nabídce Úpravy, Nastavení (Ctrl+,)" in linux
    assert "Nastavení otevřete v nabídce Nástroje, Nastavení (Ctrl+,)" in windows
    assert "{settings_menu}" not in linux + windows
    assert settings_menu_name("linux") == "Úpravy" and settings_menu_name("win32") == "Nástroje"


# --- left Alt opens the menu bar -------------------------------------------------------

def _key(kind, code, raw, window, ctrl=False, shift=False):
    event = wx.KeyEvent(kind)
    event.SetKeyCode(code)
    event.SetRawKeyCode(raw)
    event.SetControlDown(ctrl)
    event.SetShiftDown(shift)
    event.SetEventObject(window)
    return event


@pytest.fixture
def tap(wx_app):
    frame = wx.Frame(None)
    text = wx.TextCtrl(frame)
    opened = []
    detector = AltTap(lambda top: opened.append(top) or True)
    yield detector, text, frame, opened
    frame.Destroy()


ALT_R_ALTGR = 0xFE03  # ISO_Level3_Shift: the right Alt (AltGr) on the Czech keyboard


def press(detector, window, code, raw, **mods):
    detector.filter(_key(wx.wxEVT_KEY_DOWN, code, raw, window, **mods))


def release(detector, window, code, raw, **mods):
    detector.filter(_key(wx.wxEVT_KEY_UP, code, raw, window, **mods))


def test_left_alt_tap_opens_the_menu_of_its_window(tap):
    detector, text, frame, opened = tap
    press(detector, text, wx.WXK_ALT, ALT_L)
    press(detector, text, wx.WXK_ALT, ALT_L)  # auto-repeat while held: still a tap
    release(detector, text, wx.WXK_ALT, ALT_L)
    assert opened == [frame]


def test_right_alt_altgr_never_opens_the_menu(tap):
    detector, text, _frame, opened = tap
    press(detector, text, wx.WXK_ALT, ALT_R_ALTGR)
    release(detector, text, wx.WXK_ALT, ALT_R_ALTGR)
    press(detector, text, 0, ALT_R_ALTGR)  # wxGTK: AltGr has no wx key code
    release(detector, text, 0, ALT_R_ALTGR)
    assert opened == []


def test_alt_in_a_combination_never_opens_the_menu(tap):
    detector, text, _frame, opened = tap
    # Alt+S (a menu mnemonic), Alt+Tab, Alt+Shift (keyboard layout switch).
    for code, raw in ((ord("S"), 0x73), (wx.WXK_TAB, 0xFF09), (wx.WXK_SHIFT, 0xFFE1)):
        press(detector, text, wx.WXK_ALT, ALT_L)
        press(detector, text, code, raw)
        release(detector, text, code, raw)
        release(detector, text, wx.WXK_ALT, ALT_L)
    # Ctrl+Alt (Ctrl held first), Alt with a mouse click, Alt and the window loses focus.
    press(detector, text, wx.WXK_ALT, ALT_L, ctrl=True)
    release(detector, text, wx.WXK_ALT, ALT_L)
    press(detector, text, wx.WXK_ALT, ALT_L)
    detector.filter(wx.MouseEvent(wx.wxEVT_LEFT_DOWN))
    release(detector, text, wx.WXK_ALT, ALT_L)
    press(detector, text, wx.WXK_ALT, ALT_L)
    detector.filter(wx.FocusEvent(wx.wxEVT_KILL_FOCUS))
    release(detector, text, wx.WXK_ALT, ALT_L)
    # An Alt release whose press went to another window (Alt+Tab back to EasyMail).
    release(detector, text, wx.WXK_ALT, ALT_L)
    assert opened == []


# --- Ctrl+Q with an unsaved draft ------------------------------------------------------

class Composer:
    def __init__(self, keeps_open):
        self.keeps_open = keeps_open
        self.raised = False

    def Close(self):
        return not self.keeps_open

    def Raise(self):
        self.raised = True


def test_quit_is_cancelled_while_a_composer_keeps_its_draft(wx_app):
    from easymail.ui.main_window import EasyMailMainWindow

    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    try:
        composer = Composer(keeps_open=True)  # "Pokračovat v úpravách"
        w.open_composers.append(composer)
        assert w.Close() is False, "EasyMail keeps running"
        assert composer.raised, "the composer with the draft comes to the front"
        assert w.event_timer.IsRunning(), "nothing was shut down"
        core.stop_idle.assert_not_called()
    finally:
        w.open_composers.clear()
        w.Destroy()
