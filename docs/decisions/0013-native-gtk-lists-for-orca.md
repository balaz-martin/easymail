# 0013 — Native GTK lists and trees on Linux (Orca)

* Status: accepted, 2026-11-28 (found in the owner's first test on Fedora 43)
* Specification: §11 (NVDA, JAWS, Narrator, Orca; every control with name,
  role, value, state), §348 ("use standard OS accessibility APIs and
  wxWidgets support; Linux with Orca through AT-SPI2")

## Problem

On wxGTK, `wx.ListCtrl` and `wx.TreeCtrl` are wx's *generic* controls: wx
draws them on a plain GTK widget that exposes no ATK/AT-SPI information. With
Orca the folder tree and the message list were two empty spots (focus
arrives, nothing is read). The account table, contacts, rules and the
shortcut manager had the same problem. In addition, the main window had no
root panel, so Tab skipped these controls entirely on GTK.

wx's `SetName()` does not reach ATK either, and wxGTK sets no label relation
between a text label and the field after it, so Orca had to guess the names
of edit fields, choices and spin controls.

## Decision

1. **DataView on GTK.** `easymail.ui.a11y_controls` provides `ReportList`
   (for wx.ListCtrl, normal and virtual) and `FolderTree` (for wx.TreeCtrl)
   on `wx.dataview.DataViewCtrl`, which is a native GtkTreeView on GTK
   (table / tree role, rows, cells, column headers, expanded state, selection
   for AT-SPI). They implement the part of the wx.ListCtrl / wx.TreeCtrl API
   EasyMail uses, including the `EVT_LIST_ITEM_*` / `EVT_TREE_*` events and
   the events wx sends when code selects an item. On Windows the native
   Win32 controls stay (MSAA/UIA, NVDA). `EASYMAIL_DATAVIEW=1` / `0` forces
   one implementation.
2. **Accessible names through ATK on GTK.** The name a control gets follows
   the Windows rule (the text label created just before it, `label_for`);
   lists and trees use the name EasyMail gives them (e.g. the open folder).
   `wx.App.FilterEvent` (GTK only) sets the names when a window is shown and
   again when a control gets the focus (labels can change at run time). The
   ATK calls go through ctypes (`libgtk-3`, `libatk-1.0`) and
   `wx.Window.GetGtkWidget()`; when they are not available nothing breaks,
   only the names are missing.
3. **Root panel** in the main window: wx's keyboard navigation runs on every
   platform; Tab order: folders, search, message list, message text.
4. **Column headers are no Tab stops** (added 2026-11-29, found by the
   owner with Orca). wxGTK makes every column header a clickable GtkButton,
   and GTK then moves Tab from the rows through each header (Orca:
   "záhlaví sloupce", the status column without a name) before the next
   control. `ReportList` makes its headers not clickable
   (`gtk_tree_view_set_headers_clickable`) after a column is added, on
   `EVT_IDLE` (wxDataViewColumn::OnInternalIdle makes a header clickable
   again once the view is realized) and when the list gets the focus.
   EasyMail does nothing on a header click; the headers stay in the AT-SPI
   table, so Orca still reads them with the cells. Windows ListCtrl headers
   are no Tab stops either.

## Verification

* `tests/python/test_a11y_controls.py`: the API and events of both controls
  (on every platform, DataViewCtrl exists everywhere); Linux names equal the
  MSAA names on Windows.
* `scripts/check.ps1` runs the whole UI suite a second time with
  `EASYMAIL_DATAVIEW=1` (the Linux controls on Windows).
* Performance with DataView, 100,000 messages (Windows, generic DataView):
  row change p95 13 ms, folder shown 18.7 ms.
* Column headers: `test_tab_does_not_stop_on_column_headers` (in its own
  process: the event loop loads GTK's AT-SPI bridge when a screen reader
  runs, which would slow the GUI timing tests) and a control test that sees
  the Tab stops without the fix; in the running app over AT-SPI no header
  of the message list is focusable.
* Not verified automatically: what Orca says on GTK. That is the manual test
  in `docs/linux-test-protocol.md`, part I.

## Update 2026-11-29: after the first test on Fedora 43 with Orca

Fedora 43 (MATE, X11), wxPython 4.2.4 / wxWidgets 3.2.8 from Fedora, Orca
49.7 ([run record](../test-runs/2026-11-fedora43.md)): the folder tree, the
message list and the tables are read; the project owner checked keyboard and
Orca. Changed during the test:

* Names are set only when they differ: `atk_object_set_name` sends a
  name-changed event that Orca may read again.
* A field is tied to its text label with the ATK relations LABELLED_BY /
  LABEL_FOR (what `gtk_label_set_mnemonic_widget` does), not only by name;
  wrong label relations wxGTK adds to check boxes and buttons are removed,
  so Orca does not read a neighbour's label.
* Dialogs set their initial focus where wx reports it.
* Folder tree: Left collapses a folder or moves to its parent, Right expands
  it or moves to the first subfolder, as wx.TreeCtrl on Windows (GtkTreeView
  does not do this itself).
* A folder that gets its first subfolder is inserted again with its children
  (wxGTK otherwise stopped on an assertion).
* Known: started from the source tree, Orca names the application
  "__main__.py"; installed from the RPM (ADR 0014) it is "easymail".
  `Atk-CRITICAL: atk_table_ref_at: assertion 'row >= 0'` can appear on the
  terminal (a table cell asked for without a current row); it does not affect
  Orca, the message stays to be looked into.
* The whole Linux test protocol passed with Orca (project owner,
  2026-11-29). Tab also stopped on a table's column headers: first accepted,
  then fixed on the owner's request (Decision, item 4).

## Consequences

* New list or tree controls use `report_list_class()` / `folder_tree_class()`,
  never `wx.ListCtrl` / `wx.TreeCtrl` directly.
* A large folder replaces the whole GTK model when the row count changes
  (sync batches); measured fine on Windows, to be watched on Linux.
