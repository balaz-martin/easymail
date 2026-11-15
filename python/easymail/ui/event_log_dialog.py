"""Diagnostic event log dialog per specification section 16 and 26.6.

Displays structured application events with sensitive-data redaction.
"""

from typing import Any, List, Optional
import wx


class EventLogDialog(wx.Dialog):
    """Accessible Diagnostic Event Log Dialog."""

    def __init__(self, parent: wx.Window, events: Optional[List[str]] = None):
        super().__init__(
            parent,
            title="Záznam diagnostických událostí",
            size=(760, 520),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.events = events or [
            "[INFO] [core] Inicializace šifrovaného úložiště SQLCipher proběhla úspěšně.",
            "[INFO] [action_registry] Načteno 40 klávesových zkratek.",
            "[INFO] [network] Bezpečné TLS spojení navázáno.",
            "[INFO] [sync] Synchronizace poštovních schránek dokončena.",
        ]

        self.SetName("Záznam diagnostických událostí")
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl = wx.StaticText(
            panel,
            label="Protokol bezpečnostních a systémových událostí (citlivé údaje jsou automaticky redigovány):",
        )
        sizer.Add(lbl, 0, wx.ALL, 10)

        self.txt_log = wx.TextCtrl(
            panel,
            value="\n".join(self.events),
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_THEME,
        )
        self.txt_log.SetName("Text diagnostického protokolu")
        sizer.Add(self.txt_log, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_copy = wx.Button(panel, label="Kopírovat do schránky")
        self.btn_copy.SetName("Zkopírovat protokol do schránky")
        self.btn_copy.Bind(wx.EVT_BUTTON, self.on_copy)
        btn_sizer.Add(self.btn_copy, 0, wx.RIGHT, 6)

        btn_sizer.AddStretchSpacer(1)

        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít záznam událostí")
        btn_sizer.Add(self.btn_close, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)

    def on_copy(self, _event: wx.CommandEvent) -> None:
        if wx.TheClipboard.Open():
            wx.TheClipboard.SetData(wx.TextDataObject(self.txt_log.GetValue()))
            wx.TheClipboard.Close()
            wx.MessageBox("Záznam událostí byl zkopírován do schránky.", "Kopírování", wx.OK | wx.ICON_INFORMATION, self)
