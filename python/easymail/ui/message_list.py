"""Virtual message list of the main window (§10.5): rows are drawn on demand,
so folders with thousands of messages open without blocking the GUI thread.
"""

import operator
from typing import Any, Dict, List
import wx

from easymail.ui.a11y_controls import report_list_class

from easymail.ui.columns_dialog import DEFAULT_COLUMNS, MESSAGE_COLUMNS, list_header, normalize_columns
from easymail.ui.main_actions import READ_TEXT, UNREAD_TEXT, is_unread
from easymail.ui.reader_window import clean_header_text
from easymail.ui.main_support import compact_date


def _same(a: List[Any], b: List[Any]) -> bool:
    """The same message objects in the same order (identity, not equality)."""
    return len(a) == len(b) and all(map(operator.is_, a, b))


def _prepended(old: List[Any], new: List[Any]) -> int:
    """How many rows `new` adds in front of an unchanged `old`, else 0."""
    added = len(new) - len(old)
    if added <= 0 or new[added] is not old[0] or new[-1] is not old[-1]:
        return 0
    return added if _same(new[added:], old) else 0


def _removed_one(old: List[Any], new: List[Any]) -> int:
    """Index of the one row `new` lacks, the others unchanged, else -1."""
    if len(new) != len(old) - 1:
        return -1
    i = next((n for n, same in enumerate(map(operator.is_, old, new)) if not same), len(new))
    return i if _same(new[i:], old[i + 1:]) else -1


class _TreeSelection:
    """Minimal stand-in for a tree event: the selected item."""

    def __init__(self, item: wx.TreeItemId):
        self._item = item

    def GetItem(self) -> wx.TreeItemId:
        return self._item


class VirtualMessageListCtrl(report_list_class()):
    """Accessible virtual ListCtrl that supports 50,000+ items without UI freeze (§10.1)."""

    def __init__(self, parent: wx.Window):
        super().__init__(
            parent,
            style=wx.LC_REPORT | wx.LC_VIRTUAL | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self._items: List[Dict[str, Any]] = []
        # Compact Braille rows: shorter texts, same states and meaning (§10.3).
        self.compact = False
        self.columns: List[str] = list(DEFAULT_COLUMNS)

    def set_items(self, items: List[Dict[str, Any]]) -> None:
        old, self._items = self._items, items
        # Linux (ReportList): new mail on top or one message gone is told to
        # GTK as just that change, not as a new model (§10.5, ReportList.PrependItems).
        prepend = getattr(self, "PrependItems", None)
        if prepend is not None and old and len(items) != len(old):
            added = _prepended(old, items)
            if added:
                prepend(added)
                return
            removed = _removed_one(old, items)
            if removed >= 0 and self.DeleteItemAt(removed):
                return
        self.SetItemCount(len(items))

    def get_items(self) -> List[Dict[str, Any]]:
        return self._items

    def set_columns(self, keys: List[str]) -> None:
        """Show these columns in this order (screen readers read them so)."""
        self.columns = normalize_columns(keys)
        self.DeleteAllColumns()
        for i, key in enumerate(self.columns):
            _label, width = MESSAGE_COLUMNS[key]
            self.InsertColumn(i, list_header(key), width=width)
        self.Refresh()

    def OnGetItemText(self, item: int, column: int) -> str:
        if not 0 <= item < len(self._items) or not 0 <= column < len(self.columns):
            return ""
        return self.cell_text(self._items[item], self.columns[column])

    def cell_text(self, m: Dict[str, Any], key: str) -> str:
        """Text of one cell; `key` is a column of MESSAGE_COLUMNS."""
        if key == "status":
            # The star is also spelled out: state never by symbol alone (§11.1).
            flagged = ", s hvězdičkou" if m.get("is_flagged") or m.get("flagged") else ""
            if m.get("has_attachments") is True and "attachments" not in self.columns:
                flagged += ", s přílohou"  # said once: in its own column when that is shown
            if "is_read" in m and not (m.get("outbox") or m.get("draft")):
                status_txt = UNREAD_TEXT if is_unread(m) else READ_TEXT
            else:
                status_txt = str(m.get("status", UNREAD_TEXT))
            pending = ", čeká na připojení" if m.get("pending_flags") else ""
            return f"{status_txt}{flagged}{pending}"
        elif key == "sender":
            # Sent mail shows its recipients here, unless they have a column of their own.
            if m.get("from_sender") is not None and "recipients" in self.columns:
                sender = clean_header_text(m.get("from_sender", ""))
            else:
                sender = clean_header_text(m.get("sender", ""))
            if self.compact:
                name = sender.split("<")[0].strip().strip('"')
                return name or sender
            return sender
        elif key == "attachments":
            # Empty without an attachment, so a screen reader does not say "bez přílohy" on every row.
            return "s přílohou" if m.get("has_attachments") is True else ""
        elif key == "recipients":
            to = clean_header_text(m.get("recipients", ""))
            return (to.split("<")[0].strip().strip('"') or to) if self.compact else to
        elif key == "subject":
            subject = clean_header_text(m.get("subject", ""))
            pos = m.get("thread_position")
            if pos:
                index, size = pos
                return f"{subject} (konverzace {index} z {size})" if size > 1 else subject
            return subject
        elif key == "date":
            date = clean_header_text(m.get("date", ""))
            return compact_date(date) if self.compact else date
        elif key == "size":
            return str(m.get("size", ""))
        return ""
