"""Message rules dialog per specification sections 4.1, 14 and 26.5.

A rule: conditions (all must match) on sender, recipients or subject, one
action (mark read, add star, move to a server folder), an account and a
position. Rules run on new mail arriving in the inbox during an incremental
sync, or on the cached inbox when the user chooses "Použít nyní". Deleting or
forwarding by rule is not offered. Everything is stored in the encrypted
database by the core.
"""

import json
import threading
from typing import Any, Callable, Dict, List, Optional
import wx

from easymail.ui.a11y_controls import report_list_class

from easymail.ui.move_dialog import MoveMessageDialog, folder_label

FIELDS = [("from", "Odesílatel"), ("to", "Příjemce"), ("subject", "Předmět")]
OPS = [("contains", "obsahuje"), ("equals", "je přesně"), ("ends_with", "končí na")]
ACTIONS = [("mark_read", "Označit jako přečtenou"), ("star", "Přidat hvězdičku"), ("move", "Přesunout do složky")]


class CoreCallFailed(Exception):
    """A core call failed; `code` names why (no message text)."""

    def __init__(self, code: str):
        super().__init__(code)
        self.code = code


def core_call(fn: Callable[..., Any], *args: Any) -> Any:
    """Call the core and turn every failure into `CoreCallFailed`, including a
    panic of the Rust core: PyO3 raises that as `PanicException`, which derives
    from BaseException and slips past `except Exception`."""
    try:
        return fn(*args)
    except (KeyboardInterrupt, SystemExit):
        raise
    except BaseException as e:  # noqa: BLE001 - see docstring
        raise CoreCallFailed(str(getattr(e, "code", "") or getattr(e, "message_key", "") or type(e).__name__)) from e


def _position(keys: List[str], value: Any) -> int:
    """Index of a stored value in a choice; unknown values (a rule written by
    another version) select the first entry instead of failing."""
    return keys.index(value) if value in keys else 0


def describe_conditions(rule: Dict[str, Any]) -> str:
    f, o = dict(FIELDS), dict(OPS)
    return " a ".join(f"{f.get(c.get('field'), c.get('field'))} {o.get(c.get('op'), c.get('op'))} „{c.get('value', '')}“"
                      for c in rule.get("conditions") or [] if isinstance(c, dict))


def describe_action(rule: Dict[str, Any], folders: Optional[Dict[str, str]] = None) -> str:
    action = rule.get("action") or {}
    if action.get("type") == "move":
        folder = str(action.get("folder") or "")
        return f"Přesunout do složky {(folders or {}).get(folder, folder)}"
    return dict(ACTIONS).get(str(action.get("type")), str(action.get("type")))


class RuleEditDialog(wx.Dialog):
    """Create or edit one rule (one condition; more can be added by repeating)."""

    def __init__(self, parent: Optional[wx.Window], accounts: List[Dict[str, Any]], folders_of,
                 rule: Optional[Dict[str, Any]] = None):
        super().__init__(parent, title="Upravit pravidlo" if rule else "Nové pravidlo", size=(560, 440))
        self.SetName("Úprava pravidla")
        self.accounts = accounts
        self.folders_of = folders_of
        self.rule = dict(rule or {})
        self.result: Optional[Dict[str, Any]] = None
        panel = wx.Panel(self)
        grid = wx.FlexGridSizer(cols=2, vgap=6, hgap=10)
        grid.AddGrowableCol(1, 1)

        def add(label: str, ctrl: wx.Window) -> wx.Window:
            grid.Add(wx.StaticText(panel, label=label), 0, wx.ALIGN_CENTER_VERTICAL)
            grid.Add(ctrl, 1, wx.EXPAND)
            ctrl.SetName(label.rstrip(":"))
            return ctrl

        self.txt_name = add("Název pravidla:", wx.TextCtrl(panel, value=str(self.rule.get("name") or "")))
        self.choice_account = add("Účet:", wx.Choice(panel, choices=[str(a.get("email_address")) for a in accounts]))
        conditions = [c for c in (self.rule.get("conditions") or []) if isinstance(c, dict)]
        cond = (conditions or [{"field": "from", "op": "contains", "value": ""}])[0]
        self.choice_field = add("Když:", wx.Choice(panel, choices=[t for _k, t in FIELDS]))
        self.choice_op = add("Podmínka:", wx.Choice(panel, choices=[t for _k, t in OPS]))
        self.txt_value = add("Hodnota:", wx.TextCtrl(panel, value=str(cond.get("value") or "")))
        self.choice_action = add("Akce:", wx.Choice(panel, choices=[t for _k, t in ACTIONS]))
        self.choice_folder = add("Cílová složka:", wx.Choice(panel))
        self.folders: List[Dict[str, Any]] = []

        acct_ids = [str(a.get("id")) for a in accounts]
        if accounts:
            self.choice_account.SetSelection(_position(acct_ids, self.rule.get("account_id")))
        self.choice_field.SetSelection(_position([k for k, _ in FIELDS], cond.get("field")))
        self.choice_op.SetSelection(_position([k for k, _ in OPS], cond.get("op")))
        action = self.rule.get("action") if isinstance(self.rule.get("action"), dict) else {"type": "mark_read"}
        self.choice_action.SetSelection(_position([k for k, _ in ACTIONS], action.get("type")))
        self._load_folders(select=action.get("folder"))
        self.choice_account.Bind(wx.EVT_CHOICE, lambda _e: self._load_folders())
        self.choice_action.Bind(wx.EVT_CHOICE, lambda _e: self._update_folder_state())

        sizer = wx.BoxSizer(wx.VERTICAL)
        sizer.Add(grid, 1, wx.EXPAND | wx.ALL, 10)
        note = wx.StaticText(panel, label="Pravidlo se použije na nové zprávy v Doručené poště. Na již stažené "
                                          "zprávy ho použijete tlačítkem Použít nyní.")
        note.Wrap(520)
        sizer.Add(note, 0, wx.LEFT | wx.RIGHT, 10)
        buttons = wx.StdDialogButtonSizer()
        ok = wx.Button(panel, wx.ID_OK, label="Uložit")
        ok.Bind(wx.EVT_BUTTON, self.on_ok)
        buttons.AddButton(ok)
        buttons.AddButton(wx.Button(panel, wx.ID_CANCEL, label="Zrušit"))
        buttons.Realize()
        sizer.Add(buttons, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        self.lbl_error = wx.StaticText(panel, label="")
        sizer.Add(self.lbl_error, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        self.txt_name.SetFocus()

    def _account(self) -> Optional[Dict[str, Any]]:
        sel = self.choice_account.GetSelection()
        return self.accounts[sel] if 0 <= sel < len(self.accounts) else None

    def _load_folders(self, select: Optional[str] = None) -> None:
        acct = self._account()
        self.folders = [f for f in (self.folders_of(str(acct.get("id"))) if acct else [])
                        if str(f.get("remote_name")).upper() != "INBOX"]
        self.choice_folder.Set([folder_label(f) for f in self.folders])
        names = [f.get("remote_name") for f in self.folders]
        if self.folders:
            self.choice_folder.SetSelection(names.index(select) if select in names else 0)
        self._update_folder_state()

    def _update_folder_state(self) -> None:
        is_move = ACTIONS[self.choice_action.GetSelection()][0] == "move"
        self.choice_folder.Enable(is_move and bool(self.folders))

    def collect(self) -> Optional[Dict[str, Any]]:
        value = self.txt_value.GetValue().strip()
        if not value:
            self.lbl_error.SetLabel("Zadejte hodnotu podmínky.")
            self.txt_value.SetFocus()
            return None
        acct = self._account()
        if not acct:
            self.lbl_error.SetLabel("Nejdříve přidejte e-mailový účet.")
            return None
        action_type = ACTIONS[self.choice_action.GetSelection()][0]
        action: Dict[str, Any] = {"type": action_type}
        if action_type == "move":
            sel = self.choice_folder.GetSelection()
            if sel == wx.NOT_FOUND or not self.folders:
                self.lbl_error.SetLabel("Pro přesun vyberte cílovou složku (spusťte synchronizaci, pokud žádná není).")
                return None
            action["folder"] = self.folders[sel]["remote_name"]
        field, op = FIELDS[self.choice_field.GetSelection()][0], OPS[self.choice_op.GetSelection()][0]
        name = self.txt_name.GetValue().strip() or f"{dict(FIELDS)[field]} {dict(OPS)[op]} {value}"
        return {
            "id": self.rule.get("id", ""), "name": name, "account_id": str(acct.get("id")),
            "conditions": [{"field": field, "op": op, "value": value}], "action": action,
            "enabled": self.rule.get("enabled", True), "order": self.rule.get("order", 0),
        }

    def on_ok(self, _event: Optional[wx.CommandEvent]) -> None:
        rule = self.collect()
        if rule is not None:
            self.result = rule
            self.EndModal(wx.ID_OK)


class MessageRulesDialog(wx.Dialog):
    """Accessible message rules manager."""

    def __init__(self, parent: Optional[wx.Window], core: Optional[Any] = None, prefill_sender: Optional[str] = None,
                 accounts: Optional[List[Dict[str, Any]]] = None):
        super().__init__(parent, title="Pravidla zpráv", size=(760, 500),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.core = core
        self.accounts = accounts or []
        self.rules: List[Dict[str, Any]] = []
        self._folder_cache: Dict[str, List[Dict[str, Any]]] = {}
        self._in_background = self._run_in_thread
        self.SetName("Pravidla zpráv")
        self._init_ui()
        self._load_rules()
        self.CentreOnParent()
        if prefill_sender:
            wx.CallAfter(self.on_add_rule, None, {"conditions": [{"field": "from", "op": "equals", "value": prefill_sender}],
                                                  "name": f"Zprávy od {prefill_sender}"})

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        sizer.Add(wx.StaticText(panel, label="Pravidla pro nové zprávy v Doručené poště (prováděna v tomto pořadí):"),
                  0, wx.ALL, 10)
        self.list_rules = report_list_class()(panel, style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME)
        self.list_rules.SetName("Seznam pravidel pro poštu")
        for i, (title, width) in enumerate([("Pořadí", 60), ("Název", 160), ("Podmínka", 230), ("Akce", 180), ("Stav", 80)]):
            self.list_rules.InsertColumn(i, title, width=width)
        self.list_rules.Bind(wx.EVT_LIST_ITEM_ACTIVATED, lambda _e: self.on_edit_rule(None))
        self.list_rules.Bind(wx.EVT_LIST_ITEM_SELECTED, lambda _e: self._update_buttons())
        sizer.Add(self.list_rules, 1, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)

        row = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_add = wx.Button(panel, label="&Nové pravidlo…")
        self.btn_add.SetName("Vytvořit nové pravidlo")
        self.btn_edit = wx.Button(panel, label="&Upravit…")
        self.btn_toggle = wx.Button(panel, label="&Povolit nebo zakázat")
        self.btn_up = wx.Button(panel, label="Posunout &výš")
        self.btn_down = wx.Button(panel, label="Posunout &níž")
        self.btn_retarget = wx.Button(panel, label="Změnit &cílovou složku…")
        self.btn_retarget.SetName("Změnit cílovou složku pravidla")
        self.btn_delete = wx.Button(panel, label="&Smazat pravidlo")
        self.btn_delete.SetName("Smazat vybrané pravidlo")
        self.btn_apply = wx.Button(panel, label="Použít &nyní na Doručenou poštu")
        for b, h in ((self.btn_add, lambda e: self.on_add_rule(e)), (self.btn_edit, self.on_edit_rule),
                     (self.btn_toggle, self.on_toggle_rule), (self.btn_up, lambda e: self.move_rule(-1)),
                     (self.btn_down, lambda e: self.move_rule(1)), (self.btn_retarget, self.on_retarget_rule),
                     (self.btn_delete, self.on_delete_rule),
                     (self.btn_apply, self.on_apply_now)):
            b.Bind(wx.EVT_BUTTON, h)
            row.Add(b, 0, wx.RIGHT, 4)
        sizer.Add(row, 0, wx.ALL, 10)
        self.lbl_status = wx.StaticText(panel, label="")
        self.lbl_status.SetName("Stav pravidel")
        sizer.Add(self.lbl_status, 0, wx.LEFT | wx.RIGHT, 10)
        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít správce pravidel")
        sizer.Add(self.btn_close, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)

    # --- data --------------------------------------------------------------------

    def _run_in_thread(self, work: Callable[[], Any], done: Callable[[Any, Optional[str]], None]) -> None:
        """Run `work` off the GUI thread; `done(result, error_code)` on the GUI thread."""
        def run() -> None:
            try:
                result, error = work(), None
            except CoreCallFailed as e:
                result, error = None, e.code
            wx.CallAfter(lambda: self and done(result, error))

        threading.Thread(target=run, daemon=True).start()

    def folders_of(self, account_id: str) -> List[Dict[str, Any]]:
        if account_id not in self._folder_cache:
            try:
                raw = core_call(self.core.list_folders, account_id) if self.core else "[]"
                folders = json.loads(raw) if isinstance(raw, str) else []
                self._folder_cache[account_id] = [f for f in folders if isinstance(f, dict)]
            except (CoreCallFailed, ValueError):
                self._folder_cache[account_id] = []
        return self._folder_cache[account_id]

    def _load_rules(self) -> None:
        self.rules = []
        if self.core and hasattr(self.core, "list_rules"):
            try:
                loaded = json.loads(core_call(self.core.list_rules))
                self.rules = [r for r in loaded if isinstance(r, dict)] if isinstance(loaded, list) else []
            except CoreCallFailed as e:
                self.lbl_status.SetLabel(f"Pravidla se nepodařilo načíst ({e.code}).")
            except ValueError:
                self.lbl_status.SetLabel("Pravidla se nepodařilo načíst (poškozená odpověď jádra).")
        self._populate_list()
        broken = self.broken_rules()
        if broken:
            names = ", ".join(f"„{r.get('name')}“" for r in broken)
            self.lbl_status.SetLabel(
                f"Pravidla přesouvající do složky, která už neexistuje: {names}. Neprovádějí se. "
                "Vyberte pravidlo a zvolte Změnit cílovou složku."
            )

    def _populate_list(self, select: int = 0) -> None:
        self.list_rules.DeleteAllItems()
        for idx, r in enumerate(self.rules):
            names = {f.get("remote_name"): folder_label(f) for f in self.folders_of(str(r.get("account_id") or ""))} \
                if (r.get("action") or {}).get("type") == "move" else {}
            i = self.list_rules.InsertItem(idx, str(idx + 1))
            self.list_rules.SetItem(i, 1, str(r.get("name") or ""))
            self.list_rules.SetItem(i, 2, describe_conditions(r))
            self.list_rules.SetItem(i, 3, describe_action(r, names))
            state = "Povoleno" if r.get("enabled", True) else "Zakázáno"
            if self.target_missing(r):
                state += ", cílová složka neexistuje"
            self.list_rules.SetItem(i, 4, state)
        if self.rules:
            select = max(0, min(select, len(self.rules) - 1))
            self.list_rules.Select(select)
            self.list_rules.Focus(select)
        self._update_buttons()

    def target_missing(self, rule: Dict[str, Any]) -> bool:
        """A move rule whose target folder is no longer among the account's folders."""
        action = rule.get("action") or {}
        if action.get("type") != "move":
            return False
        names = {f.get("remote_name") for f in self.folders_of(str(rule.get("account_id") or ""))}
        return action.get("folder") not in names

    def broken_rules(self) -> List[Dict[str, Any]]:
        return [r for r in self.rules if self.target_missing(r)]

    def _update_buttons(self) -> None:
        has = bool(self.rules)
        for b in (self.btn_edit, self.btn_toggle, self.btn_up, self.btn_down, self.btn_delete, self.btn_apply):
            b.Enable(has)
        idx = self.selected()
        rule = self.rules[idx] if 0 <= idx < len(self.rules) else {}
        self.btn_retarget.Enable(((rule.get("action") or {}).get("type")) == "move")

    def on_retarget_rule(self, _event: Optional[wx.CommandEvent]) -> None:
        """Pick a new existing target folder for a move rule."""
        idx = self.selected()
        if not 0 <= idx < len(self.rules):
            return
        rule = self.rules[idx]
        account_id = str(rule.get("account_id") or "")
        self._folder_cache.pop(account_id, None)  # fresh list from the last sync
        folders = [f for f in self.folders_of(account_id)
                   if str(f.get("remote_name")).upper() != "INBOX" and f.get("selectable") is not False]
        dlg = MoveMessageDialog(self, is_copy=False, folders=folders)
        dlg.SetTitle("Nová cílová složka pravidla")
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.selected_folder:
                return
            target, label = dlg.selected_folder, dlg.selected_label or dlg.selected_folder
        finally:
            dlg.Destroy()
        updated = dict(rule, action={"type": "move", "folder": target})
        if self._save(updated):
            self.rules[idx] = updated
            self._populate_list(idx)
            self.lbl_status.SetLabel(f"Pravidlo „{rule.get('name')}“ teď přesouvá do složky {label}.")

    def _save(self, rule: Dict[str, Any]) -> bool:
        if not self.core:
            self.lbl_status.SetLabel("Pravidla nelze uložit: jádro aplikace neběží.")
            return False
        try:
            rule["id"] = core_call(self.core.save_rule, json.dumps(rule))
            return True
        except CoreCallFailed as e:
            self.lbl_status.SetLabel(f"Pravidlo se nepodařilo uložit ({e.code}).")
            return False

    def _renumber(self) -> None:
        for i, r in enumerate(self.rules):
            if r.get("order") != i + 1:
                r["order"] = i + 1
                self._save(r)

    def selected(self) -> int:
        return self.list_rules.GetFirstSelected()

    # --- actions -------------------------------------------------------------------

    def on_add_rule(self, _event: Optional[wx.CommandEvent], prefill: Optional[Dict[str, Any]] = None) -> None:
        dlg = RuleEditDialog(self, self.accounts, self.folders_of, rule=prefill)
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.result:
                return
            rule = dlg.result
        finally:
            dlg.Destroy()
        rule["id"] = ""
        rule["order"] = len(self.rules) + 1
        if self._save(rule):
            self.rules.append(rule)
            self._populate_list(len(self.rules) - 1)
            self.lbl_status.SetLabel(f"Pravidlo „{rule['name']}“ bylo uloženo.")

    def on_edit_rule(self, _event: Optional[wx.CommandEvent]) -> None:
        idx = self.selected()
        if not 0 <= idx < len(self.rules):
            return
        dlg = RuleEditDialog(self, self.accounts, self.folders_of, rule=self.rules[idx])
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.result:
                return
            rule = dlg.result
        finally:
            dlg.Destroy()
        if self._save(rule):
            self.rules[idx] = rule
            self._populate_list(idx)
            self.lbl_status.SetLabel("Pravidlo bylo upraveno.")

    def on_toggle_rule(self, _event: Optional[wx.CommandEvent]) -> None:
        idx = self.selected()
        if 0 <= idx < len(self.rules):
            rule = dict(self.rules[idx], enabled=not self.rules[idx].get("enabled", True))
            if self._save(rule):
                self.rules[idx] = rule
                self._populate_list(idx)
                self.lbl_status.SetLabel("Pravidlo povoleno." if rule["enabled"] else "Pravidlo zakázáno.")

    def move_rule(self, delta: int) -> None:
        idx = self.selected()
        target = idx + delta
        if 0 <= idx < len(self.rules) and 0 <= target < len(self.rules):
            self.rules[idx], self.rules[target] = self.rules[target], self.rules[idx]
            self._renumber()
            self._populate_list(target)
            self.lbl_status.SetLabel(f"Pravidlo je nyní na pozici {target + 1}.")

    def on_delete_rule(self, _event: Optional[wx.CommandEvent]) -> None:
        idx = self.selected()
        if not 0 <= idx < len(self.rules) or not self.core:
            return
        rule = self.rules[idx]
        if wx.MessageBox(f"Smazat pravidlo „{rule.get('name')}“?", "Smazat pravidlo",
                         wx.YES_NO | wx.NO_DEFAULT | wx.ICON_QUESTION, self) != wx.YES:
            return
        try:
            core_call(self.core.delete_rule, str(rule.get("id")))
        except CoreCallFailed as e:
            self.lbl_status.SetLabel(f"Pravidlo se nepodařilo smazat ({e.code}).")
            return
        self.rules.pop(idx)
        self._renumber()
        self._populate_list(idx)
        self.lbl_status.SetLabel("Pravidlo bylo smazáno.")

    def on_apply_now(self, _event: Optional[wx.CommandEvent]) -> None:
        """Match the rules against the cached inbox off the GUI thread: with tens
        of thousands of messages this takes a while (§10.5)."""
        if not self.core or not self.accounts:
            return
        account_ids = [str(acct.get("id")) for acct in self.accounts]
        self.btn_apply.Disable()
        self.lbl_status.SetLabel("Porovnávám pravidla se zprávami v Doručené poště…")

        def work() -> int:
            return sum(int(core_call(self.core.apply_rules_now, a)) for a in account_ids)

        def done(total: Optional[int], error: Optional[str]) -> None:
            self.btn_apply.Enable(bool(self.rules))
            if error is not None:
                self.lbl_status.SetLabel(f"Pravidla se nepodařilo použít ({error}).")
            elif total:
                self.lbl_status.SetLabel(f"Pravidla se použijí na {total} zpráv v Doručené poště. "
                                         "Výsledek uvidíte ve stavovém řádku.")
            else:
                self.lbl_status.SetLabel("Žádná zpráva v Doručené poště pravidlům neodpovídá.")

        self._in_background(work, done)
