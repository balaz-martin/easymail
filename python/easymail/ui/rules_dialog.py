"""Rules and message filters dialog per specification sections 4.1, 14, 26.5."""

import json
from typing import Any, Dict, List, Optional
import wx


class MessageRulesDialog(wx.Dialog):
    """Accessible Message Rules and Filters configuration dialog."""

    def __init__(self, parent: wx.Window, core: Optional[Any] = None):
        super().__init__(
            parent,
            title="Pravidla a filtry zpráv",
            size=(700, 480),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.core = core
        self.rules: List[Dict[str, Any]] = []

        self.SetName("Pravidla a filtry zpráv")
        self._init_ui()
        self._load_rules()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl = wx.StaticText(panel, label="Aktivní pravidla pro automatické zpracování pošty:")
        sizer.Add(lbl, 0, wx.ALL, 10)

        self.list_rules = wx.ListCtrl(
            panel,
            style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self.list_rules.SetName("Seznam pravidel pro poštu")
        self.list_rules.InsertColumn(0, "Pořadí", width=60)
        self.list_rules.InsertColumn(1, "Podmínka", width=260)
        self.list_rules.InsertColumn(2, "Akce", width=220)
        self.list_rules.InsertColumn(3, "Aktivní", width=80)
        sizer.Add(self.list_rules, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_add = wx.Button(panel, label="Nové pravidlo...")
        self.btn_add.SetName("Vytvořit nové pravidlo")
        self.btn_add.Bind(wx.EVT_BUTTON, self.on_add_rule)
        btn_sizer.Add(self.btn_add, 0, wx.RIGHT, 6)

        self.btn_delete = wx.Button(panel, label="Smazat pravidlo")
        self.btn_delete.SetName("Smazat vybrané pravidlo")
        self.btn_delete.Bind(wx.EVT_BUTTON, self.on_delete_rule)
        btn_sizer.Add(self.btn_delete, 0, wx.RIGHT, 10)

        btn_sizer.AddStretchSpacer(1)

        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít správce pravidel")
        btn_sizer.Add(self.btn_close, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)

    def _load_rules(self) -> None:
        self.rules = []
        if self.core:
            try:
                res = self.core.query("rule.list", json.dumps({}))
                self.rules = json.loads(res) if isinstance(res, str) else res
            except Exception:
                pass
        self._populate_list()

    def _populate_list(self) -> None:
        self.list_rules.DeleteAllItems()
        for idx, r in enumerate(self.rules):
            index = self.list_rules.InsertItem(idx, str(r.get("execution_order", idx + 1)))
            self.list_rules.SetItem(index, 1, r.get("conditions", ""))
            self.list_rules.SetItem(index, 2, r.get("actions", ""))
            self.list_rules.SetItem(index, 3, "Ano" if r.get("is_enabled", True) else "Ne")

        if self.rules:
            self.list_rules.Select(0)
            self.list_rules.Focus(0)

    def on_add_rule(self, _event: wx.CommandEvent) -> None:
        cond_dlg = wx.TextEntryDialog(self, "Zadejte podmínku pravidla (např. 'Od obsahuje banka'):", "Nové pravidlo")
        try:
            if cond_dlg.ShowModal() == wx.ID_OK:
                cond = cond_dlg.GetValue().strip()
                if not cond:
                    return

                action_dlg = wx.TextEntryDialog(self, "Zadejte akci pravidla (např. 'Přesunout do Složky Finance'):", "Akce pravidla")
                try:
                    if action_dlg.ShowModal() == wx.ID_OK:
                        act = action_dlg.GetValue().strip()
                        new_r = {
                            "id": f"r-{len(self.rules) + 1}",
                            "conditions": cond,
                            "actions": act,
                            "execution_order": len(self.rules) + 1,
                            "is_enabled": True,
                        }
                        if self.core:
                            try:
                                self.core.execute("rule.create", json.dumps(new_r))
                            except Exception:
                                pass
                        self.rules.append(new_r)
                        self._populate_list()
                finally:
                    action_dlg.Destroy()
        finally:
            cond_dlg.Destroy()

    def on_delete_rule(self, _event: wx.CommandEvent) -> None:
        idx = self.list_rules.GetFirstSelected()
        if idx != wx.NOT_FOUND and idx < len(self.rules):
            r = self.rules.pop(idx)
            if self.core:
                try:
                    self.core.execute("rule.delete", json.dumps({"id": r.get("id")}))
                except Exception:
                    pass
            self._populate_list()
