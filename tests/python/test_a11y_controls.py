"""List and tree controls on wx.dataview (native GtkTreeView on Linux, read
by Orca through AT-SPI): the wx.ListCtrl / wx.TreeCtrl API EasyMail uses.

The whole UI suite also runs with these controls: EASYMAIL_DATAVIEW=1
(scripts/check.ps1 does a second pytest pass with it).
"""

import pytest
import wx

import easymail.ui.a11y_controls as ac
from easymail.ui.a11y_controls import FolderTree, ReportList


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


@pytest.fixture
def frame(wx_app):
    f = wx.Frame(None)
    p = wx.Panel(f)
    yield p
    f.Destroy()


def recorder(ctrl, *events):
    seen = []
    for name, evt in events:
        ctrl.Bind(evt, lambda e, n=name: seen.append((n, e.GetIndex() if hasattr(e, "GetIndex") else e.GetItem())))
    return seen


def test_choice_of_implementation(monkeypatch):
    monkeypatch.setenv("EASYMAIL_DATAVIEW", "1")
    assert ac.report_list_class() is ReportList and ac.folder_tree_class() is FolderTree
    monkeypatch.setenv("EASYMAIL_DATAVIEW", "0")
    assert ac.report_list_class() is wx.ListCtrl and ac.folder_tree_class() is wx.TreeCtrl
    monkeypatch.delenv("EASYMAIL_DATAVIEW")
    assert ac.use_dataview() == (wx.Platform == "__WXGTK__"), "DataView exactly where wx's lists are generic"


def test_report_list_rows_columns_and_events(frame):
    lst = ReportList(frame, style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME)
    lst.InsertColumn(0, "Jméno", width=120)
    lst.InsertColumn(1, "E-mail")
    assert lst.GetColumnCount() == 2 and lst.GetColumn(1).GetText() == "E-mail"
    for i, (name, mail) in enumerate([("Jan", "jan@x.cz"), ("Eva", "eva@x.cz"), ("Petr", "petr@x.cz")]):
        assert lst.InsertItem(i, name) == i
        lst.SetItem(i, 1, mail)
    assert lst.GetItemCount() == 3
    assert lst.GetItemText(1) == "Eva" and lst.GetItem(1, 1).GetText() == "eva@x.cz"
    assert lst.GetFirstSelected() == -1

    seen = recorder(lst, ("sel", wx.EVT_LIST_ITEM_SELECTED), ("focus", wx.EVT_LIST_ITEM_FOCUSED),
                    ("desel", wx.EVT_LIST_ITEM_DESELECTED), ("act", wx.EVT_LIST_ITEM_ACTIVATED))
    lst.Select(2)
    assert lst.GetFirstSelected() == 2
    assert seen == [("sel", 2), ("focus", 2)], "selecting from code sends the events, as wx.ListCtrl does"
    seen.clear()
    lst.Select(2)
    assert seen == [], "the same row again: nothing new"
    lst.Focus(1)
    assert ("focus", 1) in seen

    lst.DeleteItem(0)
    assert lst.GetItemText(0) == "Eva" and lst.GetItemCount() == 2
    lst.DeleteAllItems()
    assert lst.GetItemCount() == 0 and lst.GetFirstSelected() == -1
    lst.DeleteAllColumns()
    assert lst.GetColumnCount() == 0


class Virtual(ReportList):
    def __init__(self, parent):
        super().__init__(parent, style=wx.LC_REPORT | wx.LC_VIRTUAL | wx.LC_SINGLE_SEL)
        self.InsertColumn(0, "Předmět")
        self.items = []

    def OnGetItemText(self, item, column):
        return self.items[item]


def test_virtual_list_keeps_selection_when_the_count_changes(frame):
    lst = Virtual(frame)
    lst.items = [f"Zpráva {i}" for i in range(100)]
    lst.SetItemCount(100)
    assert lst.GetItemCount() == 100 and lst.GetItemText(42) == "Zpráva 42"
    lst.Select(5)
    seen = recorder(lst, ("sel", wx.EVT_LIST_ITEM_SELECTED))
    lst.items = [f"Zpráva {i}" for i in range(120)]
    lst.SetItemCount(120)
    assert lst.GetFirstSelected() == 5, "selection kept"
    assert seen == [], "kept silently (wx.ListCtrl sends nothing when the count changes)"
    lst.SetItemCount(3)
    assert lst.GetFirstSelected() == -1
    lst.RefreshItem(1)  # no error


def test_one_context_menu_per_right_click(frame):
    lst = ReportList(frame, style=wx.LC_REPORT)
    lst.InsertColumn(0, "A")
    lst.InsertItem(0, "x")
    shown = []
    lst.Bind(wx.EVT_CONTEXT_MENU, lambda e: shown.append(1))
    lst._on_item_context_menu(None)
    lst._on_item_context_menu(None)
    assert shown == [1]


def test_folder_tree_api(frame):
    tree = FolderTree(frame, style=wx.TR_DEFAULT_STYLE | wx.TR_HIDE_ROOT)
    root = tree.AddRoot("Kořen")
    acct = tree.AppendItem(root, "jan@x.cz")
    tree.SetItemData(acct, {"account_id": "a", "role": "inbox"})
    inbox = tree.AppendItem(acct, "Doručená pošta")
    sent = tree.AppendItem(acct, "Odeslaná pošta")
    archive = tree.AppendItem(inbox, "Archiv")
    tree.SetItemData(archive, {"remote_name": "INBOX.Archiv"})

    assert tree.GetItemText(acct) == "jan@x.cz" and tree.GetItemData(acct)["role"] == "inbox"
    assert tree.ItemHasChildren(acct) and not tree.ItemHasChildren(sent)
    assert tree.GetItemParent(archive) is inbox and tree.GetItemParent(acct) is root
    child, cookie = tree.GetFirstChild(acct)
    names = []
    while child.IsOk():
        names.append(tree.GetItemText(child))
        child, cookie = tree.GetNextChild(acct, cookie)
    assert names == ["Doručená pošta", "Odeslaná pošta"]
    assert tree.GetNextSibling(inbox) is sent and not tree.GetNextSibling(sent).IsOk()
    assert tree.GetChildrenCount(acct) == 3

    assert not tree.GetSelection().IsOk()
    seen = recorder(tree, ("changed", wx.EVT_TREE_SEL_CHANGED))
    tree.SelectItem(archive)
    assert tree.GetSelection() is archive
    assert seen == [("changed", archive)], "SelectItem sends SEL_CHANGED, as wx.TreeCtrl does"
    assert tree.IsExpanded(inbox), "the parents of the selected folder are expanded"
    tree.SelectItem(archive)
    assert len(seen) == 1

    # A selected leaf that gets its first child (wxGTK: re-added as a container)
    # keeps the selection and sends no event.
    sub = tree.AppendItem(archive, "2026")
    assert tree.ItemHasChildren(archive) and tree.GetItemParent(sub) is archive
    assert tree.GetSelection() is archive and len(seen) == 1
    tree.Delete(sub)

    tree.Delete(archive)
    assert not tree.ItemHasChildren(inbox)
    tree.DeleteChildren(root)
    first, _ = tree.GetFirstChild(root)
    assert not first.IsOk()


def _key(tree, code):
    evt = wx.KeyEvent(wx.wxEVT_KEY_DOWN)
    evt.SetKeyCode(code)
    evt.SetEventObject(tree)
    tree._on_key_down(evt)


def test_folder_tree_left_right_collapse_expand_and_move(frame):
    """Left / Right as in wx.TreeCtrl on Windows; GtkTreeView ignores them,
    so an account could not be collapsed with the arrow keys (Fedora 43)."""
    frame.GetParent().Show()
    tree = FolderTree(frame, style=wx.TR_DEFAULT_STYLE | wx.TR_HIDE_ROOT)
    root = tree.AddRoot("")
    acct = tree.AppendItem(root, "jan@x.cz")
    inbox = tree.AppendItem(acct, "Doručená pošta")
    tree.AppendItem(acct, "Odeslaná pošta")
    tree.Expand(acct)
    seen = recorder(tree, ("changed", wx.EVT_TREE_SEL_CHANGED))
    tree.SelectItem(inbox)
    _key(tree, wx.WXK_LEFT)                      # leaf: to the parent
    assert tree.GetSelection() is acct and seen[-1] == ("changed", acct)
    _key(tree, wx.WXK_LEFT)                      # expanded: collapse
    assert not tree.IsExpanded(acct) and tree.GetSelection() is acct
    _key(tree, wx.WXK_LEFT)                      # collapsed top level: nothing
    assert not tree.IsExpanded(acct) and tree.GetSelection() is acct
    _key(tree, wx.WXK_RIGHT)                     # collapsed: expand
    assert tree.IsExpanded(acct) and tree.GetSelection() is acct
    _key(tree, wx.WXK_RIGHT)                     # expanded: first child
    assert tree.GetSelection() is inbox and seen[-1] == ("changed", inbox)
    _key(tree, wx.WXK_RIGHT)                     # leaf: nothing
    assert tree.GetSelection() is inbox


def test_folder_tree_grandchild_of_a_former_leaf(frame):
    """INBOX -> Archiv -> 2026 built top-down: wxGTK crashed (SIGSEGV) on the
    third level, because a re-added item lost its children in the view."""
    tree = FolderTree(frame, style=wx.TR_DEFAULT_STYLE | wx.TR_HIDE_ROOT)
    root = tree.AddRoot("")
    acct = tree.AppendItem(root, "jan@x.cz")
    inbox = tree.AppendItem(acct, "Doručená pošta")
    archive = tree.AppendItem(inbox, "Archiv")
    year = tree.AppendItem(archive, "2026")
    tree.AppendItem(archive, "2025")
    assert tree.GetChildrenCount(acct) == 4
    tree.SelectItem(year)
    assert tree.GetSelection() is year
    tree.SetItemText(year, "Rok 2026")
    tree.Delete(archive)
    assert tree.GetChildrenCount(acct) == 1 and not tree.ItemHasChildren(inbox)


def test_linux_names_match_what_windows_screen_readers_read(wx_app):
    """label_for (used for AT-SPI on GTK) gives the name MSAA gives on Windows."""
    import json
    import sys
    from unittest.mock import MagicMock

    from easymail.ui.account_wizard import AddAccountDialog
    from easymail.ui.main_window import EasyMailMainWindow

    dlg = AddAccountDialog(None, core=None)
    try:
        dlg.choice_provider.SetSelection(3)
        dlg._on_provider_chosen(None)
        fields = [dlg.txt_email, dlg.txt_pwd, dlg.choice_protocol, dlg.txt_imap_host, dlg.spin_imap_port,
                  dlg.choice_imap_tls, dlg.txt_smtp_host, dlg.spin_smtp_port, dlg.choice_smtp_tls, dlg.txt_username]
        names = [ac.label_for(c) for c in fields]
        assert names[0] == "E-mailová adresa (*):" and names[3] == "Adresa příchozího serveru (IMAP):"
        dlg.choice_protocol.SetSelection(1)
        dlg._on_protocol_changed()
        assert ac.label_for(dlg.txt_imap_host) == "Adresa příchozího serveru (POP3):", "labels changed at run time"
        if sys.platform == "win32":
            from msaa import accessible_name

            dlg.Show()
            assert [ac.label_for(c) for c in fields] == [accessible_name(c) for c in fields]
    finally:
        dlg.Destroy()

    core = MagicMock()
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.list_folders.return_value = json.dumps([])
    core.list_accounts.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    try:
        assert ac.label_for(w.txt_search) == "Hledat ve zprávách:"
        assert ac.label_for(w.txt_preview) == "Text zprávy:"
        w.set_message_list_name("Projekty & smlouvy")
        assert ac.label_for(w.list_messages) == "Projekty & smlouvy"
        assert ac.label_for(w.tree_folders) in ("Strom účtů a složek", "")  # wx.TreeCtrl has no label before it
        labelled = ac._labelled_descendants(w)
        assert w.txt_search in labelled and w.txt_preview in labelled
        if ac.use_dataview():  # the controls GTK uses
            assert w.list_messages in labelled and w.tree_folders in labelled
    finally:
        w.Destroy()


def test_gtk_filter_passes_every_event_on(frame):
    evt = wx.CommandEvent(wx.wxEVT_BUTTON)
    assert ac.gtk_accessibility_filter(evt) == -1
    if wx.Platform != "__WXGTK__":
        assert ac.apply_gtk_labels(frame) == 0


def test_accessible_name_is_a_no_op_off_gtk(frame):
    lst = ReportList(frame, style=wx.LC_REPORT)
    lst.SetName("Seznam zpráv")
    assert lst.GetName() == "Seznam zpráv"
    if wx.Platform != "__WXGTK__":
        assert ac.set_accessible_name(lst, "x") is False


_HEADERS_CHECK = r"""
import ctypes, json, sys
import wx
import easymail.ui.a11y_controls as ac

if sys.argv[1] == "off":
    ac.headers_out_of_tab_order = lambda window: False
gtk = ctypes.CDLL("libgtk-3.so.0")
p = ctypes.c_void_p
gtk.gtk_tree_view_get_column.restype = p
gtk.gtk_tree_view_get_column.argtypes = [p, ctypes.c_int]
gtk.gtk_tree_view_column_get_button.restype = p
gtk.gtk_tree_view_column_get_button.argtypes = [p]
gtk.gtk_widget_get_can_focus.argtypes = [p]


def focusable(ctrl):
    # Whether GTK can focus each column header button, i.e. Tab stops there.
    view = ac._atk().tree_view(ctrl)
    out = []
    for n in range(ctrl.GetColumnCount()):
        button = gtk.gtk_tree_view_column_get_button(gtk.gtk_tree_view_get_column(view, n))
        out.append(bool(button and gtk.gtk_widget_get_can_focus(button)))
    return out


app = wx.App()
frame = wx.Frame(None)
panel = wx.Panel(frame)
lst = ac.ReportList(panel, style=wx.LC_REPORT)
lst.InsertColumn(0, "")  # the status column has an empty header
lst.InsertColumn(1, "Předmět")
other = wx.TextCtrl(panel)
frame.Show()
# GTK realizes the window in the event loop; then wx's idle processing runs
# wxDataViewColumn::OnInternalIdle, which makes the headers clickable.
wx.SafeYield(frame)
result = {"shown": focusable(lst)}
# Columns chosen again (Zobrazit > Sloupce) while the window is shown.
lst.DeleteAllColumns()
for n, title in enumerate(["Od", "Předmět", "Datum"]):
    lst.InsertColumn(n, title)
wx.SafeYield(frame)
result["new_columns"] = focusable(lst)
other.SetFocus()
lst.SetFocus()
wx.SafeYield(frame)
result["focused"] = focusable(lst)
result["titles"] = [lst.GetColumn(n).GetText() for n in range(lst.GetColumnCount())]
frame.Destroy()
print(json.dumps(result))
"""


def _headers_check(mode):
    """Runs in its own process: the event loop loads GTK's AT-SPI bridge when
    a screen reader runs, which would slow the GUI timing tests after it."""
    import json
    import os
    import subprocess
    import sys
    src = os.path.join(os.path.dirname(__file__), "..", "..", "python")
    env = dict(os.environ, PYTHONPATH=os.path.abspath(src) + os.pathsep + os.environ.get("PYTHONPATH", ""))
    done = subprocess.run([sys.executable, "-c", _HEADERS_CHECK, mode], env=env, capture_output=True,
                          text=True, timeout=60)
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout.strip().splitlines()[-1])


@pytest.mark.skipif(wx.Platform != "__WXGTK__", reason="GtkTreeView column headers (Linux)")
def test_tab_does_not_stop_on_column_headers():
    result = _headers_check("on")
    assert result["shown"] == [False, False]
    assert result["new_columns"] == [False, False, False]
    assert result["focused"] == [False, False, False]
    # The headers are still there for screen readers (read with the cells).
    assert result["titles"] == ["Od", "Předmět", "Datum"]


@pytest.mark.skipif(wx.Platform != "__WXGTK__", reason="GtkTreeView column headers (Linux)")
def test_column_header_check_sees_wxgtk_tab_stops():
    """The check above would notice the bug: without the fix wxGTK's headers
    are Tab stops once the window is shown."""
    result = _headers_check("off")
    assert result["shown"] == [True, True]
