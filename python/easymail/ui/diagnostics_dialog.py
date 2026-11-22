"""Diagnostic information export (specification §2.2 item 13, §16, §26.6).

The report is put together by the core and contains no passwords, tokens,
message subjects or bodies, and no e-mail addresses. The dialog shows the whole
report before anything leaves the application; saving writes exactly the text
that is shown, and nothing is ever sent anywhere automatically.
"""

import datetime
from typing import Callable, Optional

import wx

INTRO = (
    "Toto je úplný obsah diagnostických informací. Neobsahuje hesla, tokeny, předměty ani texty zpráv; "
    "e-mailové adresy jsou zkrácené. Uloží se přesně zobrazený text a nic se nikam neodesílá automaticky."
)


class DiagnosticsDialog(wx.Dialog):
    """Preview of the diagnostic report with save and copy."""

    def __init__(self, parent: Optional[wx.Window], report: str, save: Callable[[str, str], None]):
        super().__init__(parent, title="Diagnostické informace", size=(800, 560),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName("Diagnostické informace")
        self.report = report
        self._save = save
        self.saved_path: Optional[str] = None
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        lbl = wx.StaticText(panel, label=INTRO)
        lbl.Wrap(760)
        sizer.Add(lbl, 0, wx.ALL, 10)
        self.txt_report = wx.TextCtrl(panel, value=self.report,
                                      style=wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_DONTWRAP | wx.BORDER_THEME)
        self.txt_report.SetName("Obsah diagnostických informací")
        sizer.Add(self.txt_report, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        row = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_save = wx.Button(panel, label="&Uložit do souboru...")
        self.btn_save.SetName("Uložit zobrazené diagnostické informace do textového souboru")
        self.btn_save.Bind(wx.EVT_BUTTON, self.on_save)
        row.Add(self.btn_save, 0, wx.RIGHT, 6)
        self.btn_copy = wx.Button(panel, label="&Kopírovat")
        self.btn_copy.SetName("Zkopírovat zobrazené diagnostické informace do schránky")
        self.btn_copy.Bind(wx.EVT_BUTTON, self.on_copy)
        row.Add(self.btn_copy, 0, wx.RIGHT, 6)
        row.AddStretchSpacer(1)
        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít diagnostické informace")
        row.Add(self.btn_close, 0)
        sizer.Add(row, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        self.txt_report.SetFocus()

    @staticmethod
    def default_file_name() -> str:
        return f"easymail-diagnostika-{datetime.date.today():%Y%m%d}.txt"

    def choose_path(self) -> Optional[str]:
        dlg = wx.FileDialog(self, "Uložit diagnostické informace", defaultFile=self.default_file_name(),
                            wildcard="Textový soubor (*.txt)|*.txt", style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT)
        try:
            return dlg.GetPath() if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def on_save(self, _event: Optional[wx.CommandEvent]) -> None:
        path = self.choose_path()
        if not path:
            return
        try:
            self._save(path, self.txt_report.GetValue())
        except RuntimeError:
            wx.MessageBox("Diagnostické informace se nepodařilo uložit. Zkontrolujte, zda je složka dostupná "
                          "a máte do ní právo zápisu.", "Uložení se nezdařilo", wx.OK | wx.ICON_ERROR, self)
            return
        self.saved_path = path
        wx.MessageBox(f"Diagnostické informace byly uloženy do souboru:\n{path}", "Uloženo",
                      wx.OK | wx.ICON_INFORMATION, self)

    def on_copy(self, _event: Optional[wx.CommandEvent]) -> None:
        if wx.TheClipboard.Open():
            try:
                wx.TheClipboard.SetData(wx.TextDataObject(self.txt_report.GetValue()))
            finally:
                wx.TheClipboard.Close()
            wx.MessageBox("Diagnostické informace byly zkopírovány do schránky.", "Kopírování",
                          wx.OK | wx.ICON_INFORMATION, self)
