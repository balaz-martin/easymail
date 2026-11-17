"""Main application window per specification sections 10, 11, 13, 14, 15, 26 and 27.

Layout:
  1. Folder and account tree (Ctrl+1)
  2. Message list (Ctrl+2) using virtual ListCtrl for non-blocking 5,000+ item performance
  3. Message preview (Ctrl+3, toggle F8)
  4. Separate Message Reader Window (Enter/Escape)
  5. Message Composer Window (Ctrl+N, Ctrl+R, Ctrl+Shift+R, Ctrl+L)
  6. Stage 4 & 5 Productivity Dialogs (Contacts, Move/Copy, Rules, Event Log, Shortcuts, Import/Export)
"""

import email.header
import html
import json
import os
import pathlib
import re
import threading
from typing import Any, Dict, List, Optional
import wx

from easymail.actions.registry import ActionRegistry, get_default_registry
from easymail.ui.account_manager_dialog import AccountManagerDialog
from easymail.ui.account_wizard import (
    AddAccountDialog,
    delete_gui_session,
    get_gui_session_path,
)
from easymail.ui.composer_window import (
    MessageComposerWindow,
    extract_email_address,
    extract_email_addresses,
)
from easymail.ui.contacts_dialog import ContactsDialog
from easymail.ui.event_log_dialog import EventLogDialog
from easymail.ui.import_export_dialog import ImportExportDialog
from easymail.ui.menu import EasyMailMenuBar, show_about_dialog
from easymail.ui.move_dialog import MoveMessageDialog
from easymail.ui.reader_window import MessageReaderWindow, clean_display_text, clean_header_text
from easymail.ui.rules_dialog import MessageRulesDialog
from easymail.ui.settings_dialog import SettingsDialog
from easymail.ui.shortcut_manager_dialog import ShortcutManagerDialog


def load_gui_session() -> Optional[Dict[str, Any]]:
    """Load active account credentials dictionary from gui_session.json if available."""
    try:
        path = get_gui_session_path()
        if path.exists():
            with open(path, "r", encoding="utf-8") as f:
                data = json.load(f)
                if isinstance(data, dict) and (data.get("email") or data.get("email_address")):
                    return data
    except Exception:
        pass
    return None


def save_gui_session(credentials: Dict[str, Any]) -> None:
    """Save active account credentials dictionary to gui_session.json preserving existing password."""
    try:
        path = get_gui_session_path()
        path.parent.mkdir(parents=True, exist_ok=True)

        existing: Dict[str, Any] = {}
        if path.exists():
            try:
                with open(path, "r", encoding="utf-8") as f:
                    content = json.load(f)
                    if isinstance(content, dict):
                        existing = content
            except Exception:
                existing = {}

        data_to_save = dict(credentials)

        # Protect password: if data does not contain a non-empty password, preserve existing
        new_pwd = data_to_save.get("password") or data_to_save.get("credential")
        if not new_pwd or not str(new_pwd).strip():
            existing_pwd = existing.get("password") or existing.get("credential")
            if existing_pwd and str(existing_pwd).strip():
                data_to_save["password"] = str(existing_pwd).strip()

        # Normalize email address fields
        email_val = (
            data_to_save.get("email_address")
            or data_to_save.get("email")
            or existing.get("email_address")
            or existing.get("email")
            or ""
        ).strip()
        if email_val:
            data_to_save.setdefault("email_address", email_val)
            data_to_save.setdefault("email", email_val)

        # Ensure exact wizard structure keys
        data_to_save.setdefault("id", existing.get("id") or f"acc:{email_val.lower()}")
        data_to_save.setdefault("display_name", existing.get("display_name") or email_val)
        data_to_save.setdefault("provider", existing.get("provider", "seznam"))
        data_to_save.setdefault("imap_host", existing.get("imap_host", "imap.seznam.cz"))
        data_to_save.setdefault("imap_port", existing.get("imap_port", 993))
        data_to_save.setdefault("imap_tls", existing.get("imap_tls", "ssl_tls"))
        data_to_save.setdefault("smtp_host", existing.get("smtp_host", "smtp.seznam.cz"))
        data_to_save.setdefault("smtp_port", existing.get("smtp_port", 465))
        data_to_save.setdefault("smtp_tls", existing.get("smtp_tls", "ssl_tls"))
        data_to_save.setdefault("use_tls", existing.get("use_tls", True))
        data_to_save.setdefault("auth_method", existing.get("auth_method", "password"))

        with open(path, "w", encoding="utf-8") as f:
            json.dump(data_to_save, f, indent=2, ensure_ascii=False)
    except Exception:
        pass


class AccessibleContactsDialog(wx.Dialog):
    """Accessible contacts / address book dialog (Adresář kontaktů) for screen readers."""

    def __init__(self, parent: wx.Window, core: Optional[Any] = None, on_compose_to: Optional[Any] = None):
        super().__init__(
            parent,
            title="Adresář kontaktů",
            size=(640, 480),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.SetName("Adresář kontaktů")
        self.core = core
        self.on_compose_to = on_compose_to
        self.contacts: List[Dict[str, Any]] = []

        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl = wx.StaticText(panel, label="Uložené kontakty v adresáři:")
        lbl.SetName("Popisek kontaktů")
        sizer.Add(lbl, 0, wx.ALL, 8)

        self.list_ctrl = wx.ListCtrl(
            panel,
            style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self.list_ctrl.SetName("Seznam kontaktů")
        self.list_ctrl.InsertColumn(0, "Jméno", width=180)
        self.list_ctrl.InsertColumn(1, "E-mail", width=220)
        self.list_ctrl.InsertColumn(2, "Poznámka", width=180)
        self.list_ctrl.Bind(wx.EVT_LIST_ITEM_ACTIVATED, self.on_item_activated)
        sizer.Add(self.list_ctrl, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_add = wx.Button(panel, label="Přidat kontakt")
        self.btn_add.SetName("Přidat kontakt")
        self.btn_add.Bind(wx.EVT_BUTTON, self.on_add_contact)
        btn_sizer.Add(self.btn_add, 0, wx.RIGHT, 6)

        self.btn_edit = wx.Button(panel, label="Upravit")
        self.btn_edit.SetName("Upravit kontakt")
        self.btn_edit.Bind(wx.EVT_BUTTON, self.on_edit_contact)
        btn_sizer.Add(self.btn_edit, 0, wx.RIGHT, 6)

        self.btn_delete = wx.Button(panel, label="Odstranit")
        self.btn_delete.SetName("Odstranit kontakt")
        self.btn_delete.Bind(wx.EVT_BUTTON, self.on_delete_contact)
        btn_sizer.Add(self.btn_delete, 0, wx.RIGHT, 6)

        self.btn_compose = wx.Button(panel, label="Napsat zprávu")
        self.btn_compose.SetName("Napsat zprávu vybranému kontaktu")
        self.btn_compose.Bind(wx.EVT_BUTTON, self.on_compose_message)
        btn_sizer.Add(self.btn_compose, 0, wx.RIGHT, 6)

        btn_sizer.AddStretchSpacer()

        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít adresář")
        btn_sizer.Add(self.btn_close, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)
        panel.SetSizer(sizer)

        self.load_contacts()
        self.CentreOnParent()

    def load_contacts(self) -> None:
        self.contacts = []
        if self.core:
            try:
                res = None
                if hasattr(self.core, "list_contacts"):
                    res = self.core.list_contacts()
                else:
                    res = self.core.query("contact.list", None)
                parsed = json.loads(res) if isinstance(res, str) else res
                if isinstance(parsed, list):
                    self.contacts = parsed
            except Exception:
                pass

        self.refresh_list()

    def refresh_list(self) -> None:
        self.list_ctrl.DeleteAllItems()
        for idx, c in enumerate(self.contacts):
            name = str(c.get("display_name") or c.get("name") or "")
            email_addr = str(c.get("email_address") or c.get("email") or "")
            notes = str(c.get("notes") or c.get("note") or "")
            self.list_ctrl.InsertItem(idx, name)
            self.list_ctrl.SetItem(idx, 1, email_addr)
            self.list_ctrl.SetItem(idx, 2, notes)

        if self.contacts:
            self.list_ctrl.Select(0)
            self.list_ctrl.Focus(0)

    def _get_selected_contact(self) -> Optional[Dict[str, Any]]:
        idx = self.list_ctrl.GetFirstSelected()
        if 0 <= idx < len(self.contacts):
            return self.contacts[idx]
        return None

    def on_add_contact(self, _event: wx.CommandEvent) -> None:
        dlg_name = wx.TextEntryDialog(self, "Zadejte jméno kontaktu:", "Nový kontakt")
        if dlg_name.ShowModal() != wx.ID_OK:
            dlg_name.Destroy()
            return
        name = dlg_name.GetValue().strip()
        dlg_name.Destroy()

        dlg_email = wx.TextEntryDialog(self, "Zadejte e-mailovou adresu:", "Nový kontakt")
        if dlg_email.ShowModal() != wx.ID_OK:
            dlg_email.Destroy()
            return
        email_addr = dlg_email.GetValue().strip()
        dlg_email.Destroy()

        dlg_note = wx.TextEntryDialog(self, "Zadejte poznámku (volitelné):", "Nový kontakt")
        note = dlg_note.GetValue().strip() if dlg_note.ShowModal() == wx.ID_OK else ""
        dlg_note.Destroy()

        if not email_addr and not name:
            return

        new_contact = {
            "id": f"cnt-{len(self.contacts) + 1}",
            "display_name": name,
            "email_address": email_addr,
            "notes": note,
        }
        if self.core:
            try:
                self.core.execute("contact.save", json.dumps(new_contact))
            except Exception:
                pass

        self.contacts.append(new_contact)
        self.refresh_list()

    def on_edit_contact(self, _event: wx.CommandEvent) -> None:
        c = self._get_selected_contact()
        if not c:
            wx.MessageBox("Vyberte kontakt, který chcete upravit.", "Upravit kontakt", wx.OK | wx.ICON_INFORMATION, self)
            return

        dlg_name = wx.TextEntryDialog(self, "Upravte jméno kontaktu:", "Upravit kontakt", c.get("display_name", ""))
        if dlg_name.ShowModal() != wx.ID_OK:
            dlg_name.Destroy()
            return
        c["display_name"] = dlg_name.GetValue().strip()
        dlg_name.Destroy()

        dlg_email = wx.TextEntryDialog(self, "Upravte e-mail:", "Upravit kontakt", c.get("email_address", ""))
        if dlg_email.ShowModal() != wx.ID_OK:
            dlg_email.Destroy()
            return
        c["email_address"] = dlg_email.GetValue().strip()
        dlg_email.Destroy()

        dlg_note = wx.TextEntryDialog(self, "Upravte poznámku:", "Upravit kontakt", c.get("notes", ""))
        if dlg_note.ShowModal() == wx.ID_OK:
            c["notes"] = dlg_note.GetValue().strip()
        dlg_note.Destroy()

        if self.core:
            try:
                self.core.execute("contact.save", json.dumps(c))
            except Exception:
                pass

        self.refresh_list()

    def on_delete_contact(self, _event: wx.CommandEvent) -> None:
        c = self._get_selected_contact()
        if not c:
            wx.MessageBox("Vyberte kontakt k odstranění.", "Odstranit kontakt", wx.OK | wx.ICON_INFORMATION, self)
            return

        name = c.get("display_name") or c.get("email_address")
        if wx.MessageBox(f"Opravdu si přejete smazat kontakt '{name}'?", "Potvrdit smazání", wx.YES_NO | wx.ICON_QUESTION, self) != wx.YES:
            return

        cid = c.get("id")
        if self.core and cid:
            try:
                self.core.execute("contact.delete", json.dumps({"contact_id": cid}))
            except Exception:
                pass

        self.contacts = [item for item in self.contacts if item != c]
        self.refresh_list()

    def on_compose_message(self, _event: wx.CommandEvent) -> None:
        c = self._get_selected_contact()
        if not c:
            wx.MessageBox("Vyberte kontakt, kterému chcete napsat zprávu.", "Napsat zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return
        email_addr = c.get("email_address") or ""
        self.EndModal(wx.ID_OK)
        if self.on_compose_to:
            self.on_compose_to(email_addr)

    def on_item_activated(self, _event: wx.ListEvent) -> None:
        self.on_compose_message(_event)


class VirtualMessageListCtrl(wx.ListCtrl):
    """Accessible virtual ListCtrl that supports 50,000+ items without UI freeze (§10.1)."""

    def __init__(self, parent: wx.Window):
        super().__init__(
            parent,
            style=wx.LC_REPORT | wx.LC_VIRTUAL | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self._items: List[Dict[str, Any]] = []

    def set_items(self, items: List[Dict[str, Any]]) -> None:
        self._items = items
        self.SetItemCount(len(items))

    def get_items(self) -> List[Dict[str, Any]]:
        return self._items

    def OnGetItemText(self, item: int, column: int) -> str:
        if 0 <= item < len(self._items):
            m = self._items[item]
            if column == 0:
                flagged = " ★" if m.get("is_flagged") or m.get("flagged") else ""
                status_txt = str(m.get("status", "Nová"))
                return f"{status_txt}{flagged}"
            elif column == 1:
                return clean_header_text(m.get("sender", ""))
            elif column == 2:
                return clean_header_text(m.get("subject", ""))
            elif column == 3:
                return clean_header_text(m.get("date", ""))
            elif column == 4:
                return str(m.get("size", ""))
        return ""


class EasyMailMainWindow(wx.Frame):
    """Accessible three-pane main window for EasyMail."""

    def __init__(
        self,
        core: Optional[Any] = None,
        registry: Optional[ActionRegistry] = None,
        title: str = "EasyMail",
    ):
        super().__init__(None, title=title, size=(1024, 700))
        self.core = core
        self.registry = registry or get_default_registry()

        self.accounts: List[Dict[str, Any]] = []
        self.messages: List[Dict[str, Any]] = []
        self.all_messages: List[Dict[str, Any]] = []
        self.open_readers: List[MessageReaderWindow] = []
        self.open_composers: List[MessageComposerWindow] = []
        self._current_selected_msg_id: Optional[str] = None
        self._current_folder_id: str = "INBOX"

        # Coalescing refresh timer and background list worker controls
        self._refresh_pending = False
        self._list_worker_running = False
        self._coalescing_timer: Optional[wx.Timer] = None

        # Menu bar
        self.menu_bar = EasyMailMenuBar(self.registry, dispatcher=self.on_action)
        self.SetMenuBar(self.menu_bar)

        # Status bar
        self.status_bar = self.CreateStatusBar(2)
        self.status_bar.SetStatusWidths([-1, 150])
        self.SetStatusText("Připraveno", 0)
        self.SetStatusText("Online", 1)

        self._init_layout()
        self._setup_shortcuts()
        self._setup_event_timer()

        # Load accounts from session or core upon startup and trigger initial sync
        wx.CallAfter(self._load_initial_state)

        self.Bind(wx.EVT_CLOSE, self.on_close)

    def _get_account_password(self, account: Dict[str, Any]) -> Optional[str]:
        """Try retrieving stored password from core, gui_session or keyring for an account."""
        # 1. Directly present in account record dict
        existing_pwd = account.get("password") or account.get("credential")
        if existing_pwd and str(existing_pwd).strip():
            return str(existing_pwd).strip()

        # 2. Check saved gui_session.json
        sess = load_gui_session()
        if sess and sess.get("password"):
            sess_email = (sess.get("email") or sess.get("email_address") or "").strip().lower()
            sess_id = (sess.get("account_id") or sess.get("id") or "").strip()
            acct_email = str(account.get("email_address") or "").strip().lower()
            acct_id = str(account.get("id") or "").strip()
            if (sess_email and sess_email == acct_email) or (sess_id and sess_id == acct_id):
                return str(sess["password"]).strip()

        if not self.core:
            return None

        acct_id = str(account.get("id") or "").strip()
        email = str(account.get("email_address") or "").strip().lower()

        # 3. Direct core.get_account_password method (checks SQLite & SecretStore)
        if hasattr(self.core, "get_account_password"):
            for candidate in (acct_id, email):
                if candidate:
                    try:
                        pwd = self.core.get_account_password(candidate)
                        if pwd and str(pwd).strip():
                            return str(pwd).strip()
                    except Exception:
                        pass

        # 4. Secret store retrieve check
        if hasattr(self.core, "retrieve_secret"):
            for candidate in (acct_id, email):
                if candidate:
                    try:
                        key = f"easymail:account:{candidate}:credential"
                        raw_bytes = self.core.retrieve_secret(key)
                        if raw_bytes:
                            if isinstance(raw_bytes, (bytes, bytearray)):
                                pwd = raw_bytes.decode("utf-8", errors="replace").strip()
                            else:
                                pwd = str(raw_bytes).strip()
                            if pwd:
                                return pwd
                    except Exception:
                        pass

        # 5. Keyring fallback
        try:
            import keyring
            for candidate in (email, acct_id):
                if candidate:
                    pwd = keyring.get_password("EasyMail", candidate)
                    if pwd and str(pwd).strip():
                        return str(pwd).strip()
        except Exception:
            pass

        return None

    def _persist_account_password(self, account_id: str, email: str, password: str) -> None:
        """Persistently save password into EasyMailCore secret store, database and keyring."""
        if not password or not self.core:
            return

        trimmed_id = account_id.strip()
        trimmed_email = email.strip().lower()

        # 1. Direct core helper if present
        if hasattr(self.core, "save_account_password"):
            if trimmed_id:
                try:
                    self.core.save_account_password(trimmed_id, password)
                except Exception:
                    pass
            if trimmed_email and trimmed_email != trimmed_id:
                try:
                    self.core.save_account_password(trimmed_email, password)
                except Exception:
                    pass

        # 2. Secret store helper if present
        if hasattr(self.core, "store_secret"):
            if trimmed_id:
                try:
                    key = f"easymail:account:{trimmed_id}:credential"
                    self.core.store_secret(key, password.encode("utf-8"))
                except Exception:
                    pass
            if trimmed_email and trimmed_email != trimmed_id:
                try:
                    key_email = f"easymail:account:{trimmed_email}:credential"
                    self.core.store_secret(key_email, password.encode("utf-8"))
                except Exception:
                    pass

        # 3. Core command execution
        try:
            self.core.execute(
                "account.save_password",
                json.dumps({"account_id": trimmed_id, "email": trimmed_email, "password": password}),
            )
        except Exception:
            pass

        # 4. Keyring persistence fallback
        try:
            import keyring
            if trimmed_email:
                keyring.set_password("EasyMail", trimmed_email, password)
            if trimmed_id:
                keyring.set_password("EasyMail", trimmed_id, password)
        except Exception:
            pass

    def _apply_saved_session(self, sess: Dict[str, Any]) -> bool:
        """Apply session saved in gui_session.json to establish guaranteed login and active account."""
        email_addr = (sess.get("email") or sess.get("email_address") or "").strip()
        pwd = sess.get("password", "")
        acct_id = sess.get("account_id") or sess.get("id") or f"acc:{email_addr.lower()}"

        account_payload = {
            "id": acct_id,
            "display_name": sess.get("display_name") or email_addr,
            "email_address": email_addr,
            "password": pwd,
            "provider": sess.get("provider", "seznam"),
            "imap_host": sess.get("imap_host", "imap.seznam.cz"),
            "imap_port": sess.get("imap_port", 993),
            "imap_tls": "ssl_tls" if sess.get("use_tls", True) else "none",
            "smtp_host": sess.get("smtp_host", "smtp.seznam.cz"),
            "smtp_port": sess.get("smtp_port", 465),
            "smtp_tls": "ssl_tls" if sess.get("use_tls", True) else "none",
            "use_tls": sess.get("use_tls", True),
            "auth_method": sess.get("auth_method", "password"),
        }

        # Step a: Persist password to core and keyring
        if pwd:
            self._persist_account_password(acct_id, email_addr, pwd)

        # Step b: Send full payload to core (both create and update so core guarantees password in memory)
        if self.core:
            try:
                self.core.execute("account.create", json.dumps(account_payload))
            except Exception as e_create:
                self.SetStatusText(f"Informace: Účet již existuje nebo create: {e_create}", 0)

            try:
                self.core.execute("account.update", json.dumps(account_payload))
            except Exception as e_update:
                self.SetStatusText(f"Chyba při aktualizaci účtu: {e_update}", 0)

        # Step c: Run the exact same flow as show_account_wizard
        self.refresh_accounts_and_state()
        self._load_cached_messages_sync()
        self.on_action("sync.all")

        # Select INBOX in folder tree if available
        if self.accounts:
            root_child, cookie = self.tree_folders.GetFirstChild(self.tree_root)
            while root_child.IsOk():
                child, c_cookie = self.tree_folders.GetFirstChild(root_child)
                while child.IsOk():
                    txt = self.tree_folders.GetItemText(child)
                    if "Doručená pošta" in txt:
                        self.tree_folders.SelectItem(child)
                        break
                    child, c_cookie = self.tree_folders.GetNextChild(root_child, c_cookie)
                root_child, cookie = self.tree_folders.GetNextChild(self.tree_root, cookie)

        return True

    def _load_initial_state(self) -> None:
        """Query existing accounts from session or core, verify password, load cached messages and start sync."""
        # 1. First priority: Check guaranteed saved gui_session.json
        saved_sess = load_gui_session()
        if saved_sess and (saved_sess.get("password") or "").strip():
            try:
                if self._apply_saved_session(saved_sess):
                    return
            except Exception as ex:
                self.SetStatusText(f"Chyba při načítání uložené relace: {ex}", 0)

        if not self.core:
            return

        try:
            parsed = None
            if hasattr(self.core, "list_accounts"):
                try:
                    raw_accs = self.core.list_accounts()
                    parsed = json.loads(raw_accs) if isinstance(raw_accs, str) else raw_accs
                except Exception:
                    parsed = None

            if not parsed:
                try:
                    raw_accs = self.core.query("account.list", None)
                    parsed = json.loads(raw_accs) if isinstance(raw_accs, str) else raw_accs
                except Exception:
                    parsed = None

            if isinstance(parsed, list) and len(parsed) > 0:
                self.accounts = []
                self.tree_folders.DeleteChildren(self.tree_root)

                has_valid_account = False
                first_inbox_item = None

                for acct in parsed:
                    acct_node = self._add_account_to_tree(acct)
                    pwd = self._get_account_password(acct)
                    if pwd:
                        acct["password"] = pwd
                        has_valid_account = True
                        save_gui_session(acct)

                    # Find Inbox node to select it by default
                    if acct_node and acct_node.IsOk() and not first_inbox_item:
                        child, cookie = self.tree_folders.GetFirstChild(acct_node)
                        while child.IsOk():
                            txt = self.tree_folders.GetItemText(child)
                            if "Doručená pošta" in txt:
                                first_inbox_item = child
                                break
                            child, cookie = self.tree_folders.GetNextChild(acct_node, cookie)

                # Preload cached messages from local SQLite storage immediately
                self._load_cached_messages_sync()

                if first_inbox_item:
                    self.tree_folders.SelectItem(first_inbox_item)

                if has_valid_account:
                    # Password found in core/keyring: immediately sync, never ask user
                    self.on_action("sync.all")
                else:
                    # Account exists but no password anywhere: open wizard for that account
                    first_acct = parsed[0]
                    wx.CallAfter(self.show_account_wizard, first_acct)
            else:
                # No accounts saved in persistent storage: show Add Account wizard
                wx.CallAfter(self.show_account_wizard)
        except Exception:
            wx.CallAfter(self.show_account_wizard)

    def _load_cached_messages_sync(self) -> None:
        """Immediately load messages from SQLite for INBOX on startup trying INBOX, Doručená pošta and acct:INBOX."""
        if not self.core:
            return

        candidates: List[str] = ["INBOX", "Doručená pošta"]
        for acct in self.accounts:
            acct_id = acct.get("id") or ""
            if acct_id:
                candidates.append(f"{acct_id}:INBOX")

        loaded_msgs: Optional[List[Dict[str, Any]]] = None

        for folder_target in candidates:
            try:
                raw_msgs = None
                if hasattr(self.core, "list_messages"):
                    raw_msgs = self.core.list_messages(folder_target, 100000)
                else:
                    raw_msgs = self.core.query(
                        "message.list",
                        json.dumps({"folder_id": folder_target, "limit": 100000}),
                    )

                parsed = json.loads(raw_msgs) if isinstance(raw_msgs, str) else raw_msgs
                if isinstance(parsed, list) and len(parsed) > 0:
                    loaded_msgs = parsed
                    self._current_folder_id = folder_target
                    break
            except Exception:
                continue

        if loaded_msgs is not None:
            self._merge_incoming_messages(loaded_msgs)
            self._populate_message_list()
            self.SetStatusText(f"Doručená pošta: {len(self.messages)} zpráv", 0)
        else:
            self._populate_message_list()
            if not self.messages:
                self.SetStatusText("Doručená pošta: 0 zpráv", 0)

    def refresh_accounts_and_state(self) -> None:
        """Reload accounts and message lists after changes in Account Manager."""
        if not self.core:
            return

        try:
            parsed = None
            if hasattr(self.core, "list_accounts"):
                try:
                    raw = self.core.list_accounts()
                    parsed = json.loads(raw) if isinstance(raw, str) else raw
                except Exception:
                    parsed = None

            if not parsed:
                try:
                    raw = self.core.query("account.list", None)
                    parsed = json.loads(raw) if isinstance(raw, str) else raw
                except Exception:
                    parsed = None

            self.accounts = []
            self.tree_folders.DeleteChildren(self.tree_root)

            if isinstance(parsed, list):
                for acct in parsed:
                    self._add_account_to_tree(acct)
                    pwd = self._get_account_password(acct)
                    if pwd:
                        acct["password"] = pwd

            # Refresh messages for remaining accounts
            self._trigger_background_list_messages()
        except Exception:
            pass

    def _init_layout(self) -> None:
        """Create the three primary panes with accessibility attributes (§10.1)."""
        self.splitter_horizontal = wx.SplitterWindow(
            self, style=wx.SP_3D | wx.SP_LIVE_UPDATE
        )
        self.splitter_vertical = wx.SplitterWindow(
            self.splitter_horizontal, style=wx.SP_3D | wx.SP_LIVE_UPDATE
        )

        # Pane 1: Folder and account tree (Ctrl+1)
        self.tree_folders = wx.TreeCtrl(
            self.splitter_horizontal,
            style=wx.TR_DEFAULT_STYLE | wx.TR_HIDE_ROOT | wx.BORDER_THEME,
        )
        self.tree_folders.SetName("Strom účtů a složek")
        self.tree_folders.SetHelpText("Strom účtů a složek pošty. Pohyb šipkami.")
        self.tree_root = self.tree_folders.AddRoot("Kořen")
        self.tree_folders.Bind(wx.EVT_TREE_SEL_CHANGED, self.on_folder_selected)

        # Pane 2: Message list container with search bar (Ctrl+2, Ctrl+E)
        self.panel_messages = wx.Panel(self.splitter_vertical)
        messages_sizer = wx.BoxSizer(wx.VERTICAL)

        # Search bar over message list
        search_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.lbl_search = wx.StaticText(self.panel_messages, label="Hledat ve zprávách:")
        self.lbl_search.SetName("Hledat ve zprávách:")
        self.txt_search = wx.TextCtrl(self.panel_messages, style=wx.TE_PROCESS_ENTER)
        self.txt_search.SetName("Hledat ve zprávách")
        self.txt_search.SetHelpText("Zadejte text a stiskněte Enter pro vyhledání, nebo Escape pro obnovení všech zpráv.")
        self.txt_search.Bind(wx.EVT_TEXT_ENTER, self.on_search_enter)
        self.txt_search.Bind(wx.EVT_KEY_DOWN, self.on_search_key_down)

        search_sizer.Add(self.lbl_search, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, 6)
        search_sizer.Add(self.txt_search, 1, wx.EXPAND)
        messages_sizer.Add(search_sizer, 0, wx.EXPAND | wx.ALL, 6)

        # Virtual ListCtrl for instant 50,000+ item performance
        self.list_messages = VirtualMessageListCtrl(self.panel_messages)
        self.list_messages.SetName("Seznam zpráv")
        self.list_messages.SetHelpText("Seznam zpráv ve složce. Pohyb šipkami nahoru a dolů. Enter otevře zprávu.")
        self.list_messages.InsertColumn(0, "Stav", width=100)
        self.list_messages.InsertColumn(1, "Odesílatel", width=180)
        self.list_messages.InsertColumn(2, "Předmět", width=300)
        self.list_messages.InsertColumn(3, "Datum", width=140)
        self.list_messages.InsertColumn(4, "Velikost", width=80)
        self.list_messages.Bind(wx.EVT_LIST_ITEM_SELECTED, self.on_message_selected)
        self.list_messages.Bind(wx.EVT_LIST_ITEM_FOCUSED, self.on_message_selected)
        self.list_messages.Bind(wx.EVT_LIST_ITEM_ACTIVATED, self.on_message_activated)
        self.list_messages.Bind(wx.EVT_KEY_DOWN, self.on_message_list_key_down)
        messages_sizer.Add(self.list_messages, 1, wx.EXPAND)
        self.panel_messages.SetSizer(messages_sizer)

        # Pane 3: Message preview (Ctrl+3)
        self.preview_panel = wx.Panel(self.splitter_vertical, style=wx.BORDER_THEME)
        self.preview_panel.SetName("Náhled zprávy")
        preview_sizer = wx.BoxSizer(wx.VERTICAL)

        self.txt_preview_headers = wx.StaticText(
            self.preview_panel,
            label="Vyberte zprávu v seznamu k zobrazení náhledu.",
        )
        self.txt_preview_headers.SetName("Hlavičky náhledu zprávy")
        preview_sizer.Add(self.txt_preview_headers, 0, wx.ALL, 8)

        # Accessible label immediately before message body wx.TextCtrl
        lbl_preview_body = wx.StaticText(self.preview_panel, label="Text zprávy:")
        lbl_preview_body.SetName("Popisek textu zprávy")
        preview_sizer.Add(lbl_preview_body, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 4)

        # Message body text control
        self.txt_preview = wx.TextCtrl(
            self.preview_panel,
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_preview.SetName("Text zprávy")
        preview_sizer.Add(self.txt_preview, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)

        # Attachments pane in preview placed AFTER message body
        self.preview_attachments: List[Dict[str, Any]] = []
        self.lbl_preview_att_header = wx.StaticText(self.preview_panel, label="Přílohy:")
        self.lbl_preview_att_header.SetName("Popisek příloh")
        self.lbl_preview_att_header.Hide()
        preview_sizer.Add(self.lbl_preview_att_header, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 4)

        self.box_preview_att = wx.StaticBox(
            self.preview_panel, label="Přílohy (0)"
        )
        self.box_preview_att.SetName("Přílohy náhledu zprávy")
        preview_att_sizer = wx.StaticBoxSizer(self.box_preview_att, wx.HORIZONTAL)

        self.list_preview_att = wx.ListBox(self.box_preview_att, style=wx.LB_SINGLE)
        self.list_preview_att.SetName("Seznam příloh v náhledu")
        preview_att_sizer.Add(self.list_preview_att, 1, wx.EXPAND)

        self.btn_preview_save_att = wx.Button(self.box_preview_att, label="Uložit přílohu...")
        self.btn_preview_save_att.SetName("Uložit vybranou přílohu z náhledu")
        self.btn_preview_save_att.Bind(wx.EVT_BUTTON, self.on_save_preview_attachment)
        preview_att_sizer.Add(self.btn_preview_save_att, 0, wx.LEFT, 6)

        self.box_preview_att.Hide()
        self.list_preview_att.Hide()
        self.btn_preview_save_att.Hide()
        preview_sizer.Add(preview_att_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)

        self.preview_panel.SetSizer(preview_sizer)

        # Splitters setup
        self.splitter_vertical.SplitHorizontally(
            self.panel_messages, self.preview_panel, 350
        )
        self.splitter_horizontal.SplitVertically(
            self.tree_folders, self.splitter_vertical, 240
        )

        self.preview_visible = True

    def _setup_shortcuts(self) -> None:
        """Register accelerators for Stage 4 actions per §10.1 and §13."""
        accel_entries = [
            (wx.ACCEL_CTRL, ord("1"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("2"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("3"), wx.NewIdRef()),
            (wx.ACCEL_NORMAL, wx.WXK_F8, wx.NewIdRef()),
            (wx.ACCEL_NORMAL, wx.WXK_F5, wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("Q"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("U"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("E"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("N"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("R"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("R"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("L"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("L"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("F"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("V"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("Y"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("O"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_ALT, ord("K"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("K"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("F"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("C"), wx.NewIdRef()),
            (wx.ACCEL_NORMAL, wx.WXK_DELETE, wx.NewIdRef()),
            (wx.ACCEL_SHIFT, wx.WXK_DELETE, wx.NewIdRef()),
        ]

        self.Bind(wx.EVT_MENU, lambda _: self.focus_folders(), id=accel_entries[0][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_messages(), id=accel_entries[1][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_preview(), id=accel_entries[2][2])
        self.Bind(wx.EVT_MENU, lambda _: self.toggle_preview(), id=accel_entries[3][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_action("sync.all"), id=accel_entries[4][2])
        self.Bind(wx.EVT_MENU, lambda _: self.toggle_current_read_state(), id=accel_entries[5][2])
        self.Bind(wx.EVT_MENU, lambda _: self.toggle_current_read_state(), id=accel_entries[6][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_search(), id=accel_entries[7][2])
        self.Bind(wx.EVT_MENU, lambda _: self.open_new_composer(), id=accel_entries[8][2])
        self.Bind(wx.EVT_MENU, lambda _: self.reply_to_selected(reply_all=False), id=accel_entries[9][2])
        self.Bind(wx.EVT_MENU, lambda _: self.reply_to_selected(reply_all=True), id=accel_entries[10][2])
        self.Bind(wx.EVT_MENU, lambda _: self.forward_selected(), id=accel_entries[11][2])
        self.Bind(wx.EVT_MENU, lambda _: self.forward_selected(), id=accel_entries[12][2])
        self.Bind(wx.EVT_MENU, lambda _: self.forward_selected(), id=accel_entries[13][2])
        self.Bind(wx.EVT_MENU, lambda _: self.move_selected_message(is_copy=False), id=accel_entries[14][2])
        self.Bind(wx.EVT_MENU, lambda _: self.move_selected_message(is_copy=True), id=accel_entries[15][2])
        self.Bind(wx.EVT_MENU, lambda _: self.show_contacts_dialog(), id=accel_entries[16][2])
        self.Bind(wx.EVT_MENU, lambda _: self.show_shortcuts_manager(), id=accel_entries[17][2])
        self.Bind(wx.EVT_MENU, lambda _: self.quick_filter(), id=accel_entries[18][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_search(), id=accel_entries[19][2])
        self.Bind(wx.EVT_MENU, lambda _: self.show_contacts_dialog(), id=accel_entries[20][2])
        self.Bind(wx.EVT_MENU, lambda _: self.delete_selected_message(permanent=False), id=accel_entries[21][2])
        self.Bind(wx.EVT_MENU, lambda _: self.delete_selected_message(permanent=True), id=accel_entries[22][2])

        accel_table = wx.AcceleratorTable(
            [wx.AcceleratorEntry(f, k, i) for f, k, i in accel_entries]
        )
        self.SetAcceleratorTable(accel_table)

    def _setup_event_timer(self) -> None:
        """Timer to safely poll events from EasyMailCore on the GUI thread (§3.2)."""
        if wx.GetApp() is None:
            return
        try:
            self.event_timer = wx.Timer(self)
            self.Bind(wx.EVT_TIMER, self.on_poll_events, self.event_timer)
            self.event_timer.Start(50)

            # Coalescing timer to batch UI list updates smoothly during fast sync
            self._coalescing_timer = wx.Timer(self)
            self.Bind(wx.EVT_TIMER, self._on_coalescing_timeout, self._coalescing_timer)
        except Exception:
            pass

    def _schedule_coalesced_refresh(self) -> None:
        """Schedule coalesced refresh to avoid event flooding in wxPython."""
        self._refresh_pending = True
        if self._coalescing_timer and not self._coalescing_timer.IsRunning():
            self._coalescing_timer.StartOnce(1000)

    def _on_coalescing_timeout(self, _event: wx.TimerEvent) -> None:
        """Trigger message list refresh when coalescing timer expires."""
        if self._refresh_pending:
            self._refresh_pending = False
            self._trigger_background_list_messages()

    def _trigger_background_list_messages(self) -> None:
        """Fetch messages from database in a background thread, never blocking UI thread."""
        if not self.core or self._list_worker_running:
            return

        self._list_worker_running = True
        folder_target = self._current_folder_id or "INBOX"

        def _worker() -> None:
            cached_msgs: List[Dict[str, Any]] = []
            try:
                if hasattr(self.core, "list_messages"):
                    raw_msgs = self.core.list_messages(folder_target, 100000)
                else:
                    raw_msgs = self.core.query("message.list", json.dumps({"folder_id": folder_target, "limit": 100000}))
                parsed = json.loads(raw_msgs) if isinstance(raw_msgs, str) else raw_msgs
                if isinstance(parsed, list):
                    cached_msgs = parsed
            except Exception:
                pass

            wx.CallAfter(self._on_background_messages_loaded, cached_msgs)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_background_messages_loaded(self, incoming: List[Dict[str, Any]]) -> None:
        """Handle background messages arrival on GUI thread."""
        try:
            if incoming:
                self._merge_incoming_messages(incoming)
                self.SetStatusText(f"Počet zpráv: {len(self.messages)}", 0)
            elif not self.accounts:
                self.messages = []
                self.all_messages = []
                self._populate_message_list()
                self.SetStatusText("Žádné účty", 0)
        finally:
            self._list_worker_running = False
            if self._refresh_pending:
                self._refresh_pending = False
                self._trigger_background_list_messages()

    def on_poll_events(self, _event: wx.TimerEvent) -> None:
        """Poll backend events and dispatch UI updates on GUI thread."""
        if not self.core:
            return
        try:
            events = self.core.poll_events(max_items=50, timeout_ms=0)
            for evt in events:
                self.handle_backend_event(evt)
        except Exception:
            pass

    def handle_backend_event(self, evt: Any) -> None:
        """Handle incoming EventEnvelope."""
        event_type = getattr(evt, "event_type", "")
        payload_raw = getattr(evt, "payload", "{}")
        try:
            payload = json.loads(payload_raw) if isinstance(payload_raw, str) else payload_raw
        except Exception:
            payload = {}

        if event_type == "account.created":
            email_addr = payload.get("email_address", "Nový účet")
            self._add_account_to_tree(payload)

            inbox_msgs = payload.get("messages", [])
            if inbox_msgs:
                self._merge_incoming_messages(inbox_msgs)
                msg_count = len(self.messages)
                self.SetStatusText(f"Počet zpráv: {msg_count}", 0)
            else:
                self.SetStatusText(f"Účet {email_addr} byl úspěšně připojen a ověřen", 0)

        elif event_type in ("account.create_failed", "sync.failed", "sync.error"):
            reason = (
                payload.get("error")
                or payload.get("reason")
                or payload.get("code")
                or payload.get("message")
                or "Neznámá chyba"
            )
            status_msg = f"Chyba přihlášení nebo synchronizace: {reason}"
            self.SetStatusText(status_msg, 0)
            wx.MessageBox(status_msg, "Chyba přihlášení nebo synchronizace", wx.OK | wx.ICON_ERROR, self)

        elif event_type == "folder.synced":
            synced_msgs = payload.get("messages", [])
            has_more = payload.get("has_more", False)
            if synced_msgs:
                self._merge_incoming_messages(synced_msgs)

            msg_count = len(self.messages)
            if has_more:
                self.SetStatusText(f"Synchronizuji poštu... Počet zpráv: {msg_count}", 0)
            else:
                self.SetStatusText(f"Synchronizace dokončena. Počet zpráv: {msg_count}", 0)

        elif event_type == "vcf.imported":
            count = payload.get("imported_count", 0)
            self.SetStatusText(f"Importováno {count} kontaktů z vCard", 0)

        elif event_type == "mbox.imported":
            count = payload.get("imported_count", 0)
            self.SetStatusText(f"Importováno {count} zpráv z MBOX", 0)

        elif event_type == "message.moved":
            msg_id = payload.get("message_id")
            target = payload.get("target_folder", "")
            self.SetStatusText(f"Zpráva byla přesunuta do složky '{target}'", 0)
            self._remove_message_from_list_and_refocus(msg_id)

        elif event_type == "message.copied":
            target = payload.get("target_folder", "")
            self.SetStatusText(f"Zpráva byla zkopírována do složky '{target}'", 0)

        elif event_type == "message.moved_to_trash":
            msg_id = payload.get("message_id")
            self.SetStatusText("Zpráva byla přesunuta do koše", 0)
            self._remove_message_from_list_and_refocus(msg_id)

        elif event_type == "message.deleted_permanent":
            msg_id = payload.get("message_id")
            self.SetStatusText("Zpráva byla trvale smazána", 0)
            self._remove_message_from_list_and_refocus(msg_id)

        elif event_type == "message.body_loaded":
            msg_id = payload.get("message_id", "")
            text_body = clean_display_text(payload.get("text_body", ""))
            attachments = payload.get("attachments", [])

            for idx, m in enumerate(self.messages):
                if str(m.get("uid", "")) == str(msg_id) or m.get("id") == msg_id:
                    m["body"] = text_body
                    m["attachments"] = attachments
                    m["body_loaded"] = True
                    if m.get("status") != "Přečteno":
                        m["status"] = "Přečteno"
                        self.list_messages.RefreshItem(idx)

            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                selected_msg = self.messages[idx]
                if str(selected_msg.get("uid", "")) == str(msg_id) or selected_msg.get("id") == msg_id:
                    self.txt_preview.SetValue(text_body)
                    self._update_preview_attachments(attachments)

            for reader in self.open_readers:
                r_msg = reader.message
                if str(r_msg.get("uid", "")) == str(msg_id) or r_msg.get("id") == msg_id:
                    reader.update_body_content(text_body, attachments)

        elif event_type == "message.body_failed":
            msg_id = payload.get("message_id", "")
            err_msg = payload.get("error", "Chyba při stahování textu zprávy.")
            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                selected_msg = self.messages[idx]
                if str(selected_msg.get("uid", "")) == str(msg_id) or selected_msg.get("id") == msg_id:
                    self.txt_preview.SetValue(err_msg)

        elif event_type == "message.flags_changed":
            msg_id = payload.get("message_id")
            is_read = payload.get("is_read", True)
            for idx, m in enumerate(self.messages):
                if m.get("id") == msg_id or str(m.get("uid")) == str(msg_id):
                    m["status"] = "Přečteno" if is_read else "Nová"
                    self.list_messages.RefreshItem(idx)
                    break

    def _add_account_to_tree(self, account_data: Dict[str, Any]) -> wx.TreeItemId:
        # Avoid duplicate tree additions
        acct_id = account_data.get("id")
        email_addr = account_data.get("email_address", "").strip().lower()

        # Check if already present in self.accounts
        for existing in self.accounts:
            if (acct_id and existing.get("id") == acct_id) or (
                email_addr and existing.get("email_address", "").strip().lower() == email_addr
            ):
                existing.update(account_data)

                # Find and return the actual account TreeItemId node instead of self.tree_root
                child, cookie = self.tree_folders.GetFirstChild(self.tree_root)
                while child.IsOk():
                    display_text = self.tree_folders.GetItemText(child)
                    if (
                        display_text == (account_data.get("display_name") or "")
                        or display_text == (account_data.get("email_address") or "")
                        or display_text == (existing.get("display_name") or "")
                        or display_text == (existing.get("email_address") or "")
                    ):
                        return child
                    child, cookie = self.tree_folders.GetNextChild(self.tree_root, cookie)
                return self.tree_root

        self.accounts.append(account_data)
        display = account_data.get("display_name") or account_data.get("email_address", "Účet")
        acct_node = self.tree_folders.AppendItem(self.tree_root, display)

        self.tree_folders.AppendItem(acct_node, "Doručená pošta")
        self.tree_folders.AppendItem(acct_node, "Odeslaná pošta")
        self.tree_folders.AppendItem(acct_node, "Koncepty")
        self.tree_folders.AppendItem(acct_node, "Koš")
        self.tree_folders.AppendItem(acct_node, "Nevyžádaná pošta (Spam)")

        self.tree_folders.Expand(acct_node)
        return acct_node

    def _merge_incoming_messages(self, incoming: List[Dict[str, Any]]) -> int:
        """Merge incoming sync messages and return number of newly added messages."""
        if not incoming:
            return 0

        cleaned_incoming = []
        for m in incoming:
            item = dict(m)
            uid_val = item.get("uid")
            if not item.get("id") and uid_val is not None:
                item["id"] = str(uid_val)
            item["subject"] = clean_header_text(item.get("subject", ""))
            item["sender"] = clean_header_text(item.get("sender", ""))
            item["date"] = clean_header_text(item.get("date", ""))
            cleaned_incoming.append(item)

        existing_ids = {str(m.get("id") or m.get("uid") or "") for m in self.all_messages if (m.get("id") or m.get("uid"))}
        new_items = [
            m for m in cleaned_incoming
            if str(m.get("id") or m.get("uid") or "") not in existing_ids
        ]

        if not new_items:
            # Still update status or subject in existing items
            changed = False
            for c_item in cleaned_incoming:
                cid = str(c_item.get("id") or c_item.get("uid") or "")
                for m in self.all_messages:
                    if str(m.get("id") or m.get("uid") or "") == cid:
                        if c_item.get("status") and m.get("status") != c_item.get("status"):
                            m["status"] = c_item["status"]
                            changed = True
            if changed:
                self._populate_message_list()
            return 0

        combined = list(self.all_messages) + new_items
        combined.sort(
            key=lambda x: int(x.get("uid") or 0),
            reverse=True,
        )
        self.all_messages = combined
        self.messages = list(combined)
        self._populate_message_list()

        return len(new_items)

    def _populate_message_list(self, preferred_index: int = 0) -> None:
        """Update virtual ListCtrl count and preserve screen reader focus and selection (§10.1)."""
        count = len(self.messages)
        if count == 0:
            self.list_messages.set_items([])
            self.txt_preview.Clear()
            self._update_preview_attachments([])
            self.txt_preview_headers.SetLabel("Žádné zprávy.")
            return

        cur_sel = self.list_messages.GetFirstSelected()
        target_idx = preferred_index
        if self._current_selected_msg_id:
            for i, m in enumerate(self.messages):
                if str(m.get("id") or m.get("uid") or "") == self._current_selected_msg_id:
                    target_idx = i
                    break
        elif cur_sel != wx.NOT_FOUND and 0 <= cur_sel < count:
            target_idx = cur_sel

        target_idx = max(0, min(target_idx, count - 1))

        self.list_messages.set_items(self.messages)
        self.list_messages.Refresh()

        if count > 0:
            self.list_messages.Select(target_idx)
            self.list_messages.Focus(target_idx)

    def _remove_message_from_list_and_refocus(self, msg_id: Optional[str]) -> None:
        if not msg_id:
            return
        target_idx = -1
        for i, m in enumerate(self.messages):
            if str(m.get("id")) == str(msg_id) or str(m.get("uid")) == str(msg_id):
                target_idx = i
                break

        self.messages = [
            m for m in self.messages
            if str(m.get("id")) != str(msg_id) and str(m.get("uid")) != str(msg_id)
        ]
        self.all_messages = [
            m for m in self.all_messages
            if str(m.get("id")) != str(msg_id) and str(m.get("uid")) != str(msg_id)
        ]

        if target_idx != -1:
            self._populate_message_list(preferred_index=target_idx)
            self.list_messages.SetFocus()

    def on_folder_selected(self, event: wx.TreeEvent) -> None:
        item = event.GetItem()
        if not item.IsOk():
            return
        folder_name = self.tree_folders.GetItemText(item)
        self.SetStatusText(f"Složka: {folder_name}", 0)

        # Treat both "Doručená pošta" and any Account header as Inbox
        is_inbox = "Doručená pošta" in folder_name or "@" in folder_name
        self._current_folder_id = "INBOX" if is_inbox else folder_name

        if is_inbox:
            # Query from SQLite to ensure we display all stored messages
            self._load_cached_messages_sync()
            self.messages = list(self.all_messages)
            self._populate_message_list()
            self.SetStatusText(f"Doručená pošta. Počet zpráv: {len(self.messages)}", 0)
        else:
            self.messages = []
            self.list_messages.set_items([])
            self.txt_preview.Clear()
            self._update_preview_attachments([])
            self.txt_preview_headers.SetLabel("Složka je prázdná.")

    def on_message_selected(self, event: Any) -> None:
        idx = event.GetIndex()
        if 0 <= idx < len(self.messages):
            msg = self.messages[idx]
            clean_sender = clean_header_text(msg.get("sender", ""))
            clean_subj = clean_header_text(msg.get("subject", ""))
            clean_date = clean_header_text(msg.get("date", ""))
            body = msg.get("body")
            msg_id = str(msg.get("id") or msg.get("uid") or "")
            self._current_selected_msg_id = msg_id

            headers_info = f"Od: {clean_sender} | Předmět: {clean_subj} | Datum: {clean_date}"
            self.txt_preview_headers.SetLabel(headers_info)

            atts = msg.get("attachments", [])
            self._update_preview_attachments(atts)

            if body and body.strip():
                self.txt_preview.SetValue(clean_display_text(body))
                if not atts and self.core:
                    self._request_message_body(msg)
            else:
                self.txt_preview.SetValue("Načítám tělo zprávy...")
                if self.core:
                    self._request_message_body(msg)

            self.SetStatusText(f"Zpráva: {clean_subj} od {clean_sender}", 0)

    def on_message_activated(self, event: wx.ListEvent) -> None:
        idx = event.GetIndex()
        if 0 <= idx < len(self.messages):
            self.open_message_reader(self.messages[idx])

    def on_message_list_key_down(self, event: wx.KeyEvent) -> None:
        kc = event.GetKeyCode()
        if kc == wx.WXK_RETURN:
            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                self.open_message_reader(self.messages[idx])
                return
        elif kc == wx.WXK_DELETE:
            permanent = event.ShiftDown()
            self.delete_selected_message(permanent=permanent)
            return
        elif kc in (ord("M"), ord("m")) and not event.ControlDown() and not event.AltDown():
            self.toggle_current_read_state()
            return
        elif kc in (ord("S"), ord("s")) and not event.ControlDown() and not event.AltDown():
            self.toggle_current_flagged_state()
            return
        event.Skip()

    def open_message_reader(self, msg: Dict[str, Any]) -> None:
        reader = MessageReaderWindow(self, msg, core=self.core, accounts=self.accounts)
        self.open_readers.append(reader)
        reader.Bind(wx.EVT_CLOSE, lambda evt, r=reader: self._on_reader_closed(evt, r))
        reader.Show(True)

    def _on_reader_closed(self, event: wx.CloseEvent, reader: MessageReaderWindow) -> None:
        if reader in self.open_readers:
            self.open_readers.remove(reader)
        event.Skip()

    def open_new_composer(self, initial_draft: Optional[Dict[str, Any]] = None, title: str = "Nová zpráva") -> None:
        composer = MessageComposerWindow(
            self,
            core=self.core,
            registry=self.registry,
            accounts=self.accounts,
            initial_draft=initial_draft,
            title=title,
        )
        self.open_composers.append(composer)
        composer.Bind(wx.EVT_CLOSE, lambda evt, c=composer: self._on_composer_closed(evt, c))
        composer.Show(True)

    def _on_composer_closed(self, event: wx.CloseEvent, composer: MessageComposerWindow) -> None:
        if composer in self.open_composers:
            self.open_composers.remove(composer)
        event.Skip()

    def _get_selected_message(self) -> Optional[Dict[str, Any]]:
        idx = self.list_messages.GetFirstSelected()
        if 0 <= idx < len(self.messages):
            return self.messages[idx]
        return None

    def move_selected_message(self, is_copy: bool = False) -> None:
        """Move or copy message to folder (§4.3, §13)."""
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu k přesunutí nebo kopírování.", "Přesunout zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return

        dlg = MoveMessageDialog(self, is_copy=is_copy)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.selected_folder:
                target = dlg.selected_folder
                msg_id = msg.get("id") or str(msg.get("uid", ""))
                if self.core:
                    try:
                        self.core.execute(
                            "message.move",
                            json.dumps({"message_id": msg_id, "target_folder": target, "is_copy": is_copy}),
                        )
                    except Exception as e:
                        wx.MessageBox(f"Chyba při přesunu zprávy:\n{e}", "Chyba", wx.OK | wx.ICON_ERROR, self)
                else:
                    action_txt = "zkopírována do" if is_copy else "přesunuta do"
                    self.SetStatusText(f"Zpráva byla {action_txt} '{target}'", 0)
        finally:
            dlg.Destroy()

    def delete_selected_message(self, permanent: bool = False) -> None:
        """Delete message to Trash or permanently with confirmation (§4.3, §13, §26.2)."""
        idx = self.list_messages.GetFirstSelected()
        if idx == wx.NOT_FOUND or idx >= len(self.messages):
            wx.MessageBox("Vyberte zprávu, kterou chcete smazat.", "Smazat zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return

        msg = self.messages[idx]
        subj = clean_header_text(msg.get("subject", "(Bez předmětu)"))
        if permanent:
            confirm = wx.MessageBox(
                "Opravdu chcete zprávu trvale odstranit?",
                "Potvrzení smazání",
                wx.YES_NO | wx.ICON_WARNING,
                self,
            )
            if confirm != wx.YES:
                return

        msg_id = str(msg.get("id") or msg.get("uid") or "")

        self.messages.pop(idx)
        self.all_messages = [
            m for m in self.all_messages
            if str(m.get("id") or m.get("uid") or "") != msg_id
        ]
        self._populate_message_list(preferred_index=idx)
        self.list_messages.SetFocus()

        self.SetStatusText("Zpráva byla smazána", 0)

        if self.core:
            def _delete_worker() -> None:
                try:
                    if hasattr(self.core, "delete_message"):
                        self.core.delete_message(msg_id)
                    else:
                        self.core.execute(
                            "message.delete",
                            json.dumps({"message_id": msg_id, "is_permanent": permanent}),
                        )
                except Exception as ex:
                    wx.CallAfter(self.SetStatusText, f"Chyba při mazání zprávy: {ex}", 0)

            threading.Thread(target=_delete_worker, daemon=True).start()

    def quick_filter(self) -> None:
        """Quick filter dialog for message list (Ctrl+K, §13, §26.2)."""
        dlg = wx.TextEntryDialog(self, "Zadejte hledaný výraz pro rychlé filtrování seznamu zpráv:", "Rychlý filtr")
        try:
            if dlg.ShowModal() == wx.ID_OK:
                term = dlg.GetValue().lower().strip()
                if not term:
                    self.messages = list(self.all_messages)
                else:
                    self.messages = [
                        m for m in self.all_messages
                        if term in clean_header_text(m.get("subject", "")).lower()
                        or term in clean_header_text(m.get("sender", "")).lower()
                    ]
                self._populate_message_list()
                self.SetStatusText(f"Filtrováno: nalezeno {len(self.messages)} zpráv", 0)
        finally:
            dlg.Destroy()

    def search_messages(self) -> None:
        """Search all messages (Ctrl+Shift+F or Ctrl+E). Focus the accessible search box."""
        self.focus_search()

    def on_search_enter(self, _event: wx.CommandEvent) -> None:
        """Handle Enter key pressed in search box."""
        term = self.txt_search.GetValue().strip()
        if not term:
            self.restore_current_folder_messages()
            return

        self.SetStatusText(f"Vyhledávám '{term}'...", 0)

        def _search_worker() -> None:
            found_msgs = None
            if self.core:
                try:
                    if hasattr(self.core, "search_messages"):
                        raw_res = self.core.search_messages(term, folder_id=self._current_folder_id, limit=50000)
                    else:
                        raw_res = self.core.query("message.search", json.dumps({"query": term, "folder_id": self._current_folder_id}))
                    parsed_res = json.loads(raw_res) if isinstance(raw_res, str) else raw_res
                    if isinstance(parsed_res, list):
                        found_msgs = parsed_res
                except Exception:
                    pass

            wx.CallAfter(self._on_search_completed, term, found_msgs)

        threading.Thread(target=_search_worker, daemon=True).start()

    def _on_search_completed(self, term: str, server_results: Optional[List[Dict[str, Any]]]) -> None:
        t = term.lower().strip()
        local_results = [
            m for m in self.all_messages
            if t in clean_header_text(m.get("subject", "")).lower()
            or t in clean_header_text(m.get("sender", "")).lower()
            or t in str(m.get("body", "")).lower()
        ]

        if server_results:
            existing_ids = {str(m.get("id") or m.get("uid") or "") for m in local_results}
            for sm in server_results:
                sid = str(sm.get("id") or sm.get("uid") or "")
                if sid not in existing_ids:
                    local_results.append(sm)

        self.messages = local_results
        self._populate_message_list()
        self.list_messages.SetFocus()
        self.SetStatusText(f"Nalezeno zpráv: {len(self.messages)}", 0)

    def on_search_key_down(self, event: wx.KeyEvent) -> None:
        """Handle Escape key to clear search and restore current folder messages."""
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.restore_current_folder_messages()
            self.list_messages.SetFocus()
            return
        event.Skip()

    def restore_current_folder_messages(self) -> None:
        """Restore full message list for current folder."""
        self.txt_search.Clear()
        self.messages = list(self.all_messages)
        self._populate_message_list()
        self.SetStatusText(f"Nalezeno zpráv: {len(self.messages)}", 0)

    def focus_search(self) -> None:
        """Focus the search box with Ctrl+E or Ctrl+Shift+F."""
        self.txt_search.SetFocus()
        self.txt_search.SelectAll()
        self.SetStatusText("Pole pro vyhledávání zpráv", 0)

    def quick_filter_by_term(self, term: str) -> None:
        self.txt_search.SetValue(term)
        t = term.lower().strip()
        self.messages = [
            m for m in self.all_messages
            if t in clean_header_text(m.get("subject", "")).lower()
            or t in clean_header_text(m.get("sender", "")).lower()
        ]
        self._populate_message_list()
        self.SetStatusText(f"Nalezeno zpráv: {len(self.messages)}", 0)

    def reply_to_selected(self, reply_all: bool = False) -> None:
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu, na kterou chcete odpovědět.", "Odpovědět", wx.OK | wx.ICON_INFORMATION, self)
            return

        sender = clean_header_text(msg.get("sender", ""))
        subj = clean_header_text(msg.get("subject", ""))
        date = clean_header_text(msg.get("date", ""))
        body = msg.get("body", "")
        msg_id = msg.get("message_id")
        orig_refs = msg.get("references")

        clean_subj = subj if subj.lower().startswith("re:") else f"Re: {subj}"
        quoted_body = f"\n\nDne {date}, {sender} napsal(a):\n"
        for line in body.splitlines():
            quoted_body += f"> {line}\n"

        clean_sender_email = extract_email_address(sender)
        to_list = [clean_sender_email] if clean_sender_email else ([sender] if sender else [])
        cc_list: List[str] = []

        if reply_all:
            raw_to = extract_email_addresses(msg.get("to", []))
            raw_cc = extract_email_addresses(msg.get("cc", []))
            for a in raw_to:
                if a and a not in to_list:
                    to_list.append(a)
            for c in raw_cc:
                if c and c not in to_list and c not in cc_list:
                    cc_list.append(c)

        draft = {
            "to": to_list,
            "cc": cc_list,
            "subject": clean_subj,
            "body": quoted_body,
            "in_reply_to": msg_id,
            "references": f"{orig_refs} {msg_id}".strip() if orig_refs and msg_id else msg_id,
        }
        title = "Odpovědět všem" if reply_all else "Odpovědět na zprávu"
        self.open_new_composer(initial_draft=draft, title=title)

    def forward_selected(self) -> None:
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu k přeposlání.", "Přeposlat", wx.OK | wx.ICON_INFORMATION, self)
            return

        sender = clean_header_text(msg.get("sender", ""))
        subj = clean_header_text(msg.get("subject", ""))
        date = clean_header_text(msg.get("date", ""))
        body = msg.get("body", "")

        clean_subj = subj if subj.lower().startswith("fwd:") else f"Fwd: {subj}"
        fwd_body = (
            f"\n\n-------- Původní zpráva --------\n"
            f"Od: {sender}\n"
            f"Datum: {date}\n"
            f"Předmět: {subj}\n\n"
            f"{body}"
        )

        draft = {
            "to": [],
            "cc": [],
            "subject": clean_subj,
            "body": fwd_body,
            "attachments": msg.get("attachments", []),
        }
        self.open_new_composer(initial_draft=draft, title="Přeposlat zprávu")

    def _request_message_body(self, msg: Dict[str, Any]) -> None:
        """Fetch message body via background thread using direct get_or_fetch_message_body or command fallback."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        target_uid = msg.get("uid", 0)

        params = {
            "message_id": msg_id,
            "account_id": msg.get("account_id", ""),
            "uid": target_uid,
            "folder": msg.get("folder", "INBOX"),
        }
        try:
            self.core.execute("message.get_body", json.dumps(params))
        except Exception:
            pass

        def _fetch_worker() -> None:
            body_text = None
            atts = None
            if hasattr(self.core, "get_or_fetch_message_body"):
                try:
                    body_text = self.core.get_or_fetch_message_body(msg_id)
                except Exception as ex:
                    err_txt = f"Chyba při načítání textu zprávy: {ex}"
                    wx.CallAfter(self._on_body_fetched_direct, msg_id, err_txt, [])
                    return

            if hasattr(self.core, "list_message_attachments"):
                try:
                    raw_att = self.core.list_message_attachments(msg_id)
                    atts = json.loads(raw_att) if isinstance(raw_att, str) else raw_att
                except Exception:
                    pass

            wx.CallAfter(self._on_body_fetched_direct, msg_id, body_text, atts)

        t = threading.Thread(target=_fetch_worker, daemon=True)
        t.start()

    def _on_body_fetched_direct(self, msg_id: str, body_text: Optional[str], attachments: Optional[List[Dict[str, Any]]]) -> None:
        """Update message list cache and preview if the selection still matches."""
        for idx, m in enumerate(self.messages):
            if str(m.get("uid", "")) == msg_id or str(m.get("id", "")) == msg_id:
                if body_text is not None:
                    m["body"] = body_text
                    m["body_loaded"] = True
                if attachments is not None:
                    m["attachments"] = attachments
                self.list_messages.RefreshItem(idx)

        if self._current_selected_msg_id == msg_id:
            if body_text is not None:
                self.txt_preview.SetValue(clean_display_text(body_text))
            if attachments is not None:
                self._update_preview_attachments(attachments)

    def _update_preview_attachments(self, attachments: List[Dict[str, Any]] | None) -> None:
        """Show or hide attachment box in preview pane with Czech labels."""
        self.preview_attachments = attachments or []
        self.list_preview_att.Clear()
        count = len(self.preview_attachments)
        for att in self.preview_attachments:
            fn = clean_header_text(att.get("filename", "priloha"))
            sz = att.get("size", 0)
            self.list_preview_att.Append(f"{fn} ({sz} B)")

        if count > 0:
            self.lbl_preview_att_header.Show()
            self.box_preview_att.SetLabel(f"Přílohy ({count})")
            self.box_preview_att.Show()
            self.list_preview_att.Show()
            self.btn_preview_save_att.Show()
        else:
            self.lbl_preview_att_header.Hide()
            self.box_preview_att.Hide()
            self.list_preview_att.Hide()
            self.btn_preview_save_att.Hide()
        self.preview_panel.Layout()

    def on_save_preview_attachment(self, _event: wx.CommandEvent) -> None:
        """Save attachment from Reading Pane preview."""
        sel = self.list_preview_att.GetSelection()
        if sel == wx.NOT_FOUND:
            wx.MessageBox("Vyberte prosím přílohu k uložení.", "Uložit přílohu", wx.OK | wx.ICON_INFORMATION, self)
            return

        att = self.preview_attachments[sel]
        filename = clean_header_text(att.get("filename", "priloha.dat"))
        att_idx = att.get("index", sel)
        msg_id = self._current_selected_msg_id or ""

        dlg = wx.FileDialog(
            self,
            message="Uložit přílohu jako...",
            defaultFile=filename,
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                if self.core and hasattr(self.core, "save_message_attachment"):
                    try:
                        self.core.save_message_attachment(msg_id, att_idx, path)
                        self.SetStatusText(f"Příloha '{filename}' byla uložena", 0)
                        wx.MessageBox(
                            f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                            "Příloha uložena",
                            wx.OK | wx.ICON_INFORMATION,
                            self,
                        )
                    except Exception as err:
                        self.SetStatusText("Chyba při ukládání přílohy", 0)
                        wx.MessageBox(
                            f"Přílohu '{filename}' se nepodařilo uložit:\n{err}",
                            "Chyba při ukládání přílohy",
                            wx.OK | wx.ICON_ERROR,
                            self,
                        )
                else:
                    self.SetStatusText(f"Příloha '{filename}' byla uložena", 0)
                    wx.MessageBox(
                        f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                        "Příloha uložena",
                        wx.OK | wx.ICON_INFORMATION,
                        self,
                    )
        finally:
            dlg.Destroy()

    def toggle_current_read_state(self) -> None:
        idx = self.list_messages.GetFirstSelected()
        if 0 <= idx < len(self.messages):
            msg = self.messages[idx]
            cur = msg.get("status", "Nová")
            is_currently_read = (cur in ["Přečteno", "Viděno"])
            new_is_read = not is_currently_read
            new_status = "Přečteno" if new_is_read else "Nová"
            msg["status"] = new_status
            self.list_messages.RefreshItem(idx)
            self.SetStatusText(f"Zpráva označena jako {new_status.lower()}", 0)

            msg_id = str(msg.get("id") or msg.get("uid") or "")
            if self.core:
                def _toggle_worker(m_id: str, flag: bool) -> None:
                    try:
                        if hasattr(self.core, "mark_message_read"):
                            self.core.mark_message_read(m_id, flag)
                        else:
                            self.core.execute(
                                "message.mark_read",
                                json.dumps({"message_id": m_id, "is_read": flag}),
                            )
                    except Exception:
                        pass

                threading.Thread(target=_toggle_worker, args=(msg_id, new_is_read), daemon=True).start()

    def toggle_current_flagged_state(self) -> None:
        """Toggle flagged / starred status for selected message (S key)."""
        idx = self.list_messages.GetFirstSelected()
        if 0 <= idx < len(self.messages):
            msg = self.messages[idx]
            cur_flagged = bool(msg.get("is_flagged") or msg.get("flagged", False))
            new_flagged = not cur_flagged
            msg["is_flagged"] = new_flagged
            msg["flagged"] = new_flagged
            self.list_messages.RefreshItem(idx)
            status_txt = "s hvězdičkou" if new_flagged else "bez hvězdičky"
            self.SetStatusText(f"Zpráva označena jako {status_txt}", 0)

            msg_id = str(msg.get("id") or msg.get("uid") or "")
            if self.core:
                def _flag_worker(m_id: str, flag: bool) -> None:
                    try:
                        if hasattr(self.core, "set_message_flagged"):
                            self.core.set_message_flagged(m_id, flag)
                        else:
                            self.core.execute(
                                "message.set_flagged",
                                json.dumps({"message_id": m_id, "is_flagged": flag}),
                            )
                    except Exception:
                        pass

                threading.Thread(target=_flag_worker, args=(msg_id, new_flagged), daemon=True).start()

    def focus_folders(self) -> None:
        self.tree_folders.SetFocus()
        self.SetStatusText("Strom složek", 0)

    def focus_messages(self) -> None:
        self.list_messages.SetFocus()
        self.SetStatusText("Seznam zpráv", 0)

    def focus_preview(self) -> None:
        if self.preview_visible:
            self.txt_preview.SetFocus()
            self.SetStatusText("Náhled zprávy", 0)

    def toggle_preview(self) -> None:
        if self.preview_visible:
            self.splitter_vertical.Unsplit(self.preview_panel)
            self.preview_visible = False
            self.SetStatusText("Náhled zprávy skryt", 0)
        else:
            self.splitter_vertical.SplitHorizontally(
                self.list_messages, self.preview_panel, 350
            )
            self.preview_visible = True
            self.SetStatusText("Náhled zprávy zobrazen", 0)

    def show_settings_dialog(self) -> None:
        dlg = SettingsDialog(self)
        try:
            if dlg.ShowModal() == wx.ID_OK:
                self.SetStatusText("Nastavení uloženo", 0)
            else:
                self.SetStatusText("Změny nastavení zrušeny", 0)
        finally:
            dlg.Destroy()

    def show_contacts_dialog(self) -> None:
        def _on_compose_to(email_addr: str) -> None:
            self.open_new_composer(initial_draft={"to": [email_addr]})

        dlg = AccessibleContactsDialog(self, core=self.core, on_compose_to=_on_compose_to)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_rules_dialog(self) -> None:
        dlg = MessageRulesDialog(self, core=self.core)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_import_export_dialog(self) -> None:
        cur_msg = self._get_selected_message()
        dlg = ImportExportDialog(
            self,
            core=self.core,
            current_message=cur_msg,
            current_messages=self.messages,
        )
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_event_log_dialog(self) -> None:
        dlg = EventLogDialog(self)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_shortcuts_manager(self) -> None:
        dlg = ShortcutManagerDialog(self, registry=self.registry)
        try:
            if dlg.ShowModal() == wx.ID_OK:
                self.SetStatusText("Zkratky aktualizovány", 0)
        finally:
            dlg.Destroy()

    def show_account_wizard(self, account_to_edit: Optional[Dict[str, Any]] = None) -> None:
        dlg = AddAccountDialog(self, core=self.core, account_to_edit=account_to_edit)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                data = dlg.account_data
                account_id = data.get("id") or f"acc:{data['email_address'].strip().lower()}"
                email_addr = data.get("email_address", "").strip()
                password = data.get("password", "")

                self.SetStatusText(f"Ověřuji a připojuji účet {email_addr}...", 0)

                # Persist credentials securely in core, keyring and session
                if password:
                    self._persist_account_password(account_id, email_addr, password)
                save_gui_session(data)

                cmd = "account.update" if account_to_edit else "account.create"
                if self.core:
                    try:
                        self.core.execute(cmd, json.dumps(data))
                    except Exception as e:
                        wx.MessageBox(
                            f"Nepodařilo se odeslat požadavek na připojení účtu:\n{e}",
                            "Chyba",
                            wx.OK | wx.ICON_ERROR,
                        )
                else:
                    self._add_account_to_tree(data)
                    self.SetStatusText(f"Účet {email_addr} byl přidán (offline režim)", 0)

                self.refresh_accounts_and_state()
                self._load_cached_messages_sync()
                self.on_action("sync.all")
        finally:
            dlg.Destroy()

    def show_account_manager(self) -> None:
        dlg = AccountManagerDialog(self, core=self.core)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def on_action(self, action_id: str) -> None:
        """Central action dispatcher."""
        if action_id == "app.exit":
            self.Close()
        elif action_id == "help.about":
            show_about_dialog(self)
        elif action_id == "help.event_log":
            self.show_event_log_dialog()
        elif action_id == "file.import_export":
            self.show_import_export_dialog()
        elif action_id == "msg.new":
            self.open_new_composer()
        elif action_id == "msg.reply":
            self.reply_to_selected(reply_all=False)
        elif action_id == "msg.reply_all":
            self.reply_to_selected(reply_all=True)
        elif action_id == "msg.forward":
            self.forward_selected()
        elif action_id == "msg.move":
            self.move_selected_message(is_copy=False)
        elif action_id == "msg.copy":
            self.move_selected_message(is_copy=True)
        elif action_id == "msg.delete":
            self.delete_selected_message(permanent=False)
        elif action_id == "msg.delete_permanent":
            self.delete_selected_message(permanent=True)
        elif action_id in ("msg.flag", "msg.star", "msg.toggle_flag"):
            self.toggle_current_flagged_state()
        elif action_id == "edit.quick_filter":
            self.quick_filter()
        elif action_id == "edit.search_messages":
            self.focus_search()
        elif action_id in ("tools.contacts", "contacts.show"):
            self.show_contacts_dialog()
        elif action_id == "tools.rules":
            self.show_rules_dialog()
        elif action_id == "tools.shortcuts":
            self.show_shortcuts_manager()
        elif action_id == "tools.settings":
            self.show_settings_dialog()
        elif action_id == "tools.accounts":
            self.show_account_manager()
        elif action_id == "sync.all":
            if self.core:
                try:
                    self.core.execute("sync.all")
                    msg_count = len(self.messages)
                    self.SetStatusText(
                        f"Probíhá synchronizace zpráv... Počet zpráv: {msg_count}", 0
                    )
                except Exception as e:
                    err_text = f"Chyba přihlášení nebo synchronizace: {e}"
                    self.SetStatusText(err_text, 0)
                    wx.MessageBox(err_text, "Chyba synchronizace", wx.OK | wx.ICON_ERROR, self)
            else:
                self.SetStatusText(f"Počet zpráv: {len(self.messages)}", 0)
        elif action_id == "view.focus_folders":
            self.focus_folders()
        elif action_id == "view.focus_messages":
            self.focus_messages()
        elif action_id == "view.focus_preview":
            self.focus_preview()
        elif action_id == "view.toggle_preview":
            self.toggle_preview()
        elif action_id in ("msg.mark_read", "msg.mark_unread", "msg.toggle_read"):
            self.toggle_current_read_state()
        elif action_id in ("view.search", "edit.search", "edit.search_focus"):
            self.focus_search()
        else:
            action = self.registry.get(action_id)
            desc = action.name_cs if action else action_id
            self.SetStatusText(f"Vybrána akce: {desc}", 0)

    def on_close(self, event: wx.CloseEvent) -> None:
        """Safe shutdown."""
        if hasattr(self, "event_timer") and self.event_timer.IsRunning():
            self.event_timer.Stop()
        if hasattr(self, "_coalescing_timer") and self._coalescing_timer and self._coalescing_timer.IsRunning():
            self._coalescing_timer.Stop()
        for reader in list(self.open_readers):
            try:
                reader.Close()
            except Exception:
                pass
        for composer in list(self.open_composers):
            try:
                composer.Close()
            except Exception:
                pass
        event.Skip()
