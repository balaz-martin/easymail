"""Shortcut manager dialog per specification section 27.3.

Controls order (§27.3):
1. Search actions or shortcuts.
2. Safe single-letter shortcut mode.
3. Table: Action, Category/scope, Current shortcut, State, Default.
4. Change shortcut.
5. Enable/disable.
6. Restore selected default.
7. Restore all defaults.
8. Save and close / Cancel.
"""

from typing import List, Optional
import wx

from easymail.actions.registry import Action, ActionRegistry, get_default_registry


class ShortcutManagerDialog(wx.Dialog):
    """Accessible keyboard shortcut manager dialog."""

    def __init__(self, parent: wx.Window, registry: Optional[ActionRegistry] = None):
        super().__init__(
            parent,
            title="Správce klávesových zkratek",
            size=(800, 560),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.registry = registry or get_default_registry()
        self.actions: List[Action] = list(self.registry.all_actions())

        self.SetName("Správce klávesových zkratek")
        self._init_ui()
        self._populate_table()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        # 1. Search actions or shortcuts
        search_sizer = wx.BoxSizer(wx.HORIZONTAL)
        lbl_search = wx.StaticText(panel, label="Hledat akci nebo zkratku:")
        self.txt_search = wx.TextCtrl(panel)
        self.txt_search.SetName("Pole pro hledání akce nebo zkratky")
        self.txt_search.Bind(wx.EVT_TEXT, self.on_search_changed)
        search_sizer.Add(lbl_search, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, 6)
        search_sizer.Add(self.txt_search, 1, wx.EXPAND)
        sizer.Add(search_sizer, 0, wx.EXPAND | wx.ALL, 10)

        # 2. Safe single-letter shortcut mode (§27.3)
        self.chk_safe_mode = wx.CheckBox(
            panel,
            label="Bezpečný režim klávesových zkratek (jednopísmenné zkratky zakázány)",
        )
        self.chk_safe_mode.SetName("Bezpečný režim klávesových zkratek")
        self.chk_safe_mode.SetValue(True)
        sizer.Add(self.chk_safe_mode, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 3. Table
        self.list_table = wx.ListCtrl(
            panel,
            style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self.list_table.SetName("Tabulka klávesových zkratek")
        self.list_table.InsertColumn(0, "Akce", width=250)
        self.list_table.InsertColumn(1, "Rozsah (oblast)", width=120)
        self.list_table.InsertColumn(2, "Aktuální zkratka", width=140)
        self.list_table.InsertColumn(3, "Stav", width=90)
        self.list_table.InsertColumn(4, "Výchozí", width=120)
        self.list_table.Bind(wx.EVT_LIST_ITEM_SELECTED, self.on_item_selected)
        sizer.Add(self.list_table, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 4 - 7. Controls buttons
        btn_tools_sizer = wx.BoxSizer(wx.HORIZONTAL)

        self.btn_change = wx.Button(panel, label="Změnit zkratku...")
        self.btn_change.SetName("Změnit klávesovou zkratku vybrané akce")
        self.btn_change.Bind(wx.EVT_BUTTON, self.on_change_shortcut)
        self.btn_change.Disable()
        btn_tools_sizer.Add(self.btn_change, 0, wx.RIGHT, 6)

        self.btn_toggle = wx.Button(panel, label="Povolit / Zakázat")
        self.btn_toggle.SetName("Přepnout aktivní stav zkratky")
        self.btn_toggle.Bind(wx.EVT_BUTTON, self.on_toggle_enabled)
        self.btn_toggle.Disable()
        btn_tools_sizer.Add(self.btn_toggle, 0, wx.RIGHT, 6)

        self.btn_restore_sel = wx.Button(panel, label="Obnovit výchozí vybrané")
        self.btn_restore_sel.SetName("Obnovit výchozí zkratku vybrané akce")
        self.btn_restore_sel.Bind(wx.EVT_BUTTON, self.on_restore_selected)
        self.btn_restore_sel.Disable()
        btn_tools_sizer.Add(self.btn_restore_sel, 0, wx.RIGHT, 6)

        self.btn_restore_all = wx.Button(panel, label="Obnovit všechny výchozí")
        self.btn_restore_all.SetName("Obnovit všechny výchozí zkratky")
        self.btn_restore_all.Bind(wx.EVT_BUTTON, self.on_restore_all)
        btn_tools_sizer.Add(self.btn_restore_all, 0)

        sizer.Add(btn_tools_sizer, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 8. Save and close / Cancel
        bottom_sizer = wx.BoxSizer(wx.HORIZONTAL)
        bottom_sizer.AddStretchSpacer(1)

        self.btn_save = wx.Button(panel, wx.ID_OK, label="Uložit a zavřít")
        self.btn_save.SetName("Uložit změny zkratek a zavřít")
        self.btn_save.SetDefault()
        bottom_sizer.Add(self.btn_save, 0, wx.RIGHT, 6)

        self.btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit změny")
        bottom_sizer.Add(self.btn_cancel, 0)

        sizer.Add(bottom_sizer, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)

    def _populate_table(self) -> None:
        self.list_table.DeleteAllItems()
        for idx, act in enumerate(self.actions):
            index = self.list_table.InsertItem(idx, act.name_cs)
            self.list_table.SetItem(index, 1, str(act.scope.value))
            self.list_table.SetItem(index, 2, act.current_shortcut or "-")
            self.list_table.SetItem(index, 3, "Povoleno" if act.is_enabled else "Zakázáno")
            self.list_table.SetItem(index, 4, act.default_shortcut or "-")

        if self.actions:
            self.list_table.Select(0)
            self.list_table.Focus(0)

    def on_search_changed(self, _event: wx.CommandEvent) -> None:
        term = self.txt_search.GetValue().lower().strip()
        all_acts = self.registry.all_actions()
        if not term:
            self.actions = list(all_acts)
        else:
            self.actions = [
                a for a in all_acts
                if term in a.name_cs.lower()
                or term in (a.current_shortcut or "").lower()
                or term in a.action_id.lower()
            ]
        self._populate_table()

    def on_item_selected(self, _event: wx.ListEvent) -> None:
        has_sel = self.list_table.GetFirstSelected() != wx.NOT_FOUND
        self.btn_change.Enable(has_sel)
        self.btn_toggle.Enable(has_sel)
        self.btn_restore_sel.Enable(has_sel)

    def on_change_shortcut(self, _event: wx.CommandEvent) -> None:
        idx = self.list_table.GetFirstSelected()
        if idx != wx.NOT_FOUND and idx < len(self.actions):
            act = self.actions[idx]
            dlg = wx.TextEntryDialog(
                self,
                f"Zadejte novou klávesovou zkratku pro '{act.name_cs}':",
                "Změna klávesové zkratky",
                value=act.current_shortcut or "",
            )
            try:
                if dlg.ShowModal() == wx.ID_OK:
                    val = dlg.GetValue().strip()
                    act.current_shortcut = val if val else None
                    self._populate_table()
            finally:
                dlg.Destroy()

    def on_toggle_enabled(self, _event: wx.CommandEvent) -> None:
        idx = self.list_table.GetFirstSelected()
        if idx != wx.NOT_FOUND and idx < len(self.actions):
            act = self.actions[idx]
            act.is_enabled = not act.is_enabled
            self._populate_table()

    def on_restore_selected(self, _event: wx.CommandEvent) -> None:
        idx = self.list_table.GetFirstSelected()
        if idx != wx.NOT_FOUND and idx < len(self.actions):
            act = self.actions[idx]
            act.current_shortcut = act.default_shortcut
            self._populate_table()

    def on_restore_all(self, _event: wx.CommandEvent) -> None:
        for act in self.actions:
            act.current_shortcut = act.default_shortcut
            act.is_enabled = True
        self._populate_table()
