"""Vzhled a čitelnost: font size, colours, large buttons, focus highlight."""

import pytest
import wx

from easymail.settings import Settings
from easymail.ui import appearance
from easymail.ui.appearance import Look, apply_look


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def window():
    frame = wx.Frame(None, size=(300, 200))
    panel = wx.Panel(frame)
    text = wx.TextCtrl(panel)
    lst = wx.ListCtrl(panel, style=wx.LC_REPORT)
    button = wx.Button(panel, label="OK")
    sizer = wx.BoxSizer(wx.VERTICAL)
    for w in (text, lst, button):
        sizer.Add(w, 0, wx.ALL, 4)
    panel.SetSizer(sizer)
    return frame, text, lst, button


def test_defaults_leave_the_system_look(wx_app):
    look = Look(Settings())
    assert look.colours is None and look.font_for(None) is None and look.css() == ""
    frame, text, _lst, button = window()
    try:
        size = text.GetFont().GetPointSize()
        apply_look(frame, look)
        assert text.GetFont().GetPointSize() == size
    finally:
        frame.Destroy()


def test_large_text_high_contrast_and_big_buttons_everywhere(wx_app):
    st = Settings({"appearance.font_size": 20, "appearance.bold_text": True,
                   "appearance.color_scheme": "yellow_on_black", "appearance.large_buttons": True})
    look = Look(st)
    frame, text, lst, button = window()
    try:
        small_button = button.GetBestSize().height
        apply_look(frame, look)
        assert text.GetFont().GetPointSize() == 20 and text.GetFont().GetWeight() == wx.FONTWEIGHT_BOLD
        assert lst.GetFont().GetPointSize() == 20
        assert text.GetForegroundColour() == wx.Colour(255, 255, 0)
        assert text.GetBackgroundColour() == wx.Colour(0, 0, 0)
        assert button.GetMinSize().height > small_button
        # Back to the system look: everything restored.
        apply_look(frame, Look(Settings()))
        assert text.GetFont().GetPointSize() != 20 and button.GetMinSize() == wx.DefaultSize
        assert text.GetBackgroundColour() != wx.Colour(0, 0, 0)
    finally:
        frame.Destroy()


def test_focus_highlight_marks_and_restores(wx_app):
    look = Look(Settings({"appearance.focus_highlight": True, "appearance.color_scheme": "white_on_black"}))
    frame, text, lst, _b = window()
    try:
        apply_look(frame, look)
        hl = appearance.FocusHighlighter()
        hl.look = look
        hl.moved_to(text)
        assert text.GetBackgroundColour() == wx.Colour(255, 255, 0)
        hl.moved_to(lst)
        assert text.GetBackgroundColour() == wx.Colour(0, 0, 0), "the scheme colour is back"
        assert lst.GetBackgroundColour() == wx.Colour(255, 255, 0)
    finally:
        frame.Destroy()


def test_html_view_gets_the_same_look():
    css = Look(Settings({"appearance.font_size": 24, "appearance.color_scheme": "black_on_white",
                         "appearance.focus_highlight": True})).css()
    assert "font-size:24pt" in css and "#000000" in css and "#ffffff" in css.lower() and "a:focus" in css
