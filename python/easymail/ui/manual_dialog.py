"""Nápověda, Uživatelská příručka: chapters on the left, the chapter's text
on the right (read-only, so a screen reader reads it line by line and the
cursor keys work as in any text). Enter in the chapter list moves to the text;
Escape closes."""

from typing import Any, Optional

import wx

from easymail.help_text import chapters


class ManualDialog(wx.Dialog):
    def __init__(self, parent: Optional[wx.Window], registry: Optional[Any] = None):
        super().__init__(parent, title="Uživatelská příručka EasyMail", size=(860, 600),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName("Uživatelská příručka EasyMail")
        self.chapters = chapters(registry)

        sizer = wx.BoxSizer(wx.VERTICAL)
        body = wx.BoxSizer(wx.HORIZONTAL)

        left = wx.BoxSizer(wx.VERTICAL)
        left.Add(wx.StaticText(self, label="&Kapitoly:"), 0, wx.BOTTOM, 4)
        self.list = wx.ListBox(self, choices=[title for title, _ in self.chapters], style=wx.LB_SINGLE)
        self.list.SetName("Kapitoly příručky")
        self.list.SetHelpText("Šipkami vyberte kapitolu, Enter přejde na její text.")
        left.Add(self.list, 1, wx.EXPAND)
        body.Add(left, 1, wx.EXPAND | wx.ALL, 10)

        right = wx.BoxSizer(wx.VERTICAL)
        right.Add(wx.StaticText(self, label="&Text kapitoly:"), 0, wx.BOTTOM, 4)
        self.text = wx.TextCtrl(self, style=wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_RICH2)
        self.text.SetName("Text kapitoly")
        right.Add(self.text, 1, wx.EXPAND)
        body.Add(right, 3, wx.EXPAND | wx.TOP | wx.RIGHT | wx.BOTTOM, 10)
        sizer.Add(body, 1, wx.EXPAND)

        close = wx.Button(self, wx.ID_CANCEL, "&Zavřít")
        sizer.Add(close, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        self.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)

        self.list.Bind(wx.EVT_LISTBOX, lambda _e: self.show(self.list.GetSelection()))
        self.list.Bind(wx.EVT_LISTBOX_DCLICK, lambda _e: self.text.SetFocus())
        self.list.Bind(wx.EVT_KEY_DOWN, self._on_list_key)
        self.list.SetSelection(0)
        self.show(0)
        self.list.SetFocus()

    def show(self, index: int) -> None:
        if 0 <= index < len(self.chapters):
            title, text = self.chapters[index]
            self.text.SetValue(f"{title}\n\n{text}")
            self.text.SetInsertionPoint(0)

    def _on_list_key(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() in (wx.WXK_RETURN, wx.WXK_NUMPAD_ENTER):
            self.text.SetFocus()
            return
        event.Skip()
