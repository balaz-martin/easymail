"""Move/Copy message to folder dialog per specification sections 4.3, 13 and 26.4."""

from typing import Any, Dict, List, Optional
import wx


class MoveMessageDialog(wx.Dialog):
    """Accessible dialog to select destination folder for moving or copying a message."""

    def __init__(
        self,
        parent: wx.Window,
        is_copy: bool = False,
        available_folders: Optional[List[str]] = None,
    ):
        title = "Kopírovat do složky" if is_copy else "Přesunout do složky"
        super().__init__(
            parent,
            title=title,
            size=(420, 360),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.is_copy = is_copy
        self.folders = available_folders or [
            "Doručená pošta",
            "Archiv",
            "Práce",
            "Osobní",
            "Koš",
            "Nevyžádaná pošta (Spam)",
        ]
        self.selected_folder: Optional[str] = None

        self.SetName(title)
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        prompt_label = (
            "Vyberte cílovou složku pro zkopírování zprávy:"
            if self.is_copy
            else "Vyberte cílovou složku pro přesun zprávy:"
        )
        lbl_info = wx.StaticText(panel, label=prompt_label)
        sizer.Add(lbl_info, 0, wx.ALL, 10)

        self.list_folders = wx.ListBox(panel, choices=self.folders, style=wx.LB_SINGLE)
        self.list_folders.SetName("Seznam cílových složek")
        self.list_folders.SetSelection(0)
        self.list_folders.Bind(wx.EVT_LISTBOX_DCLICK, lambda _: self.on_ok(None))
        sizer.Add(self.list_folders, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_ok = wx.Button(panel, wx.ID_OK, label="Potvrdit")
        self.btn_ok.SetName("Potvrdit výběr složky")
        self.btn_ok.SetDefault()
        self.btn_ok.Bind(wx.EVT_BUTTON, self.on_ok)
        btn_sizer.Add(self.btn_ok, 0, wx.RIGHT, 6)

        self.btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit přesun")
        btn_sizer.Add(self.btn_cancel, 0)

        sizer.Add(btn_sizer, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        panel.SetSizer(sizer)

    def on_ok(self, _event: Optional[wx.CommandEvent]) -> None:
        sel = self.list_folders.GetSelection()
        if sel != wx.NOT_FOUND:
            self.selected_folder = self.folders[sel]
            self.EndModal(wx.ID_OK)
        else:
            wx.Bell()
