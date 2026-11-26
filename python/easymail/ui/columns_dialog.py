"""Columns of the message list: which are shown and in which order (§11.1).

Screen readers read a list row column by column, so the order chosen here is
the order in which a row is spoken and shown on a Braille display. The dialog
is a checked list (Space shows or hides a column) with buttons that move the
selected column; every move is announced.
"""

from typing import Dict, List, Optional, Sequence

import wx

#: Column key → (label, width). The order is the default order of the list.
MESSAGE_COLUMNS: Dict[str, tuple] = {
    "status": ("Stav", 160),
    # "s přílohou" or empty; put first, it is the first thing read for every row.
    "attachments": ("Příloha", 90),
    "sender": ("Od", 180),
    "recipients": ("Komu", 180),
    "subject": ("Předmět", 300),
    "date": ("Datum", 140),
    "size": ("Velikost", 80),
}
DEFAULT_COLUMNS: List[str] = ["status", "sender", "subject", "date", "size"]

#: Header text in the message list itself, where it differs from the label.
#: Screen readers say a column's header before its value on every row; the
#: state ("Přečteno", "Nepřečteno, s hvězdičkou") explains itself, so "Stav"
#: before it on every row is only noise. The columns dialog and menu keep "Stav".
LIST_HEADERS: Dict[str, str] = {"status": ""}


def list_header(key: str) -> str:
    return LIST_HEADERS.get(key, MESSAGE_COLUMNS[key][0])


def normalize_columns(keys: Sequence[str]) -> List[str]:
    """Known keys only, each once; at least one column (else the default)."""
    out: List[str] = []
    for k in keys or []:
        if k in MESSAGE_COLUMNS and k not in out:
            out.append(k)
    return out or list(DEFAULT_COLUMNS)


def columns_text(keys: Sequence[str]) -> str:
    return ", ".join(MESSAGE_COLUMNS[k][0] for k in keys)


class ColumnsDialog(wx.Dialog):
    """Choose and order the columns of the message list."""

    def __init__(self, parent: Optional[wx.Window], current: Sequence[str]):
        super().__init__(parent, title="Sloupce seznamu zpráv", style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName("Sloupce seznamu zpráv")
        shown = normalize_columns(current)
        # Shown columns first, in their order; the hidden ones after them.
        self.order: List[str] = shown + [k for k in MESSAGE_COLUMNS if k not in shown]
        self.result: Optional[List[str]] = None

        sizer = wx.BoxSizer(wx.VERTICAL)
        intro = wx.StaticText(
            self,
            label="Zaškrtnuté sloupce se zobrazí v seznamu zpráv v tomto pořadí; v tomto pořadí je čte i čtečka "
                  "obrazovky. Mezerník sloupec zapne nebo vypne, tlačítka jej posunou.",
        )
        intro.Wrap(440)
        sizer.Add(intro, 0, wx.ALL, 10)
        sizer.Add(wx.StaticText(self, label="&Sloupce:"), 0, wx.LEFT | wx.RIGHT, 10)
        self.list = wx.CheckListBox(self, choices=[MESSAGE_COLUMNS[k][0] for k in self.order])
        self.list.SetName("Sloupce seznamu zpráv v pořadí zobrazení")
        for i, k in enumerate(self.order):
            self.list.Check(i, k in shown)
        self.list.SetSelection(0)
        self.list.Bind(wx.EVT_CHECKLISTBOX, self._on_checked)
        sizer.Add(self.list, 1, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)

        buttons = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_up = wx.Button(self, label="Posunout &nahoru")
        self.btn_down = wx.Button(self, label="Posunout &dolů")
        self.btn_default = wx.Button(self, label="&Výchozí")
        for b in (self.btn_up, self.btn_down, self.btn_default):
            buttons.Add(b, 0, wx.RIGHT, 6)
        self.btn_up.Bind(wx.EVT_BUTTON, lambda _e: self.move(-1))
        self.btn_down.Bind(wx.EVT_BUTTON, lambda _e: self.move(1))
        self.btn_default.Bind(wx.EVT_BUTTON, lambda _e: self.reset())
        sizer.Add(buttons, 0, wx.ALL, 10)

        self.lbl_state = wx.StaticText(self, label="")
        self.lbl_state.SetName("Stav")
        sizer.Add(self.lbl_state, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)

        ok_cancel = self.CreateStdDialogButtonSizer(wx.OK | wx.CANCEL)
        self.FindWindowById(wx.ID_OK).SetLabel("Použít")
        self.FindWindowById(wx.ID_CANCEL).SetLabel("Zrušit")
        sizer.Add(ok_cancel, 0, wx.EXPAND | wx.ALL, 10)
        self.Bind(wx.EVT_BUTTON, self._on_ok, id=wx.ID_OK)
        self.SetSizerAndFit(sizer)
        self.SetMinSize((480, 380))
        self.list.SetFocus()

    def chosen(self) -> List[str]:
        return [k for i, k in enumerate(self.order) if self.list.IsChecked(i)]

    def _say(self, text: str) -> None:
        self.lbl_state.SetLabel(text)

    def move(self, step: int) -> None:
        i = self.list.GetSelection()
        j = i + step
        if i == wx.NOT_FOUND or not 0 <= j < len(self.order):
            self._say("Sloupec už je na kraji seznamu.")
            return
        checked = set(self.chosen())
        self.order[i], self.order[j] = self.order[j], self.order[i]
        self.list.Set([MESSAGE_COLUMNS[k][0] for k in self.order])
        for n, k in enumerate(self.order):
            self.list.Check(n, k in checked)
        self.list.SetSelection(j)
        self.list.SetFocus()
        self._say(f"{MESSAGE_COLUMNS[self.order[j]][0]}: pozice {j + 1} z {len(self.order)}.")

    def reset(self) -> None:
        self.order = list(DEFAULT_COLUMNS) + [k for k in MESSAGE_COLUMNS if k not in DEFAULT_COLUMNS]
        self.list.Set([MESSAGE_COLUMNS[k][0] for k in self.order])
        for i, k in enumerate(self.order):
            self.list.Check(i, k in DEFAULT_COLUMNS)
        self.list.SetSelection(0)
        self.list.SetFocus()
        self._say(f"Výchozí sloupce: {columns_text(DEFAULT_COLUMNS)}.")

    def _on_checked(self, event: wx.CommandEvent) -> None:
        i = event.GetInt()
        if not self.chosen():
            self.list.Check(i, True)  # at least one column stays
            self._say("Alespoň jeden sloupec musí zůstat zobrazený.")
            return
        state = "zobrazen" if self.list.IsChecked(i) else "skryt"
        self._say(f"Sloupec {MESSAGE_COLUMNS[self.order[i]][0]} {state}.")

    def _on_ok(self, event: wx.CommandEvent) -> None:
        self.result = self.chosen()
        event.Skip()
