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

from easymail.ui.account_wizard import AddAccountDialog, delete_gui_session, save_gui_session


class AccountManagerDialog(wx.Dialog):
    """Accessible Account Manager Dialog."""

    def __init__(self, parent: wx.Window, core: Optional[Any] = None):
        super().__init__(
            parent,
            title="Správa účtů",
            size=(760, 480),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.parent_window = parent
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
        self.list_accounts.Bind(wx.EVT_KEY_DOWN, self._on_list_key_down)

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
                if hasattr(self.core, "list_accounts"):
                    raw = self.core.list_accounts()
                    self.accounts = json.loads(raw) if isinstance(raw, str) else raw
                else:
                    res_str = self.core.query("account.list", None)
                    self.accounts = json.loads(res_str) if isinstance(res_str, str) else res_str
            except Exception:
                self.accounts = []

        if not isinstance(self.accounts, list):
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

    def _on_list_key_down(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_DELETE:
            self._delete_selected_account()
            return
        event.Skip()

    def _notify_parent_refresh(self) -> None:
        if self.parent_window and hasattr(self.parent_window, "refresh_accounts_and_state"):
            try:
                self.parent_window.refresh_accounts_and_state()
            except Exception:
                pass

    def _on_add(self, _event: wx.CommandEvent) -> None:
        dlg = AddAccountDialog(self, core=self.core)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                data = dlg.account_data
                acct_id = data.get("id") or f"acc:{data.get('email_address', '').strip().lower()}"
                email_addr = data.get("email_address", "").strip()
                pwd = data.get("password", "")

                if self.parent_window and hasattr(self.parent_window, "_persist_account_password") and pwd:
                    self.parent_window._persist_account_password(acct_id, email_addr, pwd)

                if self.core:
                    try:
                        self.core.execute("account.create", json.dumps(data))
                        self.lbl_status.SetLabel("Účet byl odeslán k vytvoření.")
                    except Exception as e:
                        wx.MessageBox(f"Chyba při vytváření účtu: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                else:
                    self.accounts.append(data)
                self._load_accounts()
                self._notify_parent_refresh()
        finally:
            dlg.Destroy()

    def _on_edit(self, _event: wx.CommandEvent) -> None:
        acct = self._get_selected_account()
        if not acct:
            wx.MessageBox("Vyberte prosím účet k úpravě.", "Informace", wx.OK | wx.ICON_INFORMATION, self)
            return

        dlg = AddAccountDialog(self, core=self.core, account_to_edit=acct)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                data = dlg.account_data
                acct_id = acct.get("id") or data.get("id")
                data["id"] = acct_id
                pwd = data.get("password", "")

                if pwd and self.parent_window and hasattr(self.parent_window, "_persist_account_password"):
                    self.parent_window._persist_account_password(acct_id, data.get("email_address", ""), pwd)

                if self.core:
                    try:
                        self.core.execute("account.update", json.dumps(data))
                        self.lbl_status.SetLabel("Změny účtu byly uloženy.")
                    except Exception as e:
                        wx.MessageBox(f"Chyba při úpravě: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                self._load_accounts()
                self._notify_parent_refresh()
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

    def _delete_selected_account(self) -> None:
        acct = self._get_selected_account()
        if not acct:
            wx.MessageBox("Vyberte prosím účet k odstranění.", "Informace", wx.OK | wx.ICON_INFORMATION, self)
            return

        email = acct.get("email_address", "")
        acct_id = acct.get("id") or ""
        msg = (
            f"Opravdu si přejete odstranit účet {email}?\n\n"
            "Přihlašovací údaje a místní data budou odstraněny."
        )
        confirm = wx.MessageBox(msg, "Potvrzení odstranění účtu", wx.YES_NO | wx.ICON_WARNING, self)
        if confirm != wx.YES:
            return

        # Perform deletion in core
        if self.core and acct_id:
            deleted = False
            if hasattr(self.core, "delete_account"):
                try:
                    self.core.delete_account(acct_id)
                    deleted = True
                except Exception:
                    pass
            elif hasattr(self.core, "remove_account"):
                try:
                    self.core.remove_account(acct_id)
                    deleted = True
                except Exception:
                    pass

            if not deleted:
                try:
                    self.core.execute("account.delete", json.dumps({"id": acct_id}))
                except Exception as e:
                    wx.MessageBox(f"Chyba při mazání účtu: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)

        # Remove from local list and UI immediately
        idx = self.list_accounts.GetFirstSelected()
        self.accounts = [a for a in self.accounts if (a.get("id") != acct_id and a.get("email_address") != email)]

        if 0 <= idx < self.list_accounts.GetItemCount():
            self.list_accounts.DeleteItem(idx)

        new_count = self.list_accounts.GetItemCount()
        if new_count > 0:
            new_sel = min(idx, new_count - 1)
            self.list_accounts.Select(new_sel)
            self.list_accounts.Focus(new_sel)
        else:
            # Last account was removed: clean up saved gui session
            delete_gui_session()

        # Announce to screen readers
        self.lbl_status.SetLabel("Účet byl odstraněn.")

        # Notify main window to reload folders/messages
        self._notify_parent_refresh()

    def _on_delete(self, _event: wx.CommandEvent) -> None:
        self._delete_selected_account()
