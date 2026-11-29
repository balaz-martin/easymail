"""Left Alt alone opens the menu bar on Linux, as on Windows (ADR 0015).

On Windows pressing and releasing Alt focuses the menu bar natively. GTK has
no such behaviour (it uses F10; Alt only together with an underlined letter),
so a tap of the left Alt key, with no other key or mouse button in between,
opens the first menu (Soubor) of the active window's menu bar, as Alt+S does.

Only the *left* Alt (keysym Alt_L): the right Alt is AltGr on the Czech
keyboard and writes characters (@, {, [, ...). Alt held for a combination
(Alt+Tab, Alt+F4, Alt+Shift layout switch, Alt+letter mnemonics) never opens
anything: any other key or a mouse button cancels the tap.
"""

import ctypes
from typing import Any, Callable, Optional

import wx

ALT_L = 0xFFE9  # X keysym of the left Alt key (wxGTK: wx.KeyEvent.GetRawKeyCode)

_MOUSE_DOWN = {
    wx.wxEVT_LEFT_DOWN, wx.wxEVT_RIGHT_DOWN, wx.wxEVT_MIDDLE_DOWN,
    wx.wxEVT_AUX1_DOWN, wx.wxEVT_AUX2_DOWN, wx.wxEVT_MOUSEWHEEL,
}


class AltTap:
    """Recognises a tap of the left Alt key in the stream of wx events."""

    def __init__(self, open_menu: Callable[[wx.Window], bool]):
        self._open_menu = open_menu
        self._armed = False

    def filter(self, event: wx.Event) -> None:
        kind = event.GetEventType()
        if kind == wx.wxEVT_KEY_DOWN:
            if self._is_left_alt(event):
                # Auto-repeat while held sends more KEY_DOWNs: still a tap.
                if not self._armed and not (event.ControlDown() or event.ShiftDown() or event.MetaDown()):
                    self._armed = True
            else:
                self._armed = False
        elif kind == wx.wxEVT_KEY_UP:
            if self._armed and self._is_left_alt(event):
                self._armed = False
                window = event.GetEventObject()
                if isinstance(window, wx.Window):
                    top = wx.GetTopLevelParent(window)
                    if top is not None:
                        # Now, while GTK handles the Alt release: GTK 3 pops a
                        # menu up (with its keyboard grab) only during an
                        # event ("no trigger event for menu popup" otherwise).
                        self._open_menu(top)
            else:
                self._armed = False
        elif kind in _MOUSE_DOWN or kind == wx.wxEVT_KILL_FOCUS:
            self._armed = False

    @staticmethod
    def _is_left_alt(event: wx.Event) -> bool:
        return (
            isinstance(event, wx.KeyEvent)
            and event.GetKeyCode() == wx.WXK_ALT
            and event.GetRawKeyCode() == ALT_L
        )


class _Gtk:
    def __init__(self) -> None:
        self.ok = False
        try:
            self.gtk = ctypes.CDLL("libgtk-3.so.0")
        except OSError:
            return
        p = ctypes.c_void_p
        self.gtk.gtk_container_get_children.restype = p
        self.gtk.gtk_container_get_children.argtypes = [p]
        self.gtk.gtk_widget_mnemonic_activate.restype = ctypes.c_int
        self.gtk.gtk_widget_mnemonic_activate.argtypes = [p, ctypes.c_int]
        self.gtk.gtk_widget_get_visible.argtypes = [p]
        self.gtk.gtk_widget_get_sensitive.argtypes = [p]
        self.glib = ctypes.CDLL("libglib-2.0.so.0")
        self.glib.g_list_free.argtypes = [p]
        self.ok = True

    def first_item(self, menubar_widget: int) -> int:
        """The first visible, sensitive GtkMenuItem of a GtkMenuBar, else 0."""
        head = self.gtk.gtk_container_get_children(menubar_widget)
        node = ctypes.cast(head, ctypes.POINTER(_GList))
        found = 0
        while node:
            item = node.contents.data
            if item and self.gtk.gtk_widget_get_visible(item) and self.gtk.gtk_widget_get_sensitive(item):
                found = item
                break
            node = node.contents.next
        if head:
            self.glib.g_list_free(head)
        return found


class _GList(ctypes.Structure):
    pass


_GList._fields_ = [("data", ctypes.c_void_p), ("next", ctypes.POINTER(_GList)), ("prev", ctypes.POINTER(_GList))]

_GTK: Optional[_Gtk] = None


def open_menu_bar(top: Any) -> bool:
    """Open the first menu of the window's menu bar (GTK), as Alt+S does:
    the menu opens and screen readers read it with its first item."""
    global _GTK
    if wx.Platform != "__WXGTK__" or not top or not isinstance(top, wx.Frame):
        return False
    if not top.IsActive() or top.IsIconized():
        return False
    menubar = top.GetMenuBar()
    if menubar is None or not menubar.IsShown():
        return False
    if _GTK is None:
        _GTK = _Gtk()
    if not _GTK.ok:
        return False
    try:
        widget = int(menubar.GetGtkWidget() or 0)
    except Exception:
        return False
    item = _GTK.first_item(widget) if widget else 0
    if not item:
        return False
    _GTK.gtk.gtk_widget_mnemonic_activate(item, 0)
    return True


ALT_TAP = AltTap(open_menu_bar)
