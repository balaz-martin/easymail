"""Account Manager Dialog per specification section 27.5.

The account table displays:
  - Display name
  - Address
  - Provider
  - Connection state

Actions:
  - Přidat (Add)
  - Upravit (Edit)
  - Otestovat (Test)
  - Synchronizovat (Synchronize)
  - Odstranit (Remove) with confirmation

Accessibility:
  - Accessible name/role for the list and buttons
  - Escape closes dialog
  - Feedback announced to screen readers
"""

import json
from typing import Any, Dict, List, Optional
import wx

from easymail.ui.account_wizard import AddAccountDialog


class AccountManagerDialog(wx.Dialog):
    """Accessible Account Manager Dialog."""

    def __init__(self, parent: wx.Window, core: Optional[Any] = None):
        super().__init__(
            parent,
            title="Správa účtů",
            size=(760, 480),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.core = core
        self.accounts: List[Dict[str, Any]] = []

        self.SetName("Dialog Správa poštovních účtů")
        self.Bind(wx.EVT_CHAR_HOOK, self._on_char_hook)

        self._init_ui()
        self._load_accounts()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        main_sizer = wx.BoxSizer(wx.VERTICAL)

        # Header description for screen reader
        lbl_desc = wx.StaticText(
            self,
            label="Seznam nakonfigurovaných e-mailových účtů. Vyberte účet pro úpravu, test nebo odstranění.",
        )
        lbl_desc.SetName("Popis správy účtů")
        main_sizer.Add(lbl_desc, 0, wx.ALL, 10)

        body_sizer = wx.BoxSizer(wx.HORIZONTAL)

        # Account List
        self.list_accounts = wx.ListCtrl(
            self,
            style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self.list_accounts.SetName("Tabulka nakonfigurovaných účtů")
        self.list_accounts.InsertColumn(0, "Jméno", width=160)
        self.list_accounts.InsertColumn(1, "E-mailová adresa", width=220)
        self.list_accounts.InsertColumn(2, "Poskytovatel", width=120)
        self.list_accounts.InsertColumn(3, "Stav", width=100)

        body_sizer.Add(self.list_accounts, 1, wx.EXPAND | wx.RIGHT, 10)

        # Side action buttons
        btn_panel = wx.BoxSizer(wx.VERTICAL)

        self.btn_add = wx.Button(self, label="Přidat účet...")
        self.btn_add.SetName("Přidat nový účet")
        self.btn_add.Bind(wx.EVT_BUTTON, self._on_add)
        btn_panel.Add(self.btn_add, 0, wx.EXPAND | wx.BOTTOM, 6)

        self.btn_edit = wx.Button(self, label="Upravit...")
        self.btn_edit.SetName("Upravit vybraný účet")
        self.btn_edit.Bind(wx.EVT_BUTTON, self._on_edit)
        btn_panel.Add(self.btn_edit, 0, wx.EXPAND | wx.BOTTOM, 6)

        self.btn_test = wx.Button(self, label="Otestovat spojení")
        self.btn_test.SetName("Otestovat spojení vybraného účtu")
        self.btn_test.Bind(wx.EVT_BUTTON, self._on_test)
        btn_panel.Add(self.btn_test, 0, wx.EXPAND | wx.BOTTOM, 6)

        self.btn_delete = wx.Button(self, label="Odstranit účet")
        self.btn_delete.SetName("Odstranit vybraný účet")
        self.btn_delete.Bind(wx.EVT_BUTTON, self._on_delete)
        btn_panel.Add(self.btn_delete, 0, wx.EXPAND | wx.BOTTOM, 6)

        body_sizer.Add(btn_panel, 0, wx.EXPAND)
        main_sizer.Add(body_sizer, 1, wx.EXPAND | wx.ALL, 10)

        # Status text for screen readers
        self.lbl_status = wx.StaticText(self, label="")
        self.lbl_status.SetName("Stav operace se správou účtů")
        main_sizer.Add(self.lbl_status, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # Close button
        btn_close = wx.Button(self, wx.ID_CANCEL, label="Zavřít")
        btn_close.SetName("Zavřít dialog Správa účtů")
        main_sizer.Add(btn_close, 0, wx.ALIGN_RIGHT | wx.ALL, 10)

        self.SetSizer(main_sizer)

    def _load_accounts(self) -> None:
        """Query accounts from backend or keep memory list."""
        self.list_accounts.DeleteAllItems()
        if self.core:
            try:
                res_str = self.core.query("account.list", None)
                self.accounts = json.loads(res_str)
            except Exception:
                self.accounts = []

        for idx, acct in enumerate(self.accounts):
            name = acct.get("display_name", "")
            email = acct.get("email_address", "")
            prov = acct.get("provider", "custom")
            status = acct.get("status", "active")

            item = self.list_accounts.InsertItem(idx, name)
            self.list_accounts.SetItem(item, 1, email)
            self.list_accounts.SetItem(item, 2, prov)
            self.list_accounts.SetItem(item, 3, status)

        if self.accounts:
            self.list_accounts.Select(0)
            self.list_accounts.Focus(0)

    def _get_selected_account(self) -> Optional[Dict[str, Any]]:
        idx = self.list_accounts.GetFirstSelected()
        if 0 <= idx < len(self.accounts):
            return self.accounts[idx]
        return None

    def _on_char_hook(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.EndModal(wx.ID_CANCEL)
        else:
            event.Skip()

    def _on_add(self, _event: wx.CommandEvent) -> None:
        dlg = AddAccountDialog(self, core=self.core)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                if self.core:
                    try:
                        self.core.execute("account.create", json.dumps(dlg.account_data))
                        self.lbl_status.SetLabel("Účet byl odeslán k vytvoření.")
                    except Exception as e:
                        wx.MessageBox(f"Chyba při vytváření účtu: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                else:
                    self.accounts.append(dlg.account_data)
                    self._load_accounts()
        finally:
            dlg.Destroy()
        self._load_accounts()

    def _on_edit(self, _event: wx.CommandEvent) -> None:
        acct = self._get_selected_account()
        if not acct:
            wx.MessageBox("Vyberte prosím účet k úpravě.", "Informace", wx.OK | wx.ICON_INFORMATION, self)
            return

        dlg = AddAccountDialog(self, core=self.core, account_to_edit=acct)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                data = dlg.account_data
                data["id"] = acct.get("id")
                if self.core:
                    try:
                        self.core.execute("account.update", json.dumps(data))
                        self.lbl_status.SetLabel("Změny účtu byly uloženy.")
                    except Exception as e:
                        wx.MessageBox(f"Chyba při úpravě: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                self._load_accounts()
        finally:
            dlg.Destroy()

    def _on_test(self, _event: wx.CommandEvent) -> None:
        acct = self._get_selected_account()
        if not acct:
            wx.MessageBox("Vyberte prosím účet k otestování.", "Informace", wx.OK | wx.ICON_INFORMATION, self)
            return

        self.lbl_status.SetLabel(f"Testuji spojení se serverem pro účet {acct.get('email_address')}...")
        if self.core:
            try:
                self.core.execute("account.test", json.dumps(acct))
            except Exception as e:
                wx.MessageBox(f"Chyba při zahájení testu: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)

    def _on_delete(self, _event: wx.CommandEvent) -> None:
        acct = self._get_selected_account()
        if not acct:
            wx.MessageBox("Vyberte prosím účet k odstranění.", "Informace", wx.OK | wx.ICON_INFORMATION, self)
            return

        msg = (
            f"Opravdu si přejete odstranit účet {acct.get('email_address')}?\n\n"
            "Přihlašovací údaje budou odstraněny z úložiště klíčů."
        )
        confirm = wx.MessageBox(msg, "Potvrzení odstranění účtu", wx.YES_NO | wx.ICON_WARNING, self)
        if confirm == wx.YES:
            if self.core and acct.get("id"):
                try:
                    self.core.execute("account.delete", json.dumps({"id": acct.get("id")}))
                    self.lbl_status.SetLabel("Účet byl úspěšně odstraněn.")
                except Exception as e:
                    wx.MessageBox(f"Chyba při mazání: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
            else:
                self.accounts.remove(acct)
            self._load_accounts()
