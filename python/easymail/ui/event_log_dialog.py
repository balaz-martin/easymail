"""Diagnostic event log per specification sections 16 and 26.6.

Shows the backend events of this session: time, event type, state and error
code. Message subjects, bodies, addresses and server texts are never recorded
(§3.4, §16); what is copied is exactly what is shown, so the user sees what
leaves the application.
"""

import collections
import datetime
import re
from typing import Any, Deque, Dict, List, Optional
import wx

# Payload fields that are safe to record: identifiers of state, never content.
SAFE_FIELDS = ("status", "code", "message_key", "count", "attempt_count", "has_more", "imported_count")
_EMAIL = re.compile(r"([A-Za-z0-9._%+-])[A-Za-z0-9._%+-]*@([A-Za-z0-9.-]+)")


def redact(text: str) -> str:
    """Mask e-mail addresses (j…@firma.cz) in a log line."""
    return _EMAIL.sub(lambda m: f"{m.group(1)}…@{m.group(2)}", text)


class EventLog:
    """Bounded in-memory log of backend events."""

    def __init__(self, limit: int = 500):
        self.lines: Deque[str] = collections.deque(maxlen=limit)

    def record(self, event_type: str, payload: Dict[str, Any], account_id: Optional[str] = None) -> None:
        if not event_type:
            return
        stamp = datetime.datetime.now().strftime("%H:%M:%S")
        level = "CHYBA" if ("failed" in event_type or "error" in event_type or payload.get("code")) else "INFO"
        parts = [f"{k}={payload[k]}" for k in SAFE_FIELDS if k in payload and payload[k] not in (None, "")]
        if account_id:
            parts.append(f"účet={account_id}")
        self.lines.append(redact(f"{stamp} [{level}] {event_type}" + (f" ({', '.join(parts)})" if parts else "")))


class EventLogDialog(wx.Dialog):
    """Accessible diagnostic event log dialog."""

    def __init__(self, parent: Optional[wx.Window], events: Optional[List[str]] = None):
        super().__init__(parent, title="Záznam diagnostických událostí", size=(760, 520),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.events = list(events or [])
        self.SetName("Záznam diagnostických událostí")
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        lbl = wx.StaticText(panel, label="Události od spuštění aplikace. Neobsahují předměty, texty zpráv ani hesla; "
                                         "e-mailové adresy jsou zkrácené:")
        lbl.Wrap(720)
        sizer.Add(lbl, 0, wx.ALL, 10)
        text = "\n".join(self.events) if self.events else "Zatím nebyly zaznamenány žádné události."
        self.txt_log = wx.TextCtrl(panel, value=text, style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_THEME)
        self.txt_log.SetName("Text diagnostického protokolu")
        sizer.Add(self.txt_log, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        row = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_copy = wx.Button(panel, label="&Kopírovat zobrazený text")
        self.btn_copy.SetName("Zkopírovat zobrazený protokol do schránky")
        self.btn_copy.Enable(bool(self.events))
        self.btn_copy.Bind(wx.EVT_BUTTON, self.on_copy)
        row.Add(self.btn_copy, 0, wx.RIGHT, 6)
        row.AddStretchSpacer(1)
        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít záznam událostí")
        row.Add(self.btn_close, 0)
        sizer.Add(row, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        self.txt_log.SetFocus()

    def on_copy(self, _event: Optional[wx.CommandEvent]) -> None:
        if wx.TheClipboard.Open():
            try:
                wx.TheClipboard.SetData(wx.TextDataObject(self.txt_log.GetValue()))
            finally:
                wx.TheClipboard.Close()
            wx.MessageBox("Zobrazený záznam událostí byl zkopírován do schránky.", "Kopírování",
                          wx.OK | wx.ICON_INFORMATION, self)
