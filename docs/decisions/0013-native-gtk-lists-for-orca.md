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

## Verification

* `tests/python/test_a11y_controls.py`: the API and events of both controls
  (on every platform, DataViewCtrl exists everywhere); Linux names equal the
  MSAA names on Windows.
* `scripts/check.ps1` runs the whole UI suite a second time with
  `EASYMAIL_DATAVIEW=1` (the Linux controls on Windows).
* Performance with DataView, 100,000 messages (Windows, generic DataView):
  row change p95 13 ms, folder shown 18.7 ms.
* Not verified automatically: what Orca says on GTK. That is the manual test
  in `docs/linux-test-protocol.md`, part I.

## Consequences

* New list or tree controls use `report_list_class()` / `folder_tree_class()`,
  never `wx.ListCtrl` / `wx.TreeCtrl` directly.
* A large folder replaces the whole GTK model when the row count changes
  (sync batches); measured fine on Windows, to be watched on Linux.
