"""Shortcut manager dialog per specification section 27.3.

Controls in order (§27.3):
1. Search actions or shortcuts.
2. Safe single-letter shortcut mode (on by default: single letters do nothing).
3. Table: Action, Category/scope, Current shortcut, State, Default.
4. Change shortcut (captures the key press and announces it).
5. Enable/disable (and the single-letter alternative, where an action has one).
6. Restore selected default.
7. Restore all defaults.
8. Save and close / Cancel.

All edits happen on a working copy; Cancel changes nothing. Tab, Shift+Tab,
Escape, Alt+F4 and keys used by assistive technology cannot be assigned. A
conflict in an overlapping scope is replaced only after confirmation.
"""

from dataclasses import dataclass
from typing import Dict, List, Optional
import wx

from easymail.ui.a11y_controls import report_list_class

from easymail.actions.registry import ActionRegistry, ActionScope, get_default_registry
from easymail.ui.message_tools import SCOPE_LABELS
from easymail.ui.shortcuts import RESERVED_SHORTCUTS, format_shortcut, parse_shortcut

_MODIFIER_KEYS = {wx.WXK_SHIFT, wx.WXK_CONTROL, wx.WXK_ALT, wx.WXK_WINDOWS_LEFT, wx.WXK_WINDOWS_RIGHT,
                  wx.WXK_WINDOWS_MENU, wx.WXK_RAW_CONTROL}


@dataclass
class Binding:
    shortcut: Optional[str]
    enabled: bool
    letter_enabled: bool


def scopes_overlap(a: ActionScope, b: ActionScope) -> bool:
    return a == b or ActionScope.GLOBAL in (a, b)


def is_reserved(shortcut: str) -> bool:
    return shortcut.lower() in {r.lower() for r in RESERVED_SHORTCUTS}


class KeyCaptureDialog(wx.Dialog):
    """Captures one key combination. Escape cancels; Tab and other reserved
    keys are rejected with an explanation. The captured combination is
    announced by moving focus to a button that names it."""

    def __init__(self, parent: wx.Window, action_name: str):
        super().__init__(parent, title="Nová klávesová zkratka", size=(480, 220))
        self.SetName("Zachycení klávesové zkratky")
        self.captured: Optional[str] = None
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        self.lbl = wx.StaticText(panel, label=f"Stiskněte novou kombinaci kláves pro akci „{action_name}“. "
                                              "Escape zruší zachytávání.")
        self.lbl.Wrap(440)
        sizer.Add(self.lbl, 0, wx.ALL, 10)
        self.btn_use = wx.Button(panel, wx.ID_OK, label="Použít")
        self.btn_use.Enable(False)
        self.btn_again = wx.Button(panel, label="Zachytit znovu")
        btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zrušit")
        row = wx.BoxSizer(wx.HORIZONTAL)
        for b in (self.btn_use, self.btn_again, btn_cancel):
            row.Add(b, 0, wx.RIGHT, 6)
        sizer.Add(row, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        self.capturing = True
        self.btn_again.Bind(wx.EVT_BUTTON, lambda _e: self.restart())
        self.Bind(wx.EVT_CHAR_HOOK, self.on_key)
        self.SetEscapeId(wx.ID_CANCEL)

    def restart(self) -> None:
        self.capturing = True
        self.captured = None
        self.btn_use.SetLabel("Použít")
        self.btn_use.Enable(False)
        self.lbl.SetLabel("Stiskněte novou kombinaci kláves. Escape zruší zachytávání.")
        self.lbl.SetFocus()

    def on_key(self, event: wx.KeyEvent) -> None:
        code = event.GetKeyCode()
        if code == wx.WXK_ESCAPE:
            self.EndModal(wx.ID_CANCEL)
            return
        if not self.capturing or code in _MODIFIER_KEYS:
            event.Skip()
            return
        flags = (wx.ACCEL_CTRL if event.ControlDown() else 0) | (wx.ACCEL_ALT if event.AltDown() else 0) | \
                (wx.ACCEL_SHIFT if event.ShiftDown() else 0)
        self.accept(format_shortcut(flags or wx.ACCEL_NORMAL, code))

    def accept(self, shortcut: Optional[str]) -> None:
        if not shortcut or parse_shortcut(shortcut) is None:
            self.lbl.SetLabel("Tuto klávesu nelze použít. Zkuste jinou kombinaci.")
            return
        if is_reserved(shortcut):
            self.lbl.SetLabel(f"{shortcut} je vyhrazená klávesa (pohyb, zavírání nebo odečítač) a nelze ji přiřadit.")
            return
        self.captured = shortcut
        self.capturing = False
        self.lbl.SetLabel(f"Zachycena zkratka {shortcut}.")
        self.btn_use.SetLabel(f"Použít {shortcut}")
        self.btn_use.Enable(True)
        self.btn_use.SetFocus()


class ShortcutManagerDialog(wx.Dialog):
    """Accessible keyboard shortcut manager dialog."""

    def __init__(self, parent: Optional[wx.Window], registry: Optional[ActionRegistry] = None,
                 safe_single_letter: bool = True):
        super().__init__(parent, title="Správce klávesových zkratek", size=(860, 580),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.registry = registry or get_default_registry()
        self.work: Dict[str, Binding] = {
            a.action_id: Binding(a.current_shortcut, a.is_enabled, a.single_letter_enabled)
            for a in self.registry.all_actions()
        }
        self.safe_single_letter = safe_single_letter
        self.visible: List[str] = []
        self.saved = False
        self.SetName("Správce klávesových zkratek")
        self._init_ui()
        self._populate_table()
        self.CentreOnParent()

    # --- layout --------------------------------------------------------------

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        sizer.Add(wx.StaticText(panel, label="&Hledat akci nebo zkratku:"), 0, wx.LEFT | wx.TOP, 10)
        self.txt_search = wx.TextCtrl(panel)
        self.txt_search.SetName("Hledat akci nebo zkratku")
        self.txt_search.Bind(wx.EVT_TEXT, lambda _e: self._populate_table())
        sizer.Add(self.txt_search, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)

        self.chk_safe = wx.CheckBox(panel, label="&Bezpečný režim: jednopísmenné zkratky nefungují")
        self.chk_safe.SetValue(self.safe_single_letter)
        sizer.Add(self.chk_safe, 0, wx.ALL, 10)

        self.list_table = report_list_class()(panel, style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME)
        self.list_table.SetName("Tabulka klávesových zkratek")
        for i, (title, width) in enumerate([("Akce", 260), ("Oblast", 130), ("Zkratka", 130), ("Stav", 170), ("Výchozí", 110)]):
            self.list_table.InsertColumn(i, title, width=width)
        self.list_table.Bind(wx.EVT_LIST_ITEM_SELECTED, lambda _e: self._update_buttons())
        self.list_table.Bind(wx.EVT_LIST_ITEM_ACTIVATED, lambda _e: self.on_change_shortcut(None))
        sizer.Add(self.list_table, 1, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)

        row = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_change = wx.Button(panel, label="&Změnit zkratku…")
        self.btn_toggle = wx.Button(panel, label="&Povolit nebo zakázat")
        self.btn_letter = wx.Button(panel, label="&Jednopísmenná zkratka zap./vyp.")
        self.btn_restore_sel = wx.Button(panel, label="&Obnovit výchozí")
        self.btn_restore_all = wx.Button(panel, label="Obnovit &vše")
        for b, h in ((self.btn_change, self.on_change_shortcut), (self.btn_toggle, self.on_toggle_enabled),
                     (self.btn_letter, self.on_toggle_letter), (self.btn_restore_sel, self.on_restore_selected),
                     (self.btn_restore_all, self.on_restore_all)):
            b.Bind(wx.EVT_BUTTON, h)
            row.Add(b, 0, wx.RIGHT, 6)
        sizer.Add(row, 0, wx.ALL, 10)

        bottom = wx.StdDialogButtonSizer()
        self.btn_save = wx.Button(panel, wx.ID_OK, label="&Uložit a zavřít")
        self.btn_save.Bind(wx.EVT_BUTTON, self.on_save)
        btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zrušit")
        bottom.AddButton(self.btn_save)
        bottom.AddButton(btn_cancel)
        bottom.Realize()
        sizer.Add(bottom, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        self.lbl_status = wx.StaticText(panel, label="")
        sizer.Add(self.lbl_status, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)

    def _state_text(self, action_id: str) -> str:
        b = self.work[action_id]
        action = self.registry.get(action_id)
        text = "Povoleno" if b.enabled else "Zakázáno"
        if action.single_letter:
            text += f", písmeno {action.single_letter} {'zapnuto' if b.letter_enabled else 'vypnuto'}"
        return text

    def _populate_table(self) -> None:
        term = self.txt_search.GetValue().strip().lower()
        self.list_table.DeleteAllItems()
        self.visible = []
        for action in self.registry.all_actions():
            b = self.work[action.action_id]
            haystack = f"{action.name_cs} {b.shortcut or ''} {action.single_letter or ''} {action.action_id}".lower()
            if term and term not in haystack:
                continue
            i = self.list_table.InsertItem(len(self.visible), action.name_cs.rstrip("."))
            self.list_table.SetItem(i, 1, SCOPE_LABELS.get(action.scope, action.scope.value))
            self.list_table.SetItem(i, 2, b.shortcut or "bez zkratky")
            self.list_table.SetItem(i, 3, self._state_text(action.action_id))
            self.list_table.SetItem(i, 4, action.default_shortcut or "bez zkratky")
            self.visible.append(action.action_id)
        if self.visible:
            self.list_table.Select(0)
            self.list_table.Focus(0)
        self._update_buttons()

    def selected_action(self) -> Optional[str]:
        idx = self.list_table.GetFirstSelected()
        return self.visible[idx] if 0 <= idx < len(self.visible) else None

    def _update_buttons(self) -> None:
        aid = self.selected_action()
        for b in (self.btn_change, self.btn_toggle, self.btn_restore_sel):
            b.Enable(aid is not None)
        self.btn_letter.Enable(bool(aid and self.registry.get(aid).single_letter))

    def _refresh(self, action_id: str, message: str) -> None:
        keep = self.visible.index(action_id) if action_id in self.visible else 0
        self._populate_table()
        if self.visible:
            idx = self.visible.index(action_id) if action_id in self.visible else min(keep, len(self.visible) - 1)
            self.list_table.Select(idx)
            self.list_table.Focus(idx)
        self.lbl_status.SetLabel(message)

    # --- edits on the working copy ----------------------------------------------

    def conflicts_for(self, action_id: str, shortcut: str) -> List[str]:
        scope = self.registry.get(action_id).scope
        return [
            other for other, b in self.work.items()
            if other != action_id and b.enabled and (b.shortcut or "").lower() == shortcut.lower()
            and scopes_overlap(scope, self.registry.get(other).scope)
        ]

    def assign(self, action_id: str, shortcut: str, confirm=None) -> bool:
        """Assign on the working copy; a conflict is replaced only after confirmation."""
        if is_reserved(shortcut) or parse_shortcut(shortcut) is None:
            self.lbl_status.SetLabel(f"{shortcut} nelze přiřadit.")
            return False
        conflicts = self.conflicts_for(action_id, shortcut)
        if conflicts:
            names = ", ".join(self.registry.get(c).name_cs.rstrip(".") for c in conflicts)
            ask = confirm or (lambda text: wx.MessageBox(text, "Konflikt zkratek",
                                                         wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self) == wx.YES)
            if not ask(f"Zkratku {shortcut} už používá: {names}. Přiřadit ji akci "
                       f"„{self.registry.get(action_id).name_cs.rstrip('.')}“ a odebrat ji původní akci?"):
                self.lbl_status.SetLabel("Zkratka nebyla změněna.")
                return False
            for c in conflicts:
                self.work[c].shortcut = None
        self.work[action_id].shortcut = shortcut
        self._refresh(action_id, f"Zkratka {shortcut} přiřazena akci {self.registry.get(action_id).name_cs.rstrip('.')}.")
        return True

    def on_change_shortcut(self, _event: Optional[wx.CommandEvent]) -> None:
        aid = self.selected_action()
        if not aid:
            return
        dlg = KeyCaptureDialog(self, self.registry.get(aid).name_cs.rstrip("."))
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.captured:
                self.assign(aid, dlg.captured)
        finally:
            dlg.Destroy()

    def on_toggle_enabled(self, _event: Optional[wx.CommandEvent]) -> None:
        aid = self.selected_action()
        if aid:
            b = self.work[aid]
            b.enabled = not b.enabled
            self._refresh(aid, f"Akce {'povolena' if b.enabled else 'zakázána'}.")

    def on_toggle_letter(self, _event: Optional[wx.CommandEvent]) -> None:
        aid = self.selected_action()
        if aid and self.registry.get(aid).single_letter:
            b = self.work[aid]
            b.letter_enabled = not b.letter_enabled
            note = " Funguje jen při vypnutém bezpečném režimu." if self.chk_safe.GetValue() and b.letter_enabled else ""
            self._refresh(aid, f"Jednopísmenná zkratka {'zapnuta' if b.letter_enabled else 'vypnuta'}.{note}")

    def on_restore_selected(self, _event: Optional[wx.CommandEvent]) -> None:
        aid = self.selected_action()
        if aid:
            action = self.registry.get(aid)
            if action.default_shortcut and self.conflicts_for(aid, action.default_shortcut):
                if not self.assign(aid, action.default_shortcut):
                    return
            self.work[aid] = Binding(action.default_shortcut, True, False)
            self._refresh(aid, "Obnovena výchozí zkratka.")

    def on_restore_all(self, _event: Optional[wx.CommandEvent]) -> None:
        for action in self.registry.all_actions():
            self.work[action.action_id] = Binding(action.default_shortcut, True, False)
        self.chk_safe.SetValue(True)
        self._populate_table()
        self.lbl_status.SetLabel("Obnoveny všechny výchozí zkratky.")

    def apply_to_registry(self) -> None:
        for aid, b in self.work.items():
            action = self.registry.get(aid)
            action.current_shortcut, action.is_enabled, action.single_letter_enabled = b.shortcut, b.enabled, b.letter_enabled
        self.registry.safe_single_letter = self.chk_safe.GetValue()

    def on_save(self, _event: Optional[wx.CommandEvent]) -> None:
        self.apply_to_registry()
        self.saved = True
        self.EndModal(wx.ID_OK)
