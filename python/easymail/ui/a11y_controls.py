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
    """ctypes access to the few GTK / ATK calls that set an accessible name."""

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
        self.gtk.gtk_widget_get_accessible.restype = ctypes.c_void_p
        self.gtk.gtk_widget_get_accessible.argtypes = [ctypes.c_void_p]
        self.gtk.gtk_bin_get_child.restype = ctypes.c_void_p
        self.gtk.gtk_bin_get_child.argtypes = [ctypes.c_void_p]
        self.gobject.g_type_name_from_instance.restype = ctypes.c_char_p
        self.gobject.g_type_name_from_instance.argtypes = [ctypes.c_void_p]
        self.atk.atk_object_set_name.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
        self.atk.atk_object_set_description.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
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

    def set(self, window: wx.Window, name: str, description: str = "") -> bool:
        if not self.ok:
            return False
        acc = self.accessible(window)
        if not acc:
            return False
        self.atk.atk_object_set_name(acc, name.encode("utf-8"))
        if description:
            self.atk.atk_object_set_description(acc, description.encode("utf-8"))
        return True


_ATK: Optional[_Atk] = None


def set_accessible_name(window: wx.Window, name: str, description: str = "") -> bool:
    """Name (and description) that Orca reads for the control. No-op off GTK
    (Windows takes the name from the label before the control, see msaa.py)."""
    global _ATK
    if wx.Platform != "__WXGTK__":
        return False
    if _ATK is None:
        _ATK = _Atk()
    try:
        return _ATK.set(window, name, description)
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

    def InsertColumn(self, col: int, heading: str, format: int = wx.LIST_FORMAT_LEFT, width: int = -1) -> int:
        self.AppendTextColumn(heading, self._column_count, width=width if width and width > 0 else -1,
                              mode=dv.DATAVIEW_CELL_INERT)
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

    # --- events ------------------------------------------------------------------------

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
        self._model.ItemAdded(self._model.item(parent), self._model.ObjectToItem(node))
        if first_child and parent is not self._root:
            self._model.ItemChanged(self._model.item(parent))  # it became a container
        return node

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


def label_for(control: wx.Window) -> str:
    """The name a screen reader should read for `control`, by the rule Windows
    applies (msaa.py): the text label created just before it. Lists and trees
    with a name given by EasyMail (e.g. the open folder) use that name."""
    explicit = control.GetName()
    if isinstance(control, dv.DataViewCtrl) and explicit not in _DEFAULT_NAMES:
        return explicit
    parent = control.GetParent()
    if parent is not None:
        siblings = list(parent.GetChildren())
        i = next((n for n, w in enumerate(siblings) if w is control), -1)
        if i > 0 and isinstance(siblings[i - 1], wx.StaticText):
            text = siblings[i - 1].GetLabelText().strip()
            if text:
                return text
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


def apply_gtk_label(control: wx.Window) -> bool:
    name = label_for(control)
    return bool(name) and set_accessible_name(control, name, control.GetHelpText())


def apply_gtk_labels(window: wx.Window) -> int:
    """Give every labelled control of a window its accessible name (GTK)."""
    if wx.Platform != "__WXGTK__" or not window:
        return 0
    return sum(1 for c in _labelled_descendants(window) if apply_gtk_label(c))


def gtk_accessibility_filter(event: wx.Event) -> int:
    """wx.App.FilterEvent on GTK: names for every shown window, and again for
    a control that gets the focus (labels can change, e.g. IMAP / POP3)."""
    kind = event.GetEventType()
    if kind == wx.wxEVT_SHOW:
        obj = event.GetEventObject()
        if isinstance(obj, wx.TopLevelWindow) and getattr(event, "IsShown", lambda: True)():
            wx.CallAfter(apply_gtk_labels, obj)
    elif kind == wx.wxEVT_SET_FOCUS:
        obj = event.GetEventObject()
        if isinstance(obj, LABELLED_CONTROLS):
            apply_gtk_label(obj)
    return -1  # wx.App.FilterEvent: go on processing the event as usual


def report_list_class() -> type:
    return ReportList if use_dataview() else wx.ListCtrl


def folder_tree_class() -> type:
    return FolderTree if use_dataview() else wx.TreeCtrl
