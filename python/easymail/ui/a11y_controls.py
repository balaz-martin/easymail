"""List and tree controls that screen readers can read on every platform (§11).

On Windows wx.ListCtrl and wx.TreeCtrl are the native Win32 controls; NVDA,
JAWS and Narrator read them through MSAA/UIA. On Linux (wxGTK) they are wx's
own *generic* controls, drawn by wx on a plain GTK widget without any
ATK/AT-SPI information: Orca lands on them as on an empty spot (Fedora 43).

wx.dataview.DataViewCtrl is a native GtkTreeView on GTK, with full AT-SPI
support (table or tree role, rows, cells, column headers, expanded state,
selection). The classes here offer the small part of the wx.ListCtrl /
wx.TreeCtrl API that EasyMail uses, on top of DataViewCtrl:

* ReportList: report list, normal (InsertItem / SetItem) or virtual
  (LC_VIRTUAL, SetItemCount + OnGetItemText), single selection, with the
  wx.EVT_LIST_ITEM_* events; selecting from code sends them too, as on
  Windows.
* FolderTree: tree with a hidden root, item data, GetFirstChild /
  GetNextChild and the wx.EVT_TREE_* events.

`report_list_class()` / `folder_tree_class()` choose: DataView on GTK, the
native controls elsewhere. EASYMAIL_DATAVIEW=1 forces the DataView controls
(tests on Windows), EASYMAIL_DATAVIEW=0 the classic ones.
"""

import ctypes
import os
import time
from typing import Any, Callable, Dict, List, Optional

import wx
import wx.dataview as dv


def use_dataview() -> bool:
    forced = os.environ.get("EASYMAIL_DATAVIEW")
    if forced in ("0", "1"):
        return forced == "1"
    return wx.Platform == "__WXGTK__"


# --------------------------------------------------------------------------------------
# Accessible name for AT-SPI (GTK): wx's SetName() does not reach ATK.
# --------------------------------------------------------------------------------------

class _Atk:
    """ctypes access to the few GTK / ATK calls that set an accessible name.

    Orca reads what ATK holds at the moment a control gets the focus. So
    names are set before a window is shown, only when they differ (every
    atk_object_set_name emits a name-changed event, which Orca may read again,
    see ATK bug 665870 / GTK issue 6454), and a control is tied to its text
    label by LABELLED_BY / LABEL_FOR, as gtk_label_set_mnemonic_widget does.
    """

    LABEL_FOR = 3     # AtkRelationType
    LABELLED_BY = 4

    def __init__(self) -> None:
        self.ok = False
        if wx.Platform != "__WXGTK__":
            return
        try:
            self.gtk = ctypes.CDLL("libgtk-3.so.0")
            self.atk = ctypes.CDLL("libatk-1.0.so.0")
            self.gobject = ctypes.CDLL("libgobject-2.0.so.0")
        except OSError:
            return
        p, s, i = ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int
        self.gtk.gtk_widget_get_accessible.restype = p
        self.gtk.gtk_widget_get_accessible.argtypes = [p]
        self.gtk.gtk_bin_get_child.restype = p
        self.gtk.gtk_bin_get_child.argtypes = [p]
        self.gobject.g_type_name_from_instance.restype = s
        self.gobject.g_type_name_from_instance.argtypes = [p]
        self.atk.atk_object_set_name.argtypes = [p, s]
        self.atk.atk_object_set_description.argtypes = [p, s]
        self.atk.atk_object_get_name.restype = s
        self.atk.atk_object_get_name.argtypes = [p]
        self.atk.atk_object_get_description.restype = s
        self.atk.atk_object_get_description.argtypes = [p]
        self.atk.atk_object_add_relationship.restype = i
        self.atk.atk_object_add_relationship.argtypes = [p, i, p]
        self.gtk.gtk_label_get_mnemonic_widget.restype = p
        self.gtk.gtk_label_get_mnemonic_widget.argtypes = [p]
        self.gtk.gtk_label_set_mnemonic_widget.argtypes = [p, p]
        self.gtk.gtk_tree_view_set_headers_clickable.argtypes = [p, i]
        self.gtk.gtk_tree_view_get_column.restype = p
        self.gtk.gtk_tree_view_get_column.argtypes = [p, i]
        self.gtk.gtk_tree_view_column_get_clickable.restype = i
        self.gtk.gtk_tree_view_column_get_clickable.argtypes = [p]
        self.ok = True

    def accessible(self, window: wx.Window) -> Optional[int]:
        getter = getattr(window, "GetGtkWidget", None)  # wxPython on GTK: the GtkWidget pointer
        if not callable(getter):
            return None
        try:
            widget = int(getter() or 0)
        except Exception:
            return None
        if not widget:
            return None
        # DataViewCtrl, multi-line TextCtrl: a scrolled window around the focusable widget.
        if self.gobject.g_type_name_from_instance(widget) == b"GtkScrolledWindow":
            child = self.gtk.gtk_bin_get_child(widget)
            if child:
                widget = child
        return self.gtk.gtk_widget_get_accessible(widget) or None

    def set(self, window: wx.Window, name: Optional[str], description: str = "") -> bool:
        """Set name (None: keep it) and description, each only when it differs."""
        if not self.ok:
            return False
        acc = self.accessible(window)
        if not acc:
            return False
        if name is not None:
            encoded = name.encode("utf-8")
            if self.atk.atk_object_get_name(acc) != encoded:
                self.atk.atk_object_set_name(acc, encoded)
        if description:
            encoded = description.encode("utf-8")
            if self.atk.atk_object_get_description(acc) != encoded:
                self.atk.atk_object_set_description(acc, encoded)
        return True

    def _widget(self, window: wx.Window) -> int:
        getter = getattr(window, "GetGtkWidget", None)
        try:
            return int(getter() or 0) if callable(getter) else 0
        except Exception:
            return 0

    def tree_view(self, window: wx.Window) -> int:
        """The GtkTreeView of a DataViewCtrl (inside its GtkScrolledWindow), else 0."""
        widget = self._widget(window)
        if widget and self.gobject.g_type_name_from_instance(widget) == b"GtkScrolledWindow":
            widget = self.gtk.gtk_bin_get_child(widget) or 0
        if widget and self.gobject.g_type_name_from_instance(widget) == b"GtkTreeView":
            return widget
        return 0

    def headers_out_of_tab_order(self, window: wx.Window) -> bool:
        """Column headers that are not buttons, so Tab does not stop on them.

        wxGTK makes every column header a clickable GtkButton; GTK then moves
        Tab from the rows to each header in turn (Orca: "záhlaví sloupce",
        often without a name) before the next control. A Windows ListCtrl's
        header is no Tab stop, and EasyMail does nothing on a header click.
        The headers stay in the table for AT-SPI: Orca still reads them with
        the cells. Measured on Fedora 43, wxGTK 3.2, Orca 49.

        wxDataViewColumn::OnInternalIdle makes a column clickable again once
        the view is realized (once per column), so this runs on idle too;
        only a clickable header is changed. True: a header was changed."""
        if not self.ok:
            return False
        view = self.tree_view(window)
        if not view:
            return False
        n = 0
        while True:
            column = self.gtk.gtk_tree_view_get_column(view, n)
            if not column:
                return False
            if self.gtk.gtk_tree_view_column_get_clickable(column):
                break
            n += 1
        self.gtk.gtk_tree_view_set_headers_clickable(view, 0)
        return True

    def unlink_label(self, label: wx.Window, control: wx.Window) -> bool:
        """Undo wxGTK's gtk_label_set_mnemonic_widget(label, control).

        wxGTK makes every wx.StaticText the mnemonic label of the window
        created after it. For a control with its own text (check box, radio
        button, button) that adds a wrong LABELLED_BY, so Orca reads the
        unrelated text first ("description of the previous option, check box
        name")."""
        if not self.ok:
            return False
        label_widget, control_widget = self._widget(label), self._widget(control)
        if not label_widget or not control_widget:
            return False
        if self.gobject.g_type_name_from_instance(label_widget) != b"GtkLabel":
            return False
        if self.gtk.gtk_label_get_mnemonic_widget(label_widget) != control_widget:
            return False
        self.gtk.gtk_label_set_mnemonic_widget(label_widget, None)
        return True

    def relate(self, label: wx.Window, control: wx.Window) -> bool:
        """LABELLED_BY / LABEL_FOR between a text label and its control.
        atk_object_add_relationship adds nothing when the pair exists already."""
        if not self.ok:
            return False
        label_acc, control_acc = self.accessible(label), self.accessible(control)
        if not label_acc or not control_acc:
            return False
        self.atk.atk_object_add_relationship(control_acc, self.LABELLED_BY, label_acc)
        self.atk.atk_object_add_relationship(label_acc, self.LABEL_FOR, control_acc)
        return True


_ATK: Optional[_Atk] = None


def _atk() -> Optional[_Atk]:
    global _ATK
    if wx.Platform != "__WXGTK__":
        return None
    if _ATK is None:
        _ATK = _Atk()
    return _ATK if _ATK.ok else None


def set_accessible_name(window: wx.Window, name: str, description: str = "") -> bool:
    """Name (and description) that Orca reads for the control. No-op off GTK
    (Windows takes the name from the label before the control, see msaa.py).
    Unchanged values are not set again (no needless name-changed events)."""
    atk = _atk()
    if atk is None:
        return False
    try:
        return atk.set(window, name, description)
    except Exception:
        return False


def set_accessible_description(window: wx.Window, description: str) -> bool:
    """Only the description (GTK), the accessible name stays as it is."""
    atk = _atk()
    if atk is None:
        return False
    try:
        return atk.set(window, None, description)
    except Exception:
        return False


def headers_out_of_tab_order(window: wx.Window) -> bool:
    """Column headers of a DataViewCtrl that Tab skips (GTK); no-op elsewhere."""
    atk = _atk()
    if atk is None:
        return False
    try:
        return atk.headers_out_of_tab_order(window)
    except Exception:
        return False


def relate_label(label: wx.Window, control: wx.Window) -> bool:
    """Tie a wx.StaticText to the control it labels (GTK: ATK relations)."""
    atk = _atk()
    if atk is None:
        return False
    try:
        return atk.relate(label, control)
    except Exception:
        return False


# --------------------------------------------------------------------------------------
# Events shaped like wx.ListEvent / wx.TreeEvent (handlers call GetIndex / GetItem).
# --------------------------------------------------------------------------------------

class RowEvent:
    def __init__(self, source: wx.Window, index: int):
        self._source, self._index = source, index

    def GetIndex(self) -> int:
        return self._index

    def GetEventObject(self) -> wx.Window:
        return self._source

    def Skip(self, skip: bool = True) -> None:
        pass


class TreeItemEvent:
    def __init__(self, source: wx.Window, item: Any):
        self._source, self._item = source, item

    def GetItem(self) -> Any:
        return self._item

    def GetEventObject(self) -> wx.Window:
        return self._source

    def GetPoint(self) -> wx.Point:
        return wx.DefaultPosition

    def Skip(self, skip: bool = True) -> None:
        pass


# --------------------------------------------------------------------------------------
# ReportList
# --------------------------------------------------------------------------------------

class _TextItem:
    """What wx.ListCtrl.GetItem / GetColumn return, as far as EasyMail reads it."""

    def __init__(self, text: str, width: int = 0):
        self._text, self._width = text, width

    def GetText(self) -> str:
        return self._text

    def GetWidth(self) -> int:
        return self._width


class _RowModel(dv.DataViewVirtualListModel):
    def __init__(self, owner: "ReportList"):
        super().__init__(0)
        self._owner = owner

    def GetColumnCount(self) -> int:
        return max(1, self._owner._column_count)

    def GetColumnType(self, col: int) -> str:
        return "string"

    def GetValueByRow(self, row: int, col: int) -> str:
        try:
            return str(self._owner._cell(row, col))
        except Exception:
            return ""

    def SetValueByRow(self, value: Any, row: int, col: int) -> bool:
        return False


class ReportList(dv.DataViewCtrl):
    """wx.ListCtrl (report, single selection) on a native GtkTreeView."""

    _LIST_EVENTS = {
        wx.EVT_LIST_ITEM_SELECTED.typeId: "selected",
        wx.EVT_LIST_ITEM_FOCUSED.typeId: "focused",
        wx.EVT_LIST_ITEM_DESELECTED.typeId: "deselected",
        wx.EVT_LIST_ITEM_ACTIVATED.typeId: "activated",
    }

    def __init__(self, parent: wx.Window, id: int = wx.ID_ANY, pos: wx.Point = wx.DefaultPosition,
                 size: wx.Size = wx.DefaultSize, style: int = 0, name: str = "listCtrl"):
        self._virtual = bool(style & wx.LC_VIRTUAL)
        dv_style = dv.DV_SINGLE | dv.DV_ROW_LINES
        if style & wx.LC_NO_HEADER:
            dv_style |= dv.DV_NO_HEADER
        super().__init__(parent, id, pos, size, style=dv_style | (style & wx.BORDER_MASK), name=name)
        self._rows: List[List[str]] = []
        self._column_count = 0
        self._count = 0
        self._handlers: Dict[str, List[Callable[[Any], Any]]] = {k: [] for k in self._LIST_EVENTS.values()}
        self._context_handlers: List[Callable[[Any], Any]] = []
        self._last_row = -1
        self._model = _RowModel(self)
        self.AssociateModel(self._model)
        super().Bind(dv.EVT_DATAVIEW_SELECTION_CHANGED, self._on_selection_changed)
        super().Bind(dv.EVT_DATAVIEW_ITEM_ACTIVATED, self._on_activated)
        super().Bind(dv.EVT_DATAVIEW_ITEM_CONTEXT_MENU, self._on_item_context_menu)
        # Column headers are no Tab stops (GTK); wx sends EVT_IDLE right after
        # its OnInternalIdle, which makes them clickable again.
        if wx.Platform == "__WXGTK__":
            super().Bind(wx.EVT_IDLE, self._on_idle_headers)
            super().Bind(wx.EVT_SET_FOCUS, self._on_focus_headers)

    def _on_idle_headers(self, event: wx.IdleEvent) -> None:
        event.Skip()
        headers_out_of_tab_order(self)

    def _on_focus_headers(self, event: wx.FocusEvent) -> None:
        event.Skip()
        headers_out_of_tab_order(self)

    # --- events ------------------------------------------------------------------------

    def Bind(self, event: Any, handler: Callable[[Any], Any], source: Any = None,
             id: int = wx.ID_ANY, id2: int = wx.ID_ANY) -> Any:
        kind = self._LIST_EVENTS.get(getattr(event, "typeId", None))
        if kind:
            self._handlers[kind].append(handler)
            return None
        if event is wx.EVT_CONTEXT_MENU:
            # Also for the item context menu below; a right click can send both: one menu.
            self._context_handlers.append(handler)

            def once(evt: Any, handler: Callable[[Any], Any] = handler) -> Any:
                if self._context_shown_recently():
                    return None
                self._context_time = time.monotonic()
                return handler(evt)

            return super().Bind(event, once, source, id, id2)
        return super().Bind(event, handler, source, id, id2)

    _context_time = 0.0

    def _context_shown_recently(self) -> bool:
        return time.monotonic() - self._context_time < 0.4

    def _fire(self, kind: str, row: int) -> None:
        for handler in list(self._handlers[kind]):
            handler(RowEvent(self, row))

    def _on_selection_changed(self, event: Any) -> None:
        self._notify(self.GetFirstSelected())
        event.Skip()

    def _notify(self, row: int) -> None:
        previous, self._last_row = self._last_row, row
        if row == previous:
            return
        if previous >= 0 and row < 0:
            self._fire("deselected", previous)
        if row >= 0:
            self._fire("selected", row)
            self._fire("focused", row)

    def _on_activated(self, event: Any) -> None:
        row = self._row_of(event.GetItem())
        if row >= 0:
            self._fire("activated", row)

    def _on_item_context_menu(self, event: Any) -> None:
        # Right click / menu key on a row: the same handlers as EVT_CONTEXT_MENU.
        if self._context_handlers:
            if self._context_shown_recently():
                return
            self._context_time = time.monotonic()
            ctx = wx.ContextMenuEvent(wx.wxEVT_CONTEXT_MENU, self.GetId(), wx.DefaultPosition)
            ctx.SetEventObject(self)
            for handler in list(self._context_handlers):
                handler(ctx)
        else:
            event.Skip()

    # --- rows ----------------------------------------------------------------------------

    def _row_of(self, item: Any) -> int:
        if item is None or not item.IsOk():
            return -1
        return int(self._model.GetRow(item))

    def _item(self, row: int) -> Any:
        return self._model.GetItem(row)

    def _cell(self, row: int, col: int) -> str:
        if self._virtual:
            return self.OnGetItemText(row, col)
        if 0 <= row < len(self._rows) and 0 <= col < len(self._rows[row]):
            return self._rows[row][col]
        return ""

    def OnGetItemText(self, item: int, column: int) -> str:  # virtual lists override this
        return ""

    def GetItemCount(self) -> int:
        return self._count if self._virtual else len(self._rows)

    def SetItemCount(self, count: int) -> None:
        """Virtual list: new row count. Selection and current row are kept when
        they still exist (as wx.ListCtrl does)."""
        count = max(0, int(count))
        selected = self.GetFirstSelected()
        if count == self._count:
            self.Refresh()
            return
        self._count = count
        self._model.Reset(count)
        self._last_row = -1
        if 0 <= selected < count:
            # Restored silently (wx.ListCtrl sends nothing here): noted first,
            # so the selection event GTK may send for it changes nothing.
            self._last_row = selected
            item = self._item(selected)
            super().Select(item)
            self.SetCurrentItem(item)

    def PrependItems(self, count: int) -> None:
        """Virtual list: `count` new rows at the top (new mail), the others
        unchanged. GTK is told only about these rows: a Reset rebuilds every
        row, and with GTK's AT-SPI bridge loaded (Orca running) that took
        about 100 ms for 20,000 rows on the GUI thread (§10.5, limit 50 ms).
        The selected row stays selected (GTK moves it down)."""
        count = max(0, int(count))
        if not self._virtual or not count:
            return
        for _ in range(count):
            self._model.RowPrepended()
        self._count += count
        if self._last_row >= 0:
            self._last_row += count

    def DeleteItemAt(self, index: int) -> bool:
        """Virtual list: the row at `index` is gone, the others unchanged
        (a deleted or moved message). Like PrependItems, without a Reset."""
        if not self._virtual or not 0 <= index < self._count:
            return False
        self._model.RowDeleted(index)
        self._count -= 1
        if self._last_row == index:
            self._last_row = -1
        elif self._last_row > index:
            self._last_row -= 1
        return True

    def InsertColumn(self, col: int, heading: str, format: int = wx.LIST_FORMAT_LEFT, width: int = -1) -> int:
        self.AppendTextColumn(heading, self._column_count, width=width if width and width > 0 else -1,
                              mode=dv.DATAVIEW_CELL_INERT)
        # wxGTK makes each new column's header clickable (a Tab stop), and
        # again on idle once shown: see _Atk.headers_out_of_tab_order.
        headers_out_of_tab_order(self)
        self._column_count += 1
        for row in self._rows:
            row.extend([""] * (self._column_count - len(row)))
        return self._column_count - 1

    def DeleteAllColumns(self) -> bool:
        self.ClearColumns()
        self._column_count = 0
        return True

    def InsertItem(self, index: int, label: str, imageIndex: int = -1) -> int:
        index = max(0, min(int(index), len(self._rows)))
        self._rows.insert(index, [str(label)] + [""] * max(0, self._column_count - 1))
        self._model.RowInserted(index)
        if self._last_row >= index:
            self._last_row += 1
        return index

    def SetItem(self, index: int, column: int, label: str, imageId: int = -1) -> bool:
        if not 0 <= index < len(self._rows) or not 0 <= column < self._column_count:
            return False
        self._rows[index][column] = str(label)
        self._model.RowChanged(index)
        return True

    def GetItemText(self, index: int, col: int = 0) -> str:
        return self._cell(index, col)

    def GetItem(self, itemIdx: int, col: int = 0) -> "_TextItem":
        """wx.ListCtrl.GetItem: the cell's text (GetText)."""
        return _TextItem(self._cell(itemIdx, col))

    def GetColumn(self, col: int) -> "_TextItem":
        """wx.ListCtrl.GetColumn: the header text (GetText), width (GetWidth)."""
        column = super().GetColumn(col)
        return _TextItem(column.GetTitle() if column else "", column.GetWidth() if column else 0)

    def DeleteItem(self, index: int) -> bool:
        if not 0 <= index < len(self._rows):
            return False
        del self._rows[index]
        self._model.RowDeleted(index)
        if self._last_row == index:
            self._last_row = -1
        elif self._last_row > index:
            self._last_row -= 1
        return True

    def DeleteAllItems(self) -> bool:
        self._rows = []
        self._count = 0
        self._model.Reset(0)
        self._last_row = -1
        return True

    def RefreshItem(self, index: int) -> None:
        if 0 <= index < self.GetItemCount():
            self._model.RowChanged(index)

    # --- selection -------------------------------------------------------------------------

    def GetFirstSelected(self, *args: Any) -> int:
        return self._row_of(self.GetSelection())

    def GetSelectedItemCount(self) -> int:
        return 1 if self.GetFirstSelected() >= 0 else 0

    def Select(self, index: Any, on: bool = True) -> None:  # noqa: A003 - wx.ListCtrl API
        if isinstance(index, dv.DataViewItem):
            super().Select(index)
            return
        if not 0 <= index < self.GetItemCount():
            return
        item = self._item(index)
        if on:
            super().Select(item)
            self.SetCurrentItem(item)
            self.EnsureVisible(item)
            # Like wx.ListCtrl on Windows: selecting from code sends the events.
            self._notify(index)
        else:
            self.Unselect(item)
            if self._last_row == index:
                self._last_row = -1
                self._fire("deselected", index)

    def Focus(self, index: int) -> None:
        if 0 <= index < self.GetItemCount():
            item = self._item(index)
            self.SetCurrentItem(item)
            self.EnsureVisible(item)
            self._fire("focused", index)

    def GetFocusedItem(self) -> int:
        return self._row_of(self.GetCurrentItem())

    def EnsureVisible(self, index: Any, column: Any = None) -> None:
        if isinstance(index, int):
            if not 0 <= index < self.GetItemCount():
                return
            index = self._item(index)
        if column is None:
            super().EnsureVisible(index)
        else:
            super().EnsureVisible(index, column)

    def SetName(self, name: str) -> None:
        super().SetName(name)
        set_accessible_name(self, name, self.GetHelpText())

    def SetHelpText(self, text: str) -> None:
        super().SetHelpText(text)
        set_accessible_name(self, self.GetName(), text)


# --------------------------------------------------------------------------------------
# FolderTree
# --------------------------------------------------------------------------------------

class TreeNode:
    """A tree item (what wx.TreeItemId is for wx.TreeCtrl)."""

    __slots__ = ("text", "data", "parent", "children", "valid")

    def __init__(self, text: str = "", parent: Optional["TreeNode"] = None, valid: bool = True):
        self.text, self.parent, self.valid = text, parent, valid
        self.data: Any = None
        self.children: List["TreeNode"] = []

    def IsOk(self) -> bool:
        return self.valid

    def __bool__(self) -> bool:
        return self.valid


_INVALID = TreeNode(valid=False)


class _TreeModel(dv.PyDataViewModel):
    def __init__(self, root: TreeNode):
        super().__init__()
        self.root = root

    def node(self, item: Any) -> TreeNode:
        return self.root if not item or not item.IsOk() else self.ItemToObject(item)

    def item(self, node: TreeNode) -> Any:
        return dv.NullDataViewItem if node is self.root or not node.valid else self.ObjectToItem(node)

    def GetColumnCount(self) -> int:
        return 1

    def GetColumnType(self, col: int) -> str:
        return "string"

    def GetChildren(self, parent: Any, children: Any) -> int:
        node = self.node(parent)
        for child in node.children:
            children.append(self.ObjectToItem(child))
        return len(node.children)

    def IsContainer(self, item: Any) -> bool:
        return bool(self.node(item).children) if item and item.IsOk() else True

    def GetParent(self, item: Any) -> Any:
        if not item or not item.IsOk():
            return dv.NullDataViewItem
        parent = self.ItemToObject(item).parent
        return self.item(parent) if parent is not None else dv.NullDataViewItem

    def GetValue(self, item: Any, col: int) -> str:
        return self.ItemToObject(item).text

    def SetValue(self, value: Any, item: Any, col: int) -> bool:
        return False


class FolderTree(dv.DataViewCtrl):
    """wx.TreeCtrl (hidden root, single selection) on a native GtkTreeView."""

    _TREE_EVENTS = {
        wx.EVT_TREE_SEL_CHANGED.typeId: "changed",
        wx.EVT_TREE_ITEM_ACTIVATED.typeId: "activated",
        wx.EVT_TREE_ITEM_MENU.typeId: "menu",
    }

    def __init__(self, parent: wx.Window, id: int = wx.ID_ANY, pos: wx.Point = wx.DefaultPosition,
                 size: wx.Size = wx.DefaultSize, style: int = 0, name: str = "treeCtrl"):
        super().__init__(parent, id, pos, size, style=dv.DV_SINGLE | dv.DV_NO_HEADER | (style & wx.BORDER_MASK),
                         name=name)
        self._root = TreeNode("")
        self._handlers: Dict[str, List[Callable[[Any], Any]]] = {k: [] for k in self._TREE_EVENTS.values()}
        self._last: TreeNode = _INVALID
        self._model = _TreeModel(self._root)
        self.AssociateModel(self._model)
        self.AppendTextColumn("Složka", 0, mode=dv.DATAVIEW_CELL_INERT)
        super().Bind(dv.EVT_DATAVIEW_SELECTION_CHANGED, self._on_selection_changed)
        super().Bind(dv.EVT_DATAVIEW_ITEM_ACTIVATED, self._on_activated)
        super().Bind(dv.EVT_DATAVIEW_ITEM_CONTEXT_MENU, self._on_context_menu)
        super().Bind(wx.EVT_KEY_DOWN, self._on_key_down)

    # --- events ------------------------------------------------------------------------

    _LEFT = (wx.WXK_LEFT, wx.WXK_NUMPAD_LEFT)
    _RIGHT = (wx.WXK_RIGHT, wx.WXK_NUMPAD_RIGHT)

    def _on_key_down(self, event: wx.KeyEvent) -> None:
        """Left / Right as in wx.TreeCtrl on Windows (GtkTreeView ignores them).

        Left: collapse the expanded item, else go to its parent.
        Right: expand the collapsed item, else go to its first child."""
        key = event.GetKeyCode()
        if event.HasAnyModifiers() or key not in self._LEFT + self._RIGHT:
            event.Skip()
            return
        node = self._selected_node()
        if not node.valid:
            event.Skip()
            return
        if key in self._LEFT:
            if node.children and self.IsExpanded(node):
                self.Collapse(node)
            elif node.parent is not None and node.parent is not self._root:
                self.SelectItem(node.parent)
        elif node.children:
            if not self.IsExpanded(node):
                self.Expand(node)
            else:
                self.SelectItem(node.children[0])

    def Bind(self, event: Any, handler: Callable[[Any], Any], source: Any = None,
             id: int = wx.ID_ANY, id2: int = wx.ID_ANY) -> Any:
        kind = self._TREE_EVENTS.get(getattr(event, "typeId", None))
        if kind:
            self._handlers[kind].append(handler)
            return None
        return super().Bind(event, handler, source, id, id2)

    def _fire(self, kind: str, node: TreeNode) -> None:
        for handler in list(self._handlers[kind]):
            handler(TreeItemEvent(self, node))

    def _selected_node(self) -> TreeNode:
        item = dv.DataViewCtrl.GetSelection(self)
        if item is None or not item.IsOk():
            return _INVALID
        return self._model.ItemToObject(item)

    def _on_selection_changed(self, event: Any) -> None:
        node = self._selected_node()
        if node is not self._last:
            self._last = node
            if node.valid:
                self._fire("changed", node)
        event.Skip()

    def _on_activated(self, event: Any) -> None:
        item = event.GetItem()
        if item is not None and item.IsOk():
            self._fire("activated", self._model.ItemToObject(item))

    def _on_context_menu(self, event: Any) -> None:
        item = event.GetItem()
        node = self._model.ItemToObject(item) if item is not None and item.IsOk() else self._selected_node()
        if node.valid:
            self._fire("menu", node)

    # --- items -----------------------------------------------------------------------------

    def AddRoot(self, text: str, image: int = -1, selImage: int = -1, data: Any = None) -> TreeNode:
        self._root.text = text
        self._root.data = data
        return self._root

    def GetRootItem(self) -> TreeNode:
        return self._root

    def AppendItem(self, parent: TreeNode, text: str, image: int = -1, selImage: int = -1,
                   data: Any = None) -> TreeNode:
        node = TreeNode(str(text), parent)
        node.data = data
        first_child = not parent.children
        parent.children.append(node)
        if first_child and parent is not self._root:
            self._readd_as_container(parent)
        else:
            self._model.ItemAdded(self._model.item(parent), self._model.ObjectToItem(node))
        return node

    def _readd_as_container(self, node: TreeNode) -> None:
        """A leaf got its first child: re-insert it so the view treats it as a container.

        wxGTK crashes (SIGSEGV) on ItemAdded under an item it knows as a leaf,
        and ItemChanged does not turn a leaf into a container there. Removing
        and re-adding the item makes the view ask for its children again
        (GetChildren). Selection of the item is restored without an event.
        """
        item = self._model.item(node)
        selected = dv.DataViewCtrl.GetSelection(self)
        was_selected = selected is not None and selected.IsOk() and self._model.ItemToObject(selected) is node
        parent_item = self._model.item(node.parent) if node.parent is not None else dv.NullDataViewItem
        self._model.ItemDeleted(parent_item, item)
        self._model.ItemAdded(parent_item, item)
        # The view re-creates the item without children and does not read them
        # until it shows the branch. Announce them now: a later change below
        # this item (ItemDeleted of an unknown child) would otherwise fail an
        # assertion inside wxGTK and crash the process (SIGSEGV).
        for child in node.children:
            self._model.ItemAdded(item, self._model.ObjectToItem(child))
        if was_selected:
            self._last = node  # restored, not a new selection by the user
            dv.DataViewCtrl.Select(self, item)

    def GetItemText(self, node: TreeNode, column: int = 0) -> str:
        return node.text if node.valid else ""

    def SetItemText(self, node: TreeNode, text: str, column: int = 0) -> None:
        if node.valid and node is not self._root:
            node.text = str(text)
            self._model.ItemChanged(self._model.item(node))

    def GetItemData(self, node: TreeNode) -> Any:
        return node.data if node.valid else None

    def SetItemData(self, node: TreeNode, data: Any) -> None:
        if node.valid:
            node.data = data

    def GetItemParent(self, node: TreeNode) -> TreeNode:
        return node.parent if node.valid and node.parent is not None else _INVALID

    def ItemHasChildren(self, node: TreeNode) -> bool:
        return node.valid and bool(node.children)

    def GetChildrenCount(self, node: TreeNode, recursively: bool = True) -> int:
        if not node.valid:
            return 0
        if not recursively:
            return len(node.children)
        return sum(1 + self.GetChildrenCount(c, True) for c in node.children)

    def GetFirstChild(self, node: TreeNode) -> tuple:
        if node.valid and node.children:
            return node.children[0], 1
        return _INVALID, 0

    def GetNextChild(self, node: TreeNode, cookie: int) -> tuple:
        if node.valid and 0 <= cookie < len(node.children):
            return node.children[cookie], cookie + 1
        return _INVALID, cookie

    def _sibling(self, node: TreeNode, step: int) -> TreeNode:
        if not node.valid or node.parent is None:
            return _INVALID
        siblings = node.parent.children
        i = siblings.index(node) + step if node in siblings else -1
        return siblings[i] if 0 <= i < len(siblings) else _INVALID

    def GetNextSibling(self, node: TreeNode) -> TreeNode:
        return self._sibling(node, 1)

    def GetPrevSibling(self, node: TreeNode) -> TreeNode:
        return self._sibling(node, -1)

    def GetLastChild(self, node: TreeNode) -> TreeNode:
        return node.children[-1] if node.valid and node.children else _INVALID

    def _contains(self, ancestor: TreeNode, node: TreeNode) -> bool:
        while node is not None:
            if node is ancestor:
                return True
            node = node.parent
        return False

    def Delete(self, node: TreeNode) -> None:
        if not node.valid or node is self._root or node.parent is None:
            return
        parent = node.parent
        if node in parent.children:
            if self._last.valid and self._contains(node, self._last):
                self._last = _INVALID
            item = self._model.ObjectToItem(node)
            parent.children.remove(node)
            self._model.ItemDeleted(self._model.item(parent), item)
            if not parent.children and parent is not self._root:
                self._model.ItemChanged(self._model.item(parent))
        node.parent = None

    def DeleteChildren(self, node: TreeNode) -> None:
        for child in list(node.children):
            self.Delete(child)

    def DeleteAllItems(self) -> None:
        self.DeleteChildren(self._root)

    # --- selection -------------------------------------------------------------------------

    def GetSelection(self) -> TreeNode:
        """The selected item, as wx.TreeCtrl returns it (invalid when none)."""
        return self._selected_node()

    def SelectItem(self, node: TreeNode, select: bool = True) -> None:
        if not node.valid or node is self._root:
            return
        item = self._model.ObjectToItem(node)
        parent = node.parent
        while parent is not None and parent is not self._root:
            self.Expand(self._model.ObjectToItem(parent))
            parent = parent.parent
        if select:
            super().Select(item)
            self.SetCurrentItem(item)
            self.EnsureVisible(item)
            if node is not self._last:  # wx.TreeCtrl sends SEL_CHANGED for a selection from code
                self._last = node
                self._fire("changed", node)
        else:
            self.Unselect(item)

    def Expand(self, node: Any) -> None:
        if isinstance(node, TreeNode):
            if not node.valid or node is self._root or not node.children:
                return
            node = self._model.ObjectToItem(node)
        super().Expand(node)

    def Collapse(self, node: Any) -> None:
        if isinstance(node, TreeNode):
            if not node.valid or node is self._root or not node.children:
                return
            node = self._model.ObjectToItem(node)
        super().Collapse(node)

    def IsExpanded(self, node: Any) -> bool:
        if isinstance(node, TreeNode):
            if not node.valid or node is self._root:
                return True
            node = self._model.ObjectToItem(node)
        return super().IsExpanded(node)

    def EnsureVisible(self, node: Any, column: Any = None) -> None:
        if isinstance(node, TreeNode):
            node = self._model.ObjectToItem(node)
        if column is None:
            super().EnsureVisible(node)
        else:
            super().EnsureVisible(node, column)

    def SetName(self, name: str) -> None:
        super().SetName(name)
        set_accessible_name(self, name, self.GetHelpText())

    def SetHelpText(self, text: str) -> None:
        super().SetHelpText(text)
        set_accessible_name(self, self.GetName(), text)


# --------------------------------------------------------------------------------------
# Labels of edit fields, choices, spins and lists for AT-SPI (GTK)
# --------------------------------------------------------------------------------------

#: Controls without a text of their own: a screen reader names them after a label.
LABELLED_CONTROLS = (wx.TextCtrl, wx.SpinCtrl, wx.SpinCtrlDouble, wx.ComboBox, wx.Choice, wx.ListBox,
                     wx.SearchCtrl, dv.DataViewCtrl)

#: wx's default window names (not a name given by EasyMail).
_DEFAULT_NAMES = {"", "text", "spinCtrl", "spinCtrlDouble", "comboBox", "choice", "listBox", "checkListBox",
                  "searchCtrl", "dataviewCtrl", "listCtrl", "treeCtrl", "wxSpinCtrl", "panel"}


def _label_before(control: wx.Window) -> Optional[wx.StaticText]:
    """The text label created just before `control` (the rule msaa.py applies)."""
    parent = control.GetParent()
    if parent is None:
        return None
    siblings = list(parent.GetChildren())
    i = next((n for n, w in enumerate(siblings) if w is control), -1)
    if i > 0 and isinstance(siblings[i - 1], wx.StaticText) and siblings[i - 1].GetLabelText().strip():
        return siblings[i - 1]
    return None


def label_for(control: wx.Window) -> str:
    """The name a screen reader should read for `control`, by the rule Windows
    applies (msaa.py): the text label created just before it. Lists and trees
    with a name given by EasyMail (e.g. the open folder) use that name."""
    explicit = control.GetName()
    if isinstance(control, dv.DataViewCtrl) and explicit not in _DEFAULT_NAMES:
        return explicit
    label = _label_before(control)
    if label is not None:
        return label.GetLabelText().strip()
    return "" if explicit in _DEFAULT_NAMES else explicit


def _labelled_descendants(window: wx.Window) -> List[wx.Window]:
    found: List[wx.Window] = []
    stack = list(window.GetChildren())
    while stack:
        w = stack.pop()
        if isinstance(w, LABELLED_CONTROLS):
            found.append(w)
        if not isinstance(w, wx.TopLevelWindow):
            stack.extend(w.GetChildren())
    return found


#: GtkComboBox: its accessible name is the selected value, which Orca reads
#: after the label from LABELLED_BY ("Label: value, combo box"). Overwriting
#: the name with the label would hide the value.
_VALUE_NAMED = (wx.Choice, wx.ComboBox)


def apply_gtk_label(control: wx.Window) -> bool:
    name = label_for(control)
    if not name:
        return False
    label = _label_before(control)
    if label is not None and not isinstance(control, dv.DataViewCtrl):
        if relate_label(label, control) and isinstance(control, _VALUE_NAMED):
            return set_accessible_description(control, control.GetHelpText())
    return set_accessible_name(control, name, control.GetHelpText())


#: Controls that carry their own text: no wx.StaticText is their label.
SELF_LABELLED_CONTROLS = (wx.CheckBox, wx.RadioButton, wx.Button, wx.ToggleButton)


def unlink_foreign_labels(window: wx.Window) -> int:
    """Remove the label wxGTK ties to a self-labelled control (see _Atk.unlink_label)."""
    atk = _atk()
    if atk is None or not window:
        return 0
    count = 0
    stack = list(window.GetChildren())
    while stack:
        w = stack.pop()
        if not isinstance(w, wx.TopLevelWindow):
            stack.extend(w.GetChildren())
        if isinstance(w, SELF_LABELLED_CONTROLS):
            parent = w.GetParent()
            siblings = list(parent.GetChildren()) if parent is not None else []
            i = next((n for n, x in enumerate(siblings) if x is w), -1)
            if i > 0 and isinstance(siblings[i - 1], wx.StaticText):
                try:
                    count += atk.unlink_label(siblings[i - 1], w)
                except Exception:
                    pass
    return count


def apply_gtk_labels(window: wx.Window) -> int:
    """Give every labelled control of a window its accessible name (GTK)."""
    if wx.Platform != "__WXGTK__" or not window:
        return 0
    unlink_foreign_labels(window)
    return sum(1 for c in _labelled_descendants(window) if apply_gtk_label(c))


def _first_focusable(window: wx.Window) -> Optional[wx.Window]:
    """The first control in tab order (creation order), as wx on Windows picks it."""
    for child in window.GetChildren():
        if isinstance(child, wx.TopLevelWindow) or not child.IsShown() or not child.IsEnabled():
            continue
        if isinstance(child, (wx.Panel, wx.ScrolledWindow)) and not isinstance(child, dv.DataViewCtrl):
            found = _first_focusable(child)
            if found is not None:
                return found
            continue
        if child.AcceptsFocus():
            return child
    return None


def _inside(window: Optional[wx.Window], top: wx.Window) -> bool:
    while window is not None:
        if window is top:
            return True
        if isinstance(window, wx.TopLevelWindow):
            return False
        window = window.GetParent()
    return False


def _watch_initial_focus(dialog: wx.Dialog) -> None:
    """Make the focus GTK really gives a new dialog the one wx reports.

    Measured on wxGTK 3.2 (Orca 49): GTK focuses the default button when it
    maps a dialog. A control focused in the constructor then is wx's focus but
    not GTK's, so the first Tab "moves" to the same control again; without a
    SetFocus the dialog starts on the OK button instead of its first control
    (as wx does on Windows). So the intended control (the one focused while
    the dialog was being built, else its first control) is focused before the
    dialog is mapped, and once more when it is active, for GTK.
    """
    focus = wx.Window.FindFocus()
    # wxGTK already reports the default button here when nothing was focused.
    intended = (focus if _inside(focus, dialog) and focus is not dialog and focus is not dialog.GetDefaultItem()
                else None)
    if getattr(dialog, "_easymail_focus_watch", False):
        return
    dialog._easymail_focus_watch = True
    if intended is None:
        # Before GTK maps the dialog: Orca then gets no focus event for the
        # default button followed at once by one for the first control.
        intended = _first_focusable(dialog)
        if intended is not None:
            intended.SetFocus()

    def on_activate(event: wx.ActivateEvent) -> None:
        event.Skip()
        if not event.GetActive():
            return
        dialog.Unbind(wx.EVT_ACTIVATE, handler=on_activate)
        wx.CallAfter(settle)

    def settle() -> None:
        if not dialog:
            return
        current = wx.Window.FindFocus()
        if _inside(current, dialog) and current is not dialog and current is not intended \
                and current is not dialog.GetDefaultItem():
            return  # moved on already (the user, or the dialog's own code)
        target = intended if intended and intended.IsShownOnScreen() and intended.IsEnabled() else None
        if target is None:
            target = _first_focusable(dialog)
        if target is not None:
            target.SetFocus()  # again: GTK's focus becomes the one wx reports

    dialog.Bind(wx.EVT_ACTIVATE, on_activate)


def gtk_accessibility_filter(event: wx.Event) -> int:
    """wx.App.FilterEvent on GTK: names for every window when it is shown,
    and again for a control that gets the focus (labels can change, e.g.
    IMAP / POP3; unchanged names are not set again).

    The names are set at once, before GTK maps the window and moves the focus
    into it: Orca reads the first control with its name, not without one and
    then once more after a name change. A second pass after the event loop
    has run catches controls created while the window was being shown."""
    kind = event.GetEventType()
    if kind == wx.wxEVT_SHOW:
        obj = event.GetEventObject()
        if isinstance(obj, wx.TopLevelWindow) and getattr(event, "IsShown", lambda: True)():
            apply_gtk_labels(obj)
            wx.CallAfter(lambda w=obj: w and apply_gtk_labels(w))
            if isinstance(obj, wx.Dialog):
                _watch_initial_focus(obj)
    elif kind == wx.wxEVT_SET_FOCUS:
        obj = event.GetEventObject()
        if isinstance(obj, LABELLED_CONTROLS):
            apply_gtk_label(obj)
    return -1  # wx.App.FilterEvent: go on processing the event as usual


def report_list_class() -> type:
    return ReportList if use_dataview() else wx.ListCtrl


def folder_tree_class() -> type:
    return FolderTree if use_dataview() else wx.TreeCtrl
