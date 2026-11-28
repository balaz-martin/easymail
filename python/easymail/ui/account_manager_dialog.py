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
  - Exportovat / Importovat účty (settings without passwords, ADR 0012)

Accessibility:
  - Accessible name/role for the list and buttons
  - Escape closes dialog
  - Feedback announced to screen readers
"""

import json
from typing import Any, Dict, List, Optional
import wx

from easymail.ui.a11y_controls import report_list_class

from easymail.ui.account_wizard import AddAccountDialog, delete_gui_session

#: Czech provider names for the account table.
PROVIDER_LABELS = {
    "seznam": "Seznam.cz",
    "google": "Gmail / Google Workspace",
    "microsoft": "Outlook.com / Microsoft 365",
    "custom": "Jiný poskytovatel",
}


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
        self.list_accounts = report_list_class()(
            self,
            style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self.list_accounts.SetName("Tabulka nakonfigurovaných účtů")
        self.list_accounts.InsertColumn(0, "Jméno", width=160)
        self.list_accounts.InsertColumn(1, "E-mailová adresa", width=220)
        self.list_accounts.InsertColumn(2, "Poskytovatel", width=120)
        self.list_accounts.InsertColumn(3, "Stav", width=100)
        self.list_accounts.Bind(wx.EVT_KEY_DOWN, self._on_list_key_down)
        self.list_accounts.Bind(wx.EVT_LIST_ITEM_SELECTED, lambda _e: self._update_action_state())
        self.list_accounts.Bind(wx.EVT_LIST_ITEM_DESELECTED, lambda _e: self._update_action_state())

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

        # Re-authentication for OAuth accounts (§27.6: revoked consent, expired refresh token).
        self.btn_reauth = wx.Button(self, label="Přihlásit znovu...")
        self.btn_reauth.SetName("Přihlásit se znovu k vybranému účtu přes prohlížeč")
        self.btn_reauth.SetHelpText(
            "Obnoví přihlášení účtu Gmail nebo Microsoft 365 v prohlížeči. "
            "Dostupné jen pro účty s přihlášením přes poskytovatele."
        )
        self.btn_reauth.Bind(wx.EVT_BUTTON, self._on_reauth)
        btn_panel.Add(self.btn_reauth, 0, wx.EXPAND | wx.BOTTOM, 6)

        self.btn_test = wx.Button(self, label="Otestovat spojení")
        self.btn_test.SetName("Otestovat spojení vybraného účtu")
        self.btn_test.Bind(wx.EVT_BUTTON, self._on_test)
        btn_panel.Add(self.btn_test, 0, wx.EXPAND | wx.BOTTOM, 6)

        self.btn_delete = wx.Button(self, label="Odstranit účet")
        self.btn_delete.SetName("Odstranit vybraný účet")
        self.btn_delete.Bind(wx.EVT_BUTTON, self._on_delete)
        btn_panel.Add(self.btn_delete, 0, wx.EXPAND | wx.BOTTOM, 6)

        self.btn_export = wx.Button(self, label="E&xportovat účty...")
        self.btn_export.SetName("Exportovat nastavení účtů do souboru, bez hesel")
        self.btn_export.Bind(wx.EVT_BUTTON, self._on_export)
        btn_panel.Add(self.btn_export, 0, wx.EXPAND | wx.TOP, 12)

        self.btn_import = wx.Button(self, label="&Importovat účty...")
        self.btn_import.SetName("Importovat účty ze souboru s nastavením účtů")
        self.btn_import.Bind(wx.EVT_BUTTON, self._on_import)
        btn_panel.Add(self.btn_import, 0, wx.EXPAND | wx.TOP, 6)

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
        """Query accounts from backend or keep memory list. The selected account
        stays selected (a refresh must not move the screen reader to the first row)."""
        previous = self._get_selected_account() if self.list_accounts.GetItemCount() else None
        keep_id = str(previous.get("id")) if previous else None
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
            prov = PROVIDER_LABELS.get(str(acct.get("provider", "custom")), acct.get("provider", "custom"))

            item = self.list_accounts.InsertItem(idx, name)
            self.list_accounts.SetItem(item, 1, email)
            self.list_accounts.SetItem(item, 2, prov)
            self.list_accounts.SetItem(item, 3, self._status_text(acct))

        if self.accounts:
            row = next((i for i, a in enumerate(self.accounts) if keep_id and str(a.get("id")) == keep_id), 0)
            self.list_accounts.Select(row)
            self.list_accounts.Focus(row)
        self._update_action_state()

    def _accounts_needing_reauth(self) -> set:
        return getattr(self.parent_window, "accounts_needing_reauth", set()) or set()

    def _status_text(self, acct: Dict[str, Any]) -> str:
        if acct.get("id") in self._accounts_needing_reauth():
            return "Vyžaduje nové přihlášení"
        if acct.get("auth_method") == "oauth2" and acct.get("has_credential") is False:
            return "Nepřihlášeno"
        status = str(acct.get("status", "active"))
        return {"active": "Aktivní", "paused": "Pozastaveno"}.get(status, status)

    @staticmethod
    def _is_oauth(acct: Optional[Dict[str, Any]]) -> bool:
        return bool(acct) and acct.get("auth_method") == "oauth2"

    def _update_action_state(self) -> None:
        self.btn_reauth.Enable(self._is_oauth(self._get_selected_account()))

    def _on_reauth(self, _event: Optional[wx.CommandEvent]) -> None:
        acct = self._get_selected_account()
        if not self._is_oauth(acct) or not self.core:
            self.lbl_status.SetLabel("Nové přihlášení je dostupné jen pro účty Gmail a Microsoft 365.")
            return
        from easymail.ui.oauth_dialog import OAuthDialog

        dlg = OAuthDialog(
            self,
            core=self.core,
            provider=str(acct.get("provider", "")),
            email_hint=str(acct.get("email_address", "")),
            account_id=str(acct.get("id", "")),
        )
        try:
            ok = dlg.ShowModal() == wx.ID_OK
        finally:
            dlg.Destroy()
        self._after_reauth(acct, ok)

    def _after_reauth(self, acct: Dict[str, Any], ok: bool) -> None:
        if not ok:
            # The OAuth dialog already explained the cause; no password fallback (§27.6).
            self.lbl_status.SetLabel("Přihlášení nebylo obnoveno. Účet zůstal beze změny.")
            return
        self._accounts_needing_reauth().discard(acct.get("id"))
        self.lbl_status.SetLabel(f"Přihlášení účtu {acct.get('email_address', '')} bylo obnoveno.")
        if self.core:
            try:
                self.core.execute("sync.account", json.dumps({"account_id": acct.get("id")}))
            except Exception:
                pass
        self._load_accounts()
        self._notify_parent_refresh()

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

                # The password (if any) is handed to the core once; the core keeps
                # it only in the OS credential store.
                if self.core:
                    try:
                        self.core.execute("account.create", json.dumps(data))
                        self.lbl_status.SetLabel("Účet byl odeslán k vytvoření.")
                    except Exception as e:
                        wx.MessageBox(f"Chyba při vytváření účtu: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                    finally:
                        data.pop("password", None)
                else:
                    data.pop("password", None)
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

                if self.core:
                    try:
                        self.core.execute("account.update", json.dumps(data))
                        self.lbl_status.SetLabel("Změny účtu byly uloženy.")
                    except Exception as e:
                        wx.MessageBox(f"Chyba při úpravě: {e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                    finally:
                        data.pop("password", None)
                else:
                    data.pop("password", None)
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

    def _set_status(self, text: str) -> None:
        if self:
            self.lbl_status.SetLabel(text)

    def _on_export(self, _event: Optional[wx.CommandEvent]) -> None:
        from easymail.ui.account_transfer import run_account_export

        if not self.core:
            self._set_status("Jádro aplikace neběží; export není možný.")
            return
        selected = self._get_selected_account()
        run_account_export(self, self.core, self._set_status,
                           preselected_id=str(selected.get("id")) if selected else None)

    def _on_import(self, _event: Optional[wx.CommandEvent]) -> None:
        from easymail.ui.account_transfer import run_account_import

        if not self.core:
            self._set_status("Jádro aplikace neběží; import není možný.")
            return

        def refresh() -> None:
            self._notify_parent_refresh()
            # The new accounts reach the database once the core has created them.
            wx.CallLater(1500, lambda: self and self._load_accounts())

        run_account_import(self, self.core, self._set_status, on_done=refresh)
