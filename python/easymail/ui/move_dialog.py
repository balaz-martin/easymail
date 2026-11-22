"""Move/Copy message to folder dialog per specification sections 4.3, 13 and 26.4.

The folders are the account's real server folders (from the last sync), never
a fixed list: a move can only target a folder that exists on the server.
"""

from typing import Any, Dict, List, Optional
import wx

# Czech presentation labels for special-use roles (§10.2); identity stays the remote name.
SPECIAL_USE_LABELS = {
    "\\Inbox": "Doručená pošta",
    "\\Sent": "Odeslaná pošta",
    "\\Drafts": "Koncepty",
    "\\Trash": "Koš",
    "\\Junk": "Nevyžádaná pošta",
    "\\Archive": "Archiv",
}


def folder_label(folder: Dict[str, Any]) -> str:
    """Readable folder name; special folders also show the server name."""
    name = str(folder.get("display_name") or folder.get("remote_name") or "")
    role = SPECIAL_USE_LABELS.get(str(folder.get("special_use") or ""))
    if role and role.lower() != name.lower():
        return f"{role} ({name})"
    return name


class MoveMessageDialog(wx.Dialog):
    """Accessible dialog to select destination folder for moving or copying a message."""

    def __init__(
        self,
        parent: Optional[wx.Window],
        is_copy: bool = False,
        folders: Optional[List[Dict[str, Any]]] = None,
        source_remote_name: Optional[str] = None,
    ):
        title = "Kopírovat do složky" if is_copy else "Přesunout do složky"
        super().__init__(
            parent,
            title=title,
            size=(420, 360),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.is_copy = is_copy
        self.folders = sorted(
            (f for f in (folders or []) if f.get("remote_name") and f.get("remote_name") != source_remote_name),
            key=lambda f: (f.get("special_use") is None, folder_label(f).lower()),
        )
        # Remote (encoded) name of the chosen folder.
        self.selected_folder: Optional[str] = None
        self.selected_label: Optional[str] = None

        self.SetName(title)
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        if self.folders:
            prompt = (
                "Vyberte cílovou složku pro zkopírování zprávy:"
                if self.is_copy
                else "Vyberte cílovou složku pro přesun zprávy:"
            )
        else:
            prompt = (
                "Nejsou známé žádné jiné složky na serveru. Spusťte synchronizaci (F5) "
                "nebo vytvořte složku (Ctrl+Shift+N)."
            )
        lbl_info = wx.StaticText(panel, label=prompt)
        sizer.Add(lbl_info, 0, wx.ALL, 10)

        self.list_folders = wx.ListBox(panel, choices=[folder_label(f) for f in self.folders], style=wx.LB_SINGLE)
        self.list_folders.SetName("Seznam cílových složek")
        if self.folders:
            self.list_folders.SetSelection(0)
        self.list_folders.Bind(wx.EVT_LISTBOX_DCLICK, lambda _: self.on_ok(None))
        sizer.Add(self.list_folders, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_ok = wx.Button(panel, wx.ID_OK, label="Kopírovat" if self.is_copy else "Přesunout")
        self.btn_ok.SetName("Potvrdit výběr složky")
        self.btn_ok.SetDefault()
        self.btn_ok.Enable(bool(self.folders))
        self.btn_ok.Bind(wx.EVT_BUTTON, self.on_ok)
        btn_sizer.Add(self.btn_ok, 0, wx.RIGHT, 6)

        self.btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit přesun")
        btn_sizer.Add(self.btn_cancel, 0)

        sizer.Add(btn_sizer, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        panel.SetSizer(sizer)
        (self.list_folders if self.folders else self.btn_cancel).SetFocus()

    def on_ok(self, _event: Optional[wx.CommandEvent]) -> None:
        sel = self.list_folders.GetSelection()
        if sel != wx.NOT_FOUND and 0 <= sel < len(self.folders):
            self.selected_folder = str(self.folders[sel]["remote_name"])
            self.selected_label = folder_label(self.folders[sel])
            self.EndModal(wx.ID_OK)
        else:
            wx.Bell()
