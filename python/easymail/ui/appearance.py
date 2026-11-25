"""Vzhled a čitelnost: font size, bold text, colour schemes with high
contrast, large buttons and a highlighted focus, for users with low vision
(§2 accessibility, §27.4 Display).

The look is applied to every window when it is shown (an application-wide
event filter), so dialogs need no code of their own. "Jako v systému" leaves
all colours to Windows, including its own high-contrast themes, which native
controls follow by themselves.
"""

from typing import Any, Dict, Optional, Tuple

import wx

Colour = Tuple[int, int, int]

#: scheme → (name, text, background, focus background, focus text)
SCHEMES: Dict[str, Tuple[str, Colour, Colour, Colour, Colour]] = {
    "system": ("Jako v systému (i vysoký kontrast Windows)", (0, 0, 0), (255, 255, 255), (255, 255, 0), (0, 0, 0)),
    "yellow_on_black": ("Žlutá na černé", (255, 255, 0), (0, 0, 0), (0, 90, 255), (255, 255, 255)),
    "white_on_black": ("Bílá na černé", (255, 255, 255), (0, 0, 0), (255, 255, 0), (0, 0, 0)),
    "black_on_white": ("Černá na bílé", (0, 0, 0), (255, 255, 255), (255, 255, 0), (0, 0, 0)),
    "blue_on_cream": ("Tmavě modrá na světle žluté", (0, 0, 128), (255, 250, 205), (0, 0, 128), (255, 255, 255)),
}

LARGE_BUTTON_HEIGHT = 2.2  # times the font height


class Look:
    """The look from the settings (read once per apply)."""

    def __init__(self, settings: Any):
        get = (lambda k, d=None: settings.get(k)) if settings is not None else (lambda k, d=None: d)
        self.font_size = int(get("appearance.font_size", 0) or 0)
        self.bold = bool(get("appearance.bold_text", False))
        self.scheme = str(get("appearance.color_scheme", "system") or "system")
        if self.scheme not in SCHEMES:
            self.scheme = "system"
        self.large_buttons = bool(get("appearance.large_buttons", False))
        self.focus_highlight = bool(get("appearance.focus_highlight", False))

    @property
    def colours(self) -> Optional[Tuple[wx.Colour, wx.Colour]]:
        if self.scheme == "system":
            return None
        _n, fg, bg, _fb, _ft = SCHEMES[self.scheme]
        return wx.Colour(*fg), wx.Colour(*bg)

    @property
    def focus_colours(self) -> Tuple[wx.Colour, wx.Colour]:
        _n, _fg, _bg, fb, ft = SCHEMES[self.scheme]
        return wx.Colour(*fb), wx.Colour(*ft)

    def font_for(self, window: wx.Window) -> Optional[wx.Font]:
        if not self.font_size and not self.bold:
            return None
        base = wx.SystemSettings.GetFont(wx.SYS_DEFAULT_GUI_FONT)
        font = wx.Font(base)
        if self.font_size:
            font.SetPointSize(self.font_size)
        font.SetWeight(wx.FONTWEIGHT_BOLD if self.bold else wx.FONTWEIGHT_NORMAL)
        return font

    def css(self) -> str:
        """The same look for the HTML view (our own style, added to the page)."""
        rules = []
        if self.font_size:
            rules.append(f"font-size:{self.font_size}pt")
        if self.bold:
            rules.append("font-weight:bold")
        colours = self.colours
        if colours:
            fg, bg = colours
            rules.append(f"color:{fg.GetAsString(wx.C2S_HTML_SYNTAX)};background:{bg.GetAsString(wx.C2S_HTML_SYNTAX)}")
        css = f"body,p,td,th,li{{{';'.join(rules)}}}" if rules else ""
        if colours:
            css += f"a{{color:{colours[0].GetAsString(wx.C2S_HTML_SYNTAX)};}}"
        if self.focus_highlight:
            fb, ft = self.focus_colours
            css += (f"a:focus{{outline:4px solid {fb.GetAsString(wx.C2S_HTML_SYNTAX)};"
                    f"background:{fb.GetAsString(wx.C2S_HTML_SYNTAX)};color:{ft.GetAsString(wx.C2S_HTML_SYNTAX)};}}")
        return css


def apply_look(window: wx.Window, look: Look) -> None:
    """Fonts, colours and button sizes for a window and all its children."""
    font = look.font_for(window)
    colours = look.colours
    stack = [window]
    while stack:
        w = stack.pop()
        stack.extend(w.GetChildren())
        if getattr(w, "_easymail_keep_look", False):
            continue
        if font is not None:
            w.SetFont(font)
        elif getattr(w, "_easymail_font_set", False):
            w.SetFont(wx.SystemSettings.GetFont(wx.SYS_DEFAULT_GUI_FONT))
        w._easymail_font_set = font is not None
        if colours is not None:
            fg, bg = colours
            w.SetForegroundColour(fg)
            w.SetBackgroundColour(bg)
            if isinstance(w, (wx.ListCtrl, wx.TreeCtrl)):
                w.SetTextColour(fg)
            w._easymail_coloured = True
        elif getattr(w, "_easymail_coloured", False):
            w.SetForegroundColour(wx.NullColour)
            w.SetBackgroundColour(wx.NullColour)
            if isinstance(w, (wx.ListCtrl, wx.TreeCtrl)):
                w.SetTextColour(wx.SystemSettings.GetColour(wx.SYS_COLOUR_WINDOWTEXT))
            w._easymail_coloured = False
        if isinstance(w, wx.Button):
            if look.large_buttons:
                height = int(w.GetCharHeight() * LARGE_BUTTON_HEIGHT)
                w.SetMinSize((max(w.GetBestSize().width + 2 * w.GetCharWidth(), 120), height))
            else:
                w.SetMinSize(wx.DefaultSize)
        w.Refresh()
    if isinstance(window, wx.TopLevelWindow):
        window.Layout()
        # Larger text needs room: grow the window (never beyond the screen).
        best = window.GetBestSize()
        size = window.GetSize()
        display = wx.Display(max(wx.Display.GetFromWindow(window), 0)).GetClientArea()
        grown = (min(max(size.width, best.width), display.width), min(max(size.height, best.height), display.height))
        if grown != (size.width, size.height):
            window.SetSize(grown)


class FocusHighlighter:
    """Paint the control with the focus in the focus colours (and put its own
    colours back when the focus leaves)."""

    def __init__(self):
        self.look: Optional[Look] = None
        self.current: Optional[wx.Window] = None
        self.saved: Tuple[wx.Colour, wx.Colour] = (wx.NullColour, wx.NullColour)

    def moved_to(self, window: Optional[wx.Window]) -> None:
        if self.current is not None and self.current is not window:
            try:
                self.current.SetBackgroundColour(self.saved[0])
                self.current.SetForegroundColour(self.saved[1])
                self.current.Refresh()
            except RuntimeError:  # destroyed meanwhile
                pass
            self.current = None
        if window is None or self.look is None or not self.look.focus_highlight or window is self.current:
            return
        if getattr(window, "_easymail_keep_look", False):
            return
        self.saved = (window.GetBackgroundColour(), window.GetForegroundColour())
        fb, ft = self.look.focus_colours
        window.SetBackgroundColour(fb)
        window.SetForegroundColour(ft)
        window.Refresh()
        self.current = window


class AppearanceFilter(wx.EventFilter):
    """Applies the look to every top-level window when it is shown and keeps
    the focus highlight on the focused control."""

    def __init__(self, settings_source: Any):
        super().__init__()
        self.settings_source = settings_source  # callable returning the current Settings
        self.highlighter = FocusHighlighter()

    def look(self) -> Look:
        return Look(self.settings_source())

    def FilterEvent(self, event: wx.Event) -> int:
        kind = event.GetEventType()
        if kind == wx.wxEVT_SHOW and getattr(event, "IsShown", lambda: False)():
            w = event.GetEventObject()
            if isinstance(w, wx.TopLevelWindow):
                look = self.look()
                apply_look(w, look)
                self.highlighter.look = look
        elif kind == wx.wxEVT_SET_FOCUS:
            w = event.GetEventObject()
            if isinstance(w, wx.Window):
                self.highlighter.look = self.highlighter.look or self.look()
                self.highlighter.moved_to(w)
        return self.Event_Skip

    def apply_everywhere(self) -> None:
        """Settings changed: every open window follows at once."""
        look = self.look()
        self.highlighter.look = look
        self.highlighter.moved_to(None)
        for w in wx.GetTopLevelWindows():
            apply_look(w, look)
        focus = wx.Window.FindFocus()
        if focus is not None:
            self.highlighter.moved_to(focus)


_installed: Optional[AppearanceFilter] = None


def install(settings_source: Any) -> AppearanceFilter:
    global _installed
    if _installed is None:
        _installed = AppearanceFilter(settings_source)
        wx.EvtHandler.AddFilter(_installed)
    else:
        _installed.settings_source = settings_source
    return _installed


def uninstall() -> None:
    global _installed
    if _installed is not None:
        wx.EvtHandler.RemoveFilter(_installed)
        _installed = None


def current() -> Optional[AppearanceFilter]:
    return _installed
