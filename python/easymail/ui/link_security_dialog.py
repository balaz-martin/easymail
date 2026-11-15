"""Suspicious link confirmation dialog per specification section 9.3 and 17.

Displays link text and destination, warns about text/destination mismatch,
IP destinations, lookalikes, Punycode and suspicious schemes before opening.
"""

from typing import List, Optional
import wx


class SuspiciousLinkDialog(wx.Dialog):
    """Accessible security confirmation dialog for opening links."""

    def __init__(
        self,
        parent: wx.Window,
        display_text: str,
        destination_url: str,
        warning_reasons: Optional[List[str]] = None,
    ):
        super().__init__(
            parent,
            title="Bezpečnostní varování — podezřelý odkaz",
            size=(560, 400),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.display_text = display_text
        self.destination_url = destination_url
        self.reasons = warning_reasons or ["Odkaz vykazuje známky podvržené nebo rizikové adresy."]

        self.SetName("Bezpečnostní varování pro otevření odkazu")
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        # Warning banner
        lbl_head = wx.StaticText(
            panel,
            label="Pozor: Kliknutím na tento odkaz můžete přejít na nebezpečnou nebo podvrženou stránku!",
        )
        lbl_head.SetName("Hlavní bezpečnostní varování")
        sizer.Add(lbl_head, 0, wx.ALL, 10)

        # Details table
        grid = wx.FlexGridSizer(rows=2, cols=2, vgap=6, hgap=8)
        grid.AddGrowableCol(1, 1)

        grid.Add(wx.StaticText(panel, label="Zobrazený text:"), 0, wx.ALIGN_CENTER_VERTICAL)
        txt_disp = wx.TextCtrl(panel, value=self.display_text, style=wx.TE_READONLY | wx.BORDER_NONE)
        txt_disp.SetName("Zobrazený text odkazu")
        grid.Add(txt_disp, 1, wx.EXPAND)

        grid.Add(wx.StaticText(panel, label="Skutečný cíl (URL):"), 0, wx.ALIGN_CENTER_VERTICAL)
        txt_dest = wx.TextCtrl(panel, value=self.destination_url, style=wx.TE_READONLY | wx.BORDER_NONE)
        txt_dest.SetName("Skutečná cílová adresa odkazu")
        grid.Add(txt_dest, 1, wx.EXPAND)

        sizer.Add(grid, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # Reasons list
        lbl_reasons = wx.StaticText(panel, label="Zjištěná bezpečnostní rizika:")
        sizer.Add(lbl_reasons, 0, wx.LEFT | wx.RIGHT, 10)

        reasons_text = "\n".join(f"• {r}" for r in self.reasons)
        self.txt_reasons = wx.TextCtrl(
            panel,
            value=reasons_text,
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_THEME,
        )
        self.txt_reasons.SetName("Seznam bezpečnostních rizik")
        sizer.Add(self.txt_reasons, 1, wx.EXPAND | wx.ALL, 10)

        # Buttons (Cancel is default to protect user)
        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_copy = wx.Button(panel, label="Kopírovat skutečný cíl")
        self.btn_copy.SetName("Zkopírovat cílovou adresu do schránky")
        self.btn_copy.Bind(wx.EVT_BUTTON, self.on_copy)
        btn_sizer.Add(self.btn_copy, 0, wx.RIGHT, 6)

        btn_sizer.AddStretchSpacer(1)

        self.btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zůstat v bezpečí (Neotvírat)")
        self.btn_cancel.SetName("Zrušit otevření odkazu")
        self.btn_cancel.SetDefault()
        btn_sizer.Add(self.btn_cancel, 0, wx.RIGHT, 6)

        self.btn_open = wx.Button(panel, wx.ID_OK, label="Přece jen otevřít v prohlížeči")
        self.btn_open.SetName("Potvrdit otevření podezřelého odkazu")
        btn_sizer.Add(self.btn_open, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)

        wx.CallAfter(self.btn_cancel.SetFocus)

    def on_copy(self, _event: wx.CommandEvent) -> None:
        if wx.TheClipboard.Open():
            wx.TheClipboard.SetData(wx.TextDataObject(self.destination_url))
            wx.TheClipboard.Close()
            wx.MessageBox(
                "Skutečná adresa cíle byla zkopírována do schránky.",
                "Zkopírováno",
                wx.OK | wx.ICON_INFORMATION,
                self,
            )
