"""Main application window per specification sections 10, 11, 13, 14, 15, 26 and 27.

Layout:
  1. Folder and account tree (Ctrl+1)
  2. Message list (Ctrl+2) using virtual ListCtrl for non-blocking 5,000+ item performance
  3. Message preview (Ctrl+3, toggle F8)
  4. Separate Message Reader Window (Enter/Escape)
  5. Message Composer Window (Ctrl+N, Ctrl+R, Ctrl+Shift+R, Ctrl+L)
  6. Stage 4 & 5 Productivity Dialogs (Contacts, Move/Copy, Rules, Event Log, Shortcuts, Import/Export)
"""

import datetime
import email.header
import email.utils
import json
import re
import threading
import time
from typing import Any, Dict, List, Optional
import wx

from easymail.ui.a11y_controls import folder_tree_class, report_list_class

from easymail.actions.registry import ActionRegistry, ActionScope, get_default_registry
from easymail.ui.account_manager_dialog import AccountManagerDialog
from easymail.ui.account_wizard import (
    AddAccountDialog,
    get_gui_session_path,
    strip_secrets,
)
from easymail.ui import sounds
from easymail.ui.columns_dialog import DEFAULT_COLUMNS, MESSAGE_COLUMNS, list_header, normalize_columns
from easymail.ui.composer_window import (
    MessageComposerWindow,
    extract_email_address,
    extract_email_addresses,
)
from easymail.ui.event_log_dialog import EventLog, EventLogDialog
from easymail.ui.import_export_dialog import ImportExportDialog
from easymail.ui.main_actions import (
    READ_TEXT,
    UNREAD_TEXT,
    MainWindowActions,
    account_label,
    is_starred,
    is_unread,
    message_timestamp,
    read_state_from_flags,
    set_read_state,
    set_star_state,
    attachments_from_content_type,
    set_attachment_state,
    take_flag_state,
)
from easymail.ui.menu import EasyMailMenuBar, show_about_dialog
from easymail.ui.move_dialog import MoveMessageDialog, folder_label
from easymail.ui.reader_window import MessageReaderWindow, clean_display_text, clean_header_text
from easymail.ui.rules_dialog import MessageRulesDialog
from easymail.ui.settings_dialog import SettingsDialog
from easymail.ui.shortcut_manager_dialog import ShortcutManagerDialog
from easymail.ui.shortcuts import accelerator_entries
from easymail.settings import BY_KEY, Settings, keybinding_rows, load_keybindings


def czech_count(n: int, one: str, few: str, many: str) -> str:
    """`n` with the correct Czech plural form (1 / 2–4 / 0, 5+)."""
    if n == 1:
        return f"{n} {one}"
    if 2 <= n <= 4:
        return f"{n} {few}"
    return f"{n} {many}"


# Outbox states (§7.1) as shown to the user; never conveyed by icon or colour alone.
OUTBOX_STATE_LABELS = {
    "QUEUED": "Čeká na odeslání",
    "SENDING": "Odesílá se",
    "SENT": "Odesláno",
    "FAILED_RETRYABLE": "Chyba, zkusí se znovu",
    "FAILED_PERMANENT": "Neodesláno",
    "CANCELLED": "Odeslání zrušeno",
    "DELIVERY_UNKNOWN": "Nejisté doručení",
}

# Outbox states in which the message may still reach (or already reached) the server.
OUTBOX_ACTIVE_STATES = ("QUEUED", "SENDING", "FAILED_RETRYABLE", "DELIVERY_UNKNOWN")


def outbox_state_explanation(item: Dict[str, Any]) -> str:
    """What a queue state means for the user, including the last error (§7.1, §7.2)."""
    state = str(item.get("status") or "")
    error = str(item.get("last_error") or "").strip()
    texts = {
        "QUEUED": "Zpráva je uložena a čeká na odeslání. Dokud odesílání nezačne, lze ho zrušit.",
        "SENDING": "Zpráva se právě odesílá. Odeslání už nelze zrušit.",
        "SENT": "Server potvrdil přijetí zprávy.",
        "FAILED_RETRYABLE": "Odeslání se dočasně nezdařilo; aplikace to zkusí znovu automaticky"
        + (f" ({format_local_timestamp(item.get('next_retry_at') or '')})." if item.get("next_retry_at") else "."),
        "FAILED_PERMANENT": "Zprávu se nepodařilo odeslat a automaticky se již neodešle.",
        "CANCELLED": "Odeslání bylo zrušeno dříve, než začalo. Zpráva nebyla odeslána; text zůstal v Konceptech.",
        "DELIVERY_UNKNOWN": "Spojení se přerušilo po předání zprávy serveru. Server ji mohl přijmout, i když to "
        "nepotvrdil. Aplikace ji znovu neodešle sama: zkontrolujte složku Odeslaná pošta nebo se zeptejte "
        "příjemce, než ji odešlete znovu.",
    }
    text = texts.get(state, state)
    attempts = int(item.get("attempt_count") or 0)
    if attempts:
        text += f"\nPočet pokusů o odeslání: {attempts}."
    if error and state != "SENT":
        text += f"\nPoslední chyba: {error}"
    return text


REMOTE_ERROR_TEXTS = {
    "folder.trash_not_found": "Na serveru nebyl nalezen koš. Nic nebylo smazáno; zprávu lze smazat trvale klávesami Shift+Delete.",
    "message.already_in_trash": "Zpráva už je v koši. Trvale ji smažete klávesami Shift+Delete.",
    "imap.expunge_unsafe": "Server neumí bezpečně trvale smazat jen tuto jednu zprávu a ve složce jsou další zprávy "
    "označené ke smazání. Aby nebyly smazány i ony, nic se nesmazalo.",
    "imap.result_unknown": "Spojení se serverem se přerušilo a není jisté, zda server operaci provedl. "
    "Stav ověří příští synchronizace (F5).",
    "message.same_folder": "Zpráva už je v této složce.",
    "folder.invalid_name": "Název složky je prázdný nebo obsahuje nepovolené znaky.",
    "folder.no_hierarchy": "Server nepodporuje podsložky; složku lze vytvořit jen na nejvyšší úrovni.",
    "folder.no_subfolders": "Do této složky nelze na serveru vkládat podsložky.",
    "folder.name_contains_delimiter": "Název obsahuje znak, kterým server odděluje složky. Zvolte jiný název.",
    "imap.create_failed": "Server složku nevytvořil (složka se stejným názvem možná už existuje).",
    "imap.delete_folder_failed": "Server složku nesmazal. Zkuste to znovu, nebo zkontrolujte, zda složka ještě existuje.",
    "imap.rename_folder_failed": "Server složku nepřejmenoval (složka s tímto názvem možná už existuje).",
    "folder.special": "Speciální složky (Doručená, Odeslaná, Koš, Nevyžádaná pošta, Koncepty) nelze přejmenovat ani smazat.",
    "folder.has_subfolders": "Složka obsahuje podsložky. Nejdříve je přesuňte nebo smažte.",
    "folder.cannot_delete": "Tuto složku nelze smazat.",
    "folder.cannot_rename": "Tuto složku nelze přejmenovat.",
    "account.not_found": "Účet zprávy není nastaven.",
    "message.invalid_uid": "Zpráva nemá na serveru platný identifikátor; nejdříve spusťte synchronizaci (F5).",
    "folder.unknown_mailbox": "Složka zprávy na serveru není známá; nejdříve spusťte synchronizaci (F5).",
    "pop3.no_server_folders": "Účet POP3 nemá na serveru složky; přesouvat zprávy ani spravovat složky na serveru "
    "nelze. Zpráva zůstala, kde byla.",
    "pop3.message_gone": "Zpráva už na serveru POP3 není (smazal ji jiný program). Místní kopie hlavičky zůstala.",
    "pop3.unknown_message": "Zprávu z účtu POP3 nelze najít; spusťte synchronizaci (F5) a zkuste to znovu.",
}


def pending_flags_text(report: Dict[str, Any]) -> str:
    """What happened to read/star changes made offline, once online again (§6.4)."""
    applied, already = int(report.get("applied") or 0), int(report.get("already") or 0)
    failed, remaining = int(report.get("failed") or 0), int(report.get("remaining") or 0)
    conflicts = [c for c in report.get("conflicts") or [] if isinstance(c, dict)]
    text = f"Na server bylo odesláno {applied} změn stavu zpráv provedených offline."
    if already:
        text += f" {already} změn už na serveru bylo (provedl je jiný program nebo zařízení)."
    if conflicts:
        subjects = ", ".join(f"„{c.get('subject') or 'bez předmětu'}“" for c in conflicts[:5])
        more = f" a další ({len(conflicts) - 5})" if len(conflicts) > 5 else ""
        text += (f" {len(conflicts)} zpráv mezitím jiný program nebo zařízení smazal či přesunul, "
                 f"jejich změnu nelze provést: {subjects}{more}.")
    if failed:
        text += f" {failed} změn server nepřijal."
    if remaining:
        text += f" Čeká ještě {remaining} změn (bez připojení nebo přihlášení)."
    return text


def remote_error_text(error: Exception) -> str:
    """Readable text for a failed server operation, from the stable error key (§3.5)."""
    key = str(getattr(error, "message_key", "") or "")
    code = str(getattr(error, "code", "") or "")
    if key in REMOTE_ERROR_TEXTS:
        return REMOTE_ERROR_TEXTS[key]
    if code in ("AUTH_REQUIRED", "AUTH_REJECTED", "TOKEN_EXPIRED"):
        return "Přihlášení k serveru se nezdařilo. Přihlaste se k účtu znovu ve Správě účtů."
    if code == "NETWORK_UNAVAILABLE":
        return "Server není dostupný. Zkontrolujte připojení k internetu."
    if code == "TLS_VALIDATION_FAILED":
        return "Zabezpečené spojení se serverem se nepodařilo ověřit; operace nebyla provedena."
    return f"Server operaci odmítl ({code or 'chyba'}: {key or error})."


def folder_message_key(remote_name: str) -> str:
    """Id key of a message in an on-demand folder (same as the core's)."""
    return "M" + remote_name.encode("utf-8").hex()


def id_folder_key(message_id: str) -> str:
    parts = message_id.rsplit(":", 2)
    return parts[-2] if len(parts) == 3 else ""


def message_source_folder(msg: Dict[str, Any]) -> str:
    """Remote mailbox the message lives in (INBOX for the inbox view)."""
    role = str(msg.get("folder_role") or "")
    key = id_folder_key(str(msg.get("id") or ""))
    if role in ("sent", "folder") or key == "SENT" or (key.startswith("M") and key != "M"):
        return str(msg.get("folder") or "")
    return "INBOX"


def compact_date(value: str) -> str:
    """Short local date for compact Braille rows, e.g. `19.11. 10:05`."""
    try:
        parsed = email.utils.parsedate_to_datetime(value)
    except (TypeError, ValueError, IndexError):
        return value
    return parsed.astimezone().strftime("%d.%m. %H:%M")


def format_local_timestamp(value: str) -> str:
    """RFC 3339 UTC timestamp from the backend shown in local time (§4), e.g. `19.11.2026 14:05`."""
    # The backend may emit nanoseconds; Python parses at most microseconds.
    text = re.sub(r"(\.\d{6})\d+", r"\1", str(value or "").strip())
    try:
        parsed = datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError:
        return str(value or "")
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=datetime.timezone.utc)
    return parsed.astimezone().strftime("%d.%m.%Y %H:%M")


def search_summary_text(term: str, scope_label: str, result: Dict[str, Any]) -> str:
    """Announced search summary: text, scope, result count and unsearched bodies (§14).

    While the counts are still being computed (`counts_pending`), the first
    page is announced as such; the full summary follows when they arrive."""
    total = int(result.get("total_matches") or 0)
    returned = int(result.get("returned") or len(result.get("messages") or []))
    if result.get("counts_pending"):
        parts = [f"Hledání „{term}“ v rozsahu {scope_label}: zobrazeno "
                 f"{czech_count(returned, 'výsledek', 'výsledky', 'výsledků')}, celkový počet se zjišťuje"]
        if not result.get("scope_known", True):
            parts.append("složka zatím nebyla synchronizována")
        return ", ".join(parts) + "."
    parts = [f"Hledání „{term}“ v rozsahu {scope_label}: nalezeno {czech_count(total, 'zpráva', 'zprávy', 'zpráv')}"]
    if returned < total:
        parts.append(f"zobrazeno prvních {returned}")
    if not result.get("scope_known", True):
        parts.append("složka zatím nebyla synchronizována")
    missing = int(result.get("bodies_not_searched") or 0)
    if missing:
        parts.append(
            f"u {czech_count(missing, 'zprávy', 'zpráv', 'zpráv')} není staženo tělo, "
            "prohledány byly jen hlavičky"
        )
    return ", ".join(parts) + "."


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
    """Save non-secret account session data to gui_session.json.

    Secrets are never written here; they live only in the OS credential store.
    """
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

        existing = strip_secrets(existing)
        data_to_save = strip_secrets(dict(credentials))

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

        self.list_ctrl = report_list_class()(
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


class _TreeSelection:
    """Minimal stand-in for a tree event: the selected item."""

    def __init__(self, item: wx.TreeItemId):
        self._item = item

    def GetItem(self) -> wx.TreeItemId:
        return self._item


class VirtualMessageListCtrl(report_list_class()):
    """Accessible virtual ListCtrl that supports 50,000+ items without UI freeze (§10.1)."""

    def __init__(self, parent: wx.Window):
        super().__init__(
            parent,
            style=wx.LC_REPORT | wx.LC_VIRTUAL | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self._items: List[Dict[str, Any]] = []
        # Compact Braille rows: shorter texts, same states and meaning (§10.3).
        self.compact = False
        self.columns: List[str] = list(DEFAULT_COLUMNS)

    def set_items(self, items: List[Dict[str, Any]]) -> None:
        self._items = items
        self.SetItemCount(len(items))

    def get_items(self) -> List[Dict[str, Any]]:
        return self._items

    def set_columns(self, keys: List[str]) -> None:
        """Show these columns in this order (screen readers read them so)."""
        self.columns = normalize_columns(keys)
        self.DeleteAllColumns()
        for i, key in enumerate(self.columns):
            _label, width = MESSAGE_COLUMNS[key]
            self.InsertColumn(i, list_header(key), width=width)
        self.Refresh()

    def OnGetItemText(self, item: int, column: int) -> str:
        if not 0 <= item < len(self._items) or not 0 <= column < len(self.columns):
            return ""
        return self.cell_text(self._items[item], self.columns[column])

    def cell_text(self, m: Dict[str, Any], key: str) -> str:
        """Text of one cell; `key` is a column of MESSAGE_COLUMNS."""
        if key == "status":
            # The star is also spelled out: state never by symbol alone (§11.1).
            flagged = ", s hvězdičkou" if m.get("is_flagged") or m.get("flagged") else ""
            if m.get("has_attachments") is True and "attachments" not in self.columns:
                flagged += ", s přílohou"  # said once: in its own column when that is shown
            if "is_read" in m and not (m.get("outbox") or m.get("draft")):
                status_txt = UNREAD_TEXT if is_unread(m) else READ_TEXT
            else:
                status_txt = str(m.get("status", UNREAD_TEXT))
            pending = ", čeká na připojení" if m.get("pending_flags") else ""
            return f"{status_txt}{flagged}{pending}"
        elif key == "sender":
            # Sent mail shows its recipients here, unless they have a column of their own.
            if m.get("from_sender") is not None and "recipients" in self.columns:
                sender = clean_header_text(m.get("from_sender", ""))
            else:
                sender = clean_header_text(m.get("sender", ""))
            if self.compact:
                name = sender.split("<")[0].strip().strip('"')
                return name or sender
            return sender
        elif key == "attachments":
            # Empty without an attachment, so a screen reader does not say "bez přílohy" on every row.
            return "s přílohou" if m.get("has_attachments") is True else ""
        elif key == "recipients":
            to = clean_header_text(m.get("recipients", ""))
            return (to.split("<")[0].strip().strip('"') or to) if self.compact else to
        elif key == "subject":
            subject = clean_header_text(m.get("subject", ""))
            pos = m.get("thread_position")
            if pos:
                index, size = pos
                return f"{subject} (konverzace {index} z {size})" if size > 1 else subject
            return subject
        elif key == "date":
            date = clean_header_text(m.get("date", ""))
            return compact_date(date) if self.compact else date
        elif key == "size":
            return str(m.get("size", ""))
        return ""


class EasyMailMainWindow(MainWindowActions, wx.Frame):
    """Accessible three-pane main window for EasyMail."""

    # Rows shown per search; the summary still reports the full match count.
    SEARCH_RESULT_LIMIT = 500
    #: Newest messages shown at once when a folder opens; the rest follows (§10.5).
    FIRST_PAGE_SIZE = 200
    FULL_LIST_LIMIT = 100000
    #: Arrowing through the folder tree opens a folder only once the selection
    #: rests this long, so passing folders are neither loaded nor synchronised.
    FOLDER_SELECT_DELAY_MS = 120
    #: A message body not stored locally is fetched from the server only once
    #: the selection rests this long: arrowing past messages costs no downloads.
    BODY_FETCH_DELAY_MS = 150
    #: A folder opened again within this time is not synchronised again on
    #: opening (F5 and the periodic sync still do).
    FOLDER_RESYNC_SECONDS = 30.0

    # Older action names still dispatched by some controls.
    ACTION_ALIASES = {
        "msg.toggle_read": "msg.mark_read",
        "msg.mark_unread": "msg.mark_read",
        "msg.flag": "msg.toggle_star",
        "msg.star": "msg.toggle_star",
        "msg.toggle_flag": "msg.toggle_star",
        "contacts.show": "tools.contacts",
        "view.search": "edit.search_messages",
        "edit.search": "edit.search_messages",
        "edit.search_focus": "edit.search_messages",
    }

    # Actions on server messages that make no sense for a local draft.
    SERVER_MESSAGE_ACTIONS = frozenset({
        "msg.reply", "msg.reply_all", "msg.forward", "msg.move", "msg.copy",
        "msg.mark_read", "msg.mark_unread", "msg.toggle_read",
        "msg.flag", "msg.star", "msg.toggle_flag", "msg.toggle_star",
    })

    def __init__(
        self,
        core: Optional[Any] = None,
        registry: Optional[ActionRegistry] = None,
        title: str = "EasyMail",
    ):
        super().__init__(None, title=title, size=(1024, 700))
        self.core = core
        self.registry = registry or get_default_registry()
        # Persisted settings and shortcut overrides (§16, §27.3, §27.4).
        self.settings = Settings.load(core)
        load_keybindings(core, self.registry)
        self.registry.safe_single_letter = bool(self.settings.get("accessibility.safe_single_letter"))
        self._sync_timer: Optional[wx.Timer] = None
        self._mark_read_timer: Optional[wx.Timer] = None
        self._active_search = ""  # search term the list currently shows
        self._programmatic_selection = False
        self._mark_read_target: Optional[Dict[str, Any]] = None
        self.event_log = EventLog()

        self.accounts: List[Dict[str, Any]] = []
        self.messages: List[Dict[str, Any]] = []
        self.all_messages: List[Dict[str, Any]] = []
        self.open_readers: List[MessageReaderWindow] = []
        self.open_composers: List[MessageComposerWindow] = []
        self._current_selected_msg_id: Optional[str] = None
        self._current_folder_id: str = "INBOX"
        # Current folder view: unified INBOX of all accounts, or one account's Sent folder.
        self._view_role: str = "inbox"
        # Server folder shown in the "folder" view (Trash, Junk, custom).
        self._view_folder: Optional[Dict[str, Any]] = None
        # (outbox_id, subject) of the last message queued from a composer: target of "Zrušit odeslání".
        self._last_enqueued: Optional[tuple] = None
        # Subjects of messages queued in this session, for announcements (events carry no subject).
        self._outbox_subjects: Dict[str, str] = {}
        self._view_account_id: Optional[str] = None
        self._list_generation = 0
        # Bumped by every search, Escape and folder switch; stale results are dropped.
        self._search_generation = 0
        self.last_search_summary = ""
        # Body requests waiting for `message.body_loaded`/`body_failed` (one per message).
        self._body_requests_in_flight: set = set()
        # Fast moving through messages (§10.5): the message the preview shows
        # (one key press sends both "selected" and "focused"), the pending
        # server fetch of a body (only once the selection rests), folder records
        # per account (no database call on the GUI thread per folder switch) and
        # when each folder was last synchronised on demand.
        self._preview_msg: Optional[Dict[str, Any]] = None
        self._body_fetch_timer: Optional[wx.CallLater] = None
        self._folder_cache: Dict[str, List[Dict[str, Any]]] = {}
        self._folder_synced_at: Dict[tuple, float] = {}
        # Per account: which server folder is synchronised as Sent (or why none).
        self.sent_folder_info: Dict[str, Dict[str, Any]] = {}

        # Coalescing refresh timer and background list worker controls
        self._refresh_pending = False
        self._list_worker_running = False
        self._coalescing_timer: Optional[wx.Timer] = None

        self._init_view_state()

        # Menu bar
        self.menu_bar = EasyMailMenuBar(
            self.registry, dispatcher=self.on_action, is_available=self.has_action, is_checked=self.is_action_checked
        )
        self.SetMenuBar(self.menu_bar)
        # Ticks always show the real state when a menu opens (§11.1).
        self.Bind(wx.EVT_MENU_OPEN, self._on_menu_open)

        # Status bar
        self.status_bar = self.CreateStatusBar(2)
        self.status_bar.SetStatusWidths([-1, 150])
        self.SetStatusText("Připraveno", 0)
        self.SetStatusText("Online", 1)

        self._init_layout()
        self._setup_shortcuts()
        self._setup_event_timer()
        self.apply_settings(initial=True)

        # Load accounts from session or core upon startup and trigger initial sync
        wx.CallAfter(self._load_initial_state)

        self.Bind(wx.EVT_CLOSE, self.on_close)

    def _has_account_credential(self, account: Dict[str, Any]) -> bool:
        """Whether the core holds a credential for the account (the secret never reaches Python)."""
        if account.get("has_credential"):
            return True
        if not self.core or not hasattr(self.core, "has_account_credential"):
            return False
        acct_id = str(account.get("id") or "").strip()
        email = str(account.get("email_address") or "").strip().lower()
        for candidate in (acct_id, email):
            if not candidate:
                continue
            try:
                if self.core.has_account_credential(candidate):
                    return True
            except Exception:
                pass
        return False

    def _migrate_legacy_session_secret(self) -> None:
        """One-time migration of a password left in gui_session.json by earlier revisions.

        The password is handed to the core (which stores it in the OS credential
        store) and removed from the file. Afterwards the file holds no secrets.
        """
        try:
            path = get_gui_session_path()
            if not path.exists():
                return
            with open(path, "r", encoding="utf-8") as f:
                data = json.load(f)
        except Exception:
            return
        if not isinstance(data, dict):
            return
        secret = str(data.get("password") or data.get("credential") or "").strip()
        if not any(k in data for k in ("password", "credential")):
            return

        email_addr = (data.get("email") or data.get("email_address") or "").strip()
        if secret and email_addr and self.core:
            use_tls = data.get("use_tls", True)
            payload = {
                "id": data.get("account_id") or data.get("id") or f"acc:{email_addr.lower()}",
                "display_name": data.get("display_name") or email_addr,
                "email_address": email_addr,
                "password": secret,
                "provider": data.get("provider", "seznam"),
                "imap_host": data.get("imap_host", "imap.seznam.cz"),
                "imap_port": data.get("imap_port", 993),
                "imap_tls": "ssl_tls" if use_tls else "none",
                "smtp_host": data.get("smtp_host", "smtp.seznam.cz"),
                "smtp_port": data.get("smtp_port", 465),
                "smtp_tls": "ssl_tls" if use_tls else "none",
                "auth_method": data.get("auth_method", "password"),
            }
            try:
                self.core.execute("account.create", json.dumps(payload))
            except Exception:
                pass
        secret = ""

        try:
            with open(path, "w", encoding="utf-8") as f:
                json.dump(strip_secrets(data), f, indent=2, ensure_ascii=False)
        except Exception:
            pass

    def _load_initial_state(self) -> None:
        """Query existing accounts from the core, check stored credentials, load cached messages and start sync."""
        if not self.core:
            return

        # Earlier revisions kept a password in gui_session.json; move it to the core once.
        self._migrate_legacy_session_secret()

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
                    if self._has_account_credential(acct):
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
                wx.CallAfter(self.startup_storage_tasks)

                if first_inbox_item:
                    self.tree_folders.SelectItem(first_inbox_item)

                if has_valid_account:
                    # Credential present in the OS credential store: sync without asking
                    self.on_action("sync.all")
                else:
                    # Account exists but no stored credential: open wizard for that account
                    first_acct = parsed[0]
                    wx.CallAfter(self.show_account_wizard, first_acct)
            else:
                # No accounts saved in persistent storage: show Add Account wizard
                wx.CallAfter(self.show_account_wizard)
        except Exception:
            wx.CallAfter(self.show_account_wizard)

    def _load_cached_messages_sync(self) -> None:
        """Load the current folder view from the local cache without blocking the GUI.

        Kept under its historical name; the database is read in a background thread.
        """
        if not self.core:
            return
        self._list_generation += 1
        self._trigger_background_list_messages(force=True)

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

            # Refresh messages for remaining accounts
            self._trigger_background_list_messages()
        except Exception:
            pass

    def _init_layout(self) -> None:
        """Create the three primary panes with accessibility attributes (§10.1).

        Everything sits on one root wx.Panel: a panel, not the frame, runs wx's
        keyboard navigation. Without it GTK moves Tab only between native GTK
        widgets (search box, message text) and skips the folder tree and the
        message list, which are wx's own controls there (Fedora, Orca).
        """
        self.root_panel = wx.Panel(self, style=wx.TAB_TRAVERSAL)
        self.root_panel.SetName("Hlavní okno EasyMail")
        root_sizer = wx.BoxSizer(wx.VERTICAL)
        self.root_panel.SetSizer(root_sizer)
        frame_sizer = wx.BoxSizer(wx.VERTICAL)
        frame_sizer.Add(self.root_panel, 1, wx.EXPAND)
        self.SetSizer(frame_sizer)
        self.splitter_horizontal = wx.SplitterWindow(
            self.root_panel, style=wx.SP_3D | wx.SP_LIVE_UPDATE
        )
        root_sizer.Add(self.splitter_horizontal, 1, wx.EXPAND)
        self.splitter_vertical = wx.SplitterWindow(
            self.splitter_horizontal, style=wx.SP_3D | wx.SP_LIVE_UPDATE
        )

        # Pane 1: Folder and account tree (Ctrl+1)
        self.tree_folders = folder_tree_class()(
            self.splitter_horizontal,
            style=wx.TR_DEFAULT_STYLE | wx.TR_HIDE_ROOT | wx.BORDER_THEME,
        )
        self.tree_folders.SetName("Strom účtů a složek")
        self.tree_folders.SetHelpText("Strom účtů a složek pošty. Pohyb šipkami.")
        self.tree_root = self.tree_folders.AddRoot("Kořen")
        self.tree_folders.Bind(wx.EVT_TREE_SEL_CHANGED, self._on_tree_selection_changed)
        # Enter (or double click) on a folder: open it now and go to its messages.
        self.tree_folders.Bind(wx.EVT_TREE_ITEM_ACTIVATED, self.on_tree_item_activated)
        # Context menu key / Shift+F10 / right click: folder actions.
        self.tree_folders.Bind(wx.EVT_TREE_ITEM_MENU, self.on_tree_context_menu)
        self.Bind(wx.EVT_WINDOW_DESTROY, self._on_destroy_stop_timers)

        # Pane 2: Message list container with search bar (Ctrl+2, Ctrl+Shift+F)
        self.panel_messages = wx.Panel(self.splitter_vertical)
        messages_sizer = wx.BoxSizer(wx.VERTICAL)

        # Search bar over message list
        search_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.lbl_search = wx.StaticText(self.panel_messages, label="Hledat ve zprávách:")
        self.lbl_search.SetName("Hledat ve zprávách:")
        self.txt_search = wx.TextCtrl(self.panel_messages, style=wx.TE_PROCESS_ENTER)
        self.txt_search.SetName("Hledat ve zprávách")
        self.txt_search.SetHelpText(
            "Hledá při psaní. Enter přejde na výsledky, Escape nebo smazání textu zobrazí celou složku."
        )
        self.txt_search.Bind(wx.EVT_TEXT_ENTER, self.on_search_enter)
        # Searching while typing, once the typing pauses; clearing the box
        # shows the whole folder again.
        self.txt_search.Bind(wx.EVT_TEXT, self.on_search_text)
        self._search_timer = wx.Timer(self)
        self.Bind(wx.EVT_TIMER, lambda _e: self._run_search(focus_results=False), self._search_timer)
        self.txt_search.Bind(wx.EVT_KEY_DOWN, self.on_search_key_down)

        search_sizer.Add(self.lbl_search, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, 6)
        search_sizer.Add(self.txt_search, 1, wx.EXPAND)
        messages_sizer.Add(search_sizer, 0, wx.EXPAND | wx.ALL, 6)
        self._search_sizer = search_sizer
        self.search_visible = True

        # The list's name for screen readers: MSAA names a list after the text
        # label created just before it (not after SetName), which used to be
        # "Hledat ve zprávách:". This label carries the open folder's name.
        self.lbl_message_list = wx.StaticText(self.panel_messages, label="Doručená pošta")
        messages_sizer.Add(self.lbl_message_list, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 6)

        # Virtual ListCtrl for instant 50,000+ item performance
        self.list_messages = VirtualMessageListCtrl(self.panel_messages)
        self.list_messages.SetName("Seznam zpráv")
        self.list_messages.SetHelpText("Seznam zpráv ve složce. Pohyb šipkami nahoru a dolů. Enter otevře zprávu.")
        self.list_messages.set_columns(self.settings.get("display.list_columns"))
        # Context menu key, Shift+F10 or right click: message actions and columns.
        self.list_messages.Bind(wx.EVT_CONTEXT_MENU, self.on_message_list_context_menu)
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
        # Tab order follows creation order; the tree was created after the right
        # pane, so it would come last. Folders, then search, list and preview.
        self.tree_folders.MoveBeforeInTabOrder(self.splitter_vertical)

        self.preview_visible = True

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

    def _trigger_background_list_messages(self, force: bool = False) -> None:
        """Load the current folder view from the local database in a background
        thread; the GUI thread never waits for the database (§3.2, §10.5).

        A newer request (folder switch) wins: results of older requests are dropped.
        """
        if not self.core:
            return
        if self._view_role == "drafts":
            self._reload_drafts()
            return
        if self._view_role == "outbox":
            self._reload_outbox()
            return
        if self._list_worker_running and not force:
            self._refresh_pending = True
            return

        self._list_worker_running = True
        folder_target = self._current_folder_id or "INBOX"
        generation = self._list_generation

        view = self._view_snapshot()
        order_state = self._order_state()
        known = {self._message_key(m): m for m in list(self.all_messages)}

        def load(limit: int) -> List[Dict[str, Any]]:
            if hasattr(self.core, "list_messages"):
                raw_msgs = self.core.list_messages(folder_target, limit)
            else:
                raw_msgs = self.core.query("message.list", json.dumps({"folder_id": folder_target, "limit": limit}))
            parsed = json.loads(raw_msgs) if isinstance(raw_msgs, str) else raw_msgs
            return parsed if isinstance(parsed, list) else []

        def stale() -> bool:
            return generation != self._list_generation  # a newer folder view was requested

        def _worker() -> None:
            # Step 1: the newest messages at once (a page costs about a
            # millisecond even in a folder with 80,000 messages).
            # Step 2: the whole folder; decoding and ordering tens of thousands
            # of rows takes seconds and happens here, never on the GUI thread
            # (§10.5). Work for a folder the user has already left is skipped.
            cached_msgs: List[Dict[str, Any]] = []
            prepared = None
            try:
                cached_msgs = load(self.FIRST_PAGE_SIZE)
                if stale():
                    cached_msgs = []
                    return
                prepared = self._prepare_loaded_view(cached_msgs, view, order_state, known)
                if len(cached_msgs) < self.FIRST_PAGE_SIZE:
                    return  # that was the whole folder
                wx.CallAfter(self._on_background_messages_loaded, cached_msgs, generation, prepared, True)
                shown = dict(known, **{self._message_key(m): m for m in prepared["rows"]})
                cached_msgs, prepared = [], None
                full = load(self.FULL_LIST_LIMIT)
                if stale():
                    return
                prepared = self._prepare_loaded_view(full, view, order_state, shown)
                cached_msgs = full
            except Exception:
                prepared = None
            finally:
                wx.CallAfter(self._on_background_messages_loaded, cached_msgs, generation, prepared)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_background_messages_loaded(self, incoming: List[Dict[str, Any]], generation: Optional[int] = None,
                                       prepared: Optional[Dict[str, Any]] = None, partial: bool = False) -> None:
        """Handle background messages arrival on GUI thread. `partial`: the
        first page of a large folder; the rest follows from the same worker."""
        if partial:
            if generation == self._list_generation and prepared is not None \
                    and prepared.get("view") == self._view_snapshot():
                self._apply_loaded_view(prepared)
                self.SetStatusText(f"{self._view_label()}: zobrazeno {len(self.messages)} nejnovějších zpráv, "
                                   "načítám ostatní…", 0)
            return
        try:
            if generation is not None and generation != self._list_generation:
                return  # result of an older folder view
            if incoming and prepared is not None and prepared.get("view") == self._view_snapshot():
                self._apply_loaded_view(prepared)
                self.SetStatusText(f"{self._view_label()}: {len(self.messages)} zpráv", 0)
            elif incoming:
                self._merge_incoming_messages(incoming)
                self.SetStatusText(f"{self._view_label()}: {len(self.messages)} zpráv", 0)
            elif not self.accounts:
                self.messages = []
                self.all_messages = []
                self._populate_message_list()
                self.SetStatusText("Žádné účty", 0)
            else:
                self._populate_message_list()
                self.SetStatusText(f"{self._view_label()}: {len(self.messages)} zpráv", 0)
            if self._view_role == "sent" and not self.messages:
                self.txt_preview_headers.SetLabel(self._sent_folder_explanation(self._view_account_id))
        finally:
            self._list_worker_running = False
            if self._refresh_pending:
                self._refresh_pending = False
                self._trigger_background_list_messages()

    def _sent_folder_explanation(self, account_id: Optional[str]) -> str:
        """Why the Sent view of an account is empty, in Czech (announced to screen readers)."""
        info = self.sent_folder_info.get(str(account_id or ""))
        err = getattr(self, "last_sync_error", None)
        if err and (not err.get("account_id") or err.get("account_id") == str(account_id or "")):
            return (
                "Poslední synchronizace se nezdařila, Odeslaná pošta proto nemusí být aktuální. "
                f"Kód chyby: {err.get('code')} {err.get('message_key')}".strip()
            )
        if not info:
            return "Odeslaná pošta zatím nebyla synchronizována. Spusťte synchronizaci (F5) a chvíli počkejte."
        if info.get("found"):
            return f"Odeslaná pošta se synchronizuje ze složky {info.get('sent_folder')} na serveru."
        names = ", ".join(str(n) for n in (info.get("folders") or [])) or "žádné"
        return (
            "Na serveru nebyla nalezena složka odeslané pošty. "
            f"Složky na serveru: {names}. Pošlete prosím tento seznam vývojáři."
        )

    def _view_label(self) -> str:
        if self._view_role == "folder":
            return folder_label(getattr(self, "_view_folder", None) or {})
        label = {"sent": "Odeslaná pošta", "drafts": "Koncepty", "outbox": "K odeslání"}.get(
            self._view_role, "Doručená pošta"
        )
        if self._view_role in ("inbox", "sent") and len(self.accounts) > 1 and self._view_account_id:
            acct = next((a for a in self.accounts if str(a.get("id")) == str(self._view_account_id)), None)
            if acct:
                label += f" ({account_label(acct)})"  # which account, when there are several
        return label

    def server_folder_for_node(self, account_id: str, data: Dict[str, Any]) -> Optional[Dict[str, Any]]:
        """Folder record (from the last sync) behind a tree node."""
        if data.get("role") in ("trash", "junk"):
            use = "\\trash" if data["role"] == "trash" else "\\junk"
            pick = lambda folders: next(  # noqa: E731
                (f for f in folders if str(f.get("special_use") or "").lower() == use), None)
        else:
            remote = data.get("remote_name")
            pick = lambda folders: next(  # noqa: E731
                (f for f in folders if f.get("remote_name") == remote), None)
        # The cached records first; a folder not in them (new on the server) is read again.
        return pick(self._cached_account_folders(account_id)) or pick(self._list_account_folders(account_id))

    def _show_empty_view(self, text: str) -> None:
        self._view_role = "unsynced"
        self._view_folder = None
        self._list_generation += 1
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.txt_preview_headers.SetLabel(text)
        self.SetStatusText(text, 0)

    def show_server_folder_view(self, account_id: str, folder: Dict[str, Any]) -> None:
        """Trash, Junk or a custom folder: stored messages at once, then the
        folder's new headers are fetched from the server (on demand, §6.1)."""
        if folder.get("selectable") is False:
            self._show_empty_view(f"Složka {folder_label(folder)} na serveru neobsahuje zprávy, jen podsložky. "
                                  "Rozbalte ji šipkou doprava.")
            return
        self._view_role = "folder"
        self._view_account_id = account_id
        self._view_folder = folder
        self._current_folder_id = str(folder.get("id") or "")
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self._populate_message_list()
        self.SetStatusText(f"{self._view_label()}: načítám…", 0)
        self._trigger_background_list_messages(force=True)
        self.sync_open_folder()

    def sync_open_folder(self, force: bool = False) -> bool:
        """Fetch new headers of the open folder at once (on demand): Trash,
        Junk, custom folders, and Sent. Sent is also part of every sync, but
        only after the whole inbox, which can take long for a large mailbox.
        A folder opened again within FOLDER_RESYNC_SECONDS is not fetched
        again (moving back and forth between folders stays fast); `force`
        fetches anyway. Returns whether a sync was started."""
        if not self.core or self._core_offline():
            return False
        if self._view_role == "sent" and self._view_account_id:
            params = {"account_id": self._view_account_id, "role": "sent"}  # the core finds the folder
        elif self._view_role == "folder" and self._view_folder:
            params = {"account_id": self._view_account_id, "folder": self._view_folder.get("remote_name")}
        else:
            return False
        key = (str(params["account_id"]), str(params.get("folder") or params.get("role")))
        now = time.monotonic()
        last = self._folder_synced_at.get(key)
        if not force and last is not None and now - last < self.FOLDER_RESYNC_SECONDS:
            return False
        try:
            self.core.execute("sync.folder", json.dumps(params))
            self._folder_synced_at[key] = now
            return True
        except Exception as e:
            self.SetStatusText(f"Složku se nepodařilo synchronizovat ({getattr(e, 'code', e)}).", 0)
            return False

    def view_folder_special_use(self) -> str:
        folder = getattr(self, "_view_folder", None) if self._view_role == "folder" else None
        return str((folder or {}).get("special_use") or "").lower()

    def show_folder_view(self, role: str, account_id: Optional[str] = None) -> None:
        """Switch the message list to a folder view and load it in the background."""
        self._view_role = role
        # Every account has its own inbox; without an account (start-up) all inboxes.
        self._view_account_id = account_id if role in ("sent", "inbox") else None
        if role == "sent":
            self._current_folder_id = f"{account_id}:SENT"
        else:
            self._current_folder_id = f"{account_id}:INBOX" if account_id else "INBOX"
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self._populate_message_list()
        self.SetStatusText(f"{self._view_label()}: načítám…", 0)
        self._trigger_background_list_messages(force=True)
        if role == "sent":
            self.sync_open_folder()

    # --- Drafts folder (§12, §29 step 7) -------------------------------------

    @staticmethod
    def draft_list_item(draft: Dict[str, Any], queued_state: Optional[str] = None) -> Dict[str, Any]:
        """Message-list row for a locally stored draft; the draft itself rides along.

        `queued_state` is the outbox state of a message already sent from this
        draft (the draft is kept until the server confirms it, §7.1).
        """
        recipients = ", ".join(str(r) for r in (draft.get("to") or []) if r)
        status = "Koncept"
        if queued_state:
            status = f"Koncept, zpráva: {OUTBOX_STATE_LABELS.get(queued_state, queued_state).lower()}"
        return {
            "id": f"draft:{draft.get('id')}",
            "status": status,
            "queued_state": queued_state,
            "sender": f"Komu: {recipients}" if recipients else "Komu: (bez příjemce)",
            "subject": draft.get("subject") or "(bez předmětu)",
            "date": format_local_timestamp(draft.get("updated_at") or ""),
            "size": "",
            "body": draft.get("body") or "",
            "draft": draft,
        }

    def show_drafts_view(self, account_id: Optional[str] = None) -> None:
        """List the account's drafts from the encrypted database."""
        self._view_role = "drafts"
        self._view_account_id = account_id
        self._current_folder_id = None
        self._current_selected_msg_id = None
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.SetStatusText("Koncepty: načítám…", 0)
        self._reload_drafts()

    def _reload_drafts(self) -> None:
        if not self.core:
            self._on_drafts_loaded([], self._list_generation, "Koncepty nejsou dostupné: jádro aplikace neběží.")
            return
        generation = self._list_generation
        params = {"account_id": self._view_account_id} if self._view_account_id else {}

        def _worker() -> None:
            drafts: List[Dict[str, Any]] = []
            queued: Dict[str, str] = {}
            error: Optional[str] = None
            try:
                parsed = json.loads(self.core.query("draft.list", json.dumps(params)))
                drafts = parsed if isinstance(parsed, list) else []
                for item in self._query_outbox(self._view_account_id):
                    if item.get("draft_id") and item.get("status") in OUTBOX_ACTIVE_STATES:
                        queued[str(item["draft_id"])] = str(item["status"])
            except Exception as e:
                error = f"Koncepty se nepodařilo načíst: {e}"
            wx.CallAfter(self._on_drafts_loaded, drafts, generation, error, queued)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_drafts_loaded(
        self,
        drafts: List[Dict[str, Any]],
        generation: int,
        error: Optional[str] = None,
        queued: Optional[Dict[str, str]] = None,
    ) -> None:
        if generation != self._list_generation or self._view_role != "drafts":
            return  # the user has moved to another folder meanwhile
        queued = queued or {}
        items = [self.draft_list_item(d, queued.get(str(d.get("id")))) for d in drafts if isinstance(d, dict)]
        self.all_messages = items
        self.messages = list(items)
        self._populate_message_list()
        if error:
            summary = error
        elif items:
            summary = "Koncepty: " + czech_count(len(items), "koncept", "koncepty", "konceptů") + ". Enter koncept otevře."
        else:
            summary = "Žádné koncepty."
        if error or not items:
            self.txt_preview_headers.SetLabel(summary)
        self.SetStatusText(summary, 0)

    def open_selected_draft(self, msg: Dict[str, Any]) -> None:
        draft = msg.get("draft")
        if not isinstance(draft, dict):
            return
        state = msg.get("queued_state")
        if state:
            # Sending this draft again could deliver the message twice.
            answer = self._ask_choice(
                f"Zpráva z tohoto konceptu už byla zařazena k odeslání (stav: "
                f"{OUTBOX_STATE_LABELS.get(state, state).lower()}). Pokud ji odešlete znovu, "
                "příjemci ji mohou dostat dvakrát.\n\nOtevřít koncept přesto?",
                "Koncept již odeslané zprávy",
                ["Otevřít koncept", "Neotevírat"],
                warning=True,
            )
            if answer != "yes":
                return
        self.open_new_composer(initial_draft=draft, title="Koncept")

    def delete_selected_draft(self, msg: Dict[str, Any]) -> None:
        """Delete a local draft after confirmation (it never existed on the server)."""
        draft = msg.get("draft") or {}
        subject = draft.get("subject") or "(bez předmětu)"
        answer = wx.MessageBox(
            f"Opravdu smazat koncept „{subject}“? Tuto akci nelze vrátit.",
            "Smazat koncept",
            wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING,
            self,
        )
        if answer != wx.YES or not self.core:
            return
        try:
            self.core.execute("composer.delete_draft", json.dumps({"draft_id": draft.get("id")}))
        except Exception as e:
            wx.MessageBox(f"Koncept se nepodařilo smazat:\n{e}", "Smazat koncept", wx.OK | wx.ICON_ERROR, self)
            return
        self.SetStatusText(f"Koncept „{subject}“ byl smazán.", 0)
        self._reload_drafts()

    # --- Outbox: queued, failed and ambiguous outgoing messages (§7.1, §7.2) --

    @staticmethod
    def outbox_list_item(item: Dict[str, Any]) -> Dict[str, Any]:
        recipients = ", ".join(str(r) for r in (item.get("recipients") or []) if r)
        state = str(item.get("status") or "")
        return {
            "id": f"outbox:{item.get('id')}",
            "status": OUTBOX_STATE_LABELS.get(state, state),
            "sender": f"Komu: {recipients}" if recipients else "Komu: (bez příjemce)",
            "subject": item.get("subject") or "(bez předmětu)",
            "date": format_local_timestamp(item.get("created_at") or ""),
            "size": "",
            "outbox": item,
        }

    def show_outbox_view(self, account_id: Optional[str] = None) -> None:
        self._view_role = "outbox"
        self._view_account_id = account_id
        self._current_folder_id = None
        self._current_selected_msg_id = None
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.SetStatusText("K odeslání: načítám…", 0)
        self._reload_outbox()

    def _query_outbox(self, account_id: Optional[str]) -> List[Dict[str, Any]]:
        params = {"account_id": account_id} if account_id else {}
        parsed = json.loads(self.core.query("outbox.list", json.dumps(params)))
        return parsed if isinstance(parsed, list) else []

    def _reload_outbox(self) -> None:
        if not self.core:
            return
        generation = self._list_generation
        account_id = self._view_account_id

        def _worker() -> None:
            items: List[Dict[str, Any]] = []
            error: Optional[str] = None
            try:
                items = self._query_outbox(account_id)
            except Exception as e:
                error = f"Frontu k odeslání se nepodařilo načíst: {e}"
            wx.CallAfter(self._on_outbox_loaded, items, generation, error)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_outbox_loaded(self, items: List[Dict[str, Any]], generation: int, error: Optional[str] = None) -> None:
        if generation != self._list_generation or self._view_role != "outbox":
            return
        # Newest first, like the other folders.
        rows = [self.outbox_list_item(i) for i in reversed(items) if isinstance(i, dict)]
        self.all_messages = rows
        self.messages = list(rows)
        self._populate_message_list()
        if error:
            summary = error
        elif rows:
            summary = "K odeslání: " + czech_count(len(rows), "zpráva", "zprávy", "zpráv") + ". Enter otevře možnosti."
        else:
            summary = "Ve frontě k odeslání nejsou žádné zprávy."
        if error or not rows:
            self.txt_preview_headers.SetLabel(summary)
        self.SetStatusText(summary, 0)

    def _ask_choice(self, message: str, title: str, labels: List[str], warning: bool = False) -> str:
        """Modal choice with 2 or 3 labelled buttons; returns "yes", "no" or "cancel"."""
        style = (wx.YES_NO | wx.CANCEL if len(labels) == 3 else wx.YES_NO) | wx.NO_DEFAULT
        style |= wx.ICON_WARNING if warning else wx.ICON_QUESTION
        dlg = wx.MessageDialog(self, message, title, style)
        try:
            if len(labels) == 3:
                dlg.SetYesNoCancelLabels(*labels)
            else:
                dlg.SetYesNoLabels(*labels)
            result = dlg.ShowModal()
        finally:
            dlg.Destroy()
        return {wx.ID_YES: "yes", wx.ID_NO: "no"}.get(result, "cancel")

    def _pick(self, message: str, title: str, options: List[str]) -> Optional[int]:
        """Choose one of several actions; Escape / Cancel chooses none."""
        dlg = wx.SingleChoiceDialog(self, message, title, options)
        try:
            return dlg.GetSelection() if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def check_outbox_in_sent(self, outbox_id: str, subject: str) -> None:
        """Look for the message in Sent (§7.1). Found → sent; not found → unchanged."""
        if not self.core or not hasattr(self.core, "check_outbox_in_sent"):
            return
        self.SetStatusText(f"Hledám zprávu „{subject}“ ve složce Odeslaná pošta…", 0)

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                key = getattr(error, "message_key", "")
                text = {"folder.sent_unknown": "Složka Odeslaná pošta tohoto účtu není známá; spusťte synchronizaci (F5).",
                        "message.no_message_id": "Zpráva nemá identifikátor Message-ID, podle kterého by šla najít."}.get(
                    key, remote_error_text(error))
                self.SetStatusText(text, 0)
                return
            if json.loads(raw).get("found"):
                self.SetStatusText(f"Zpráva „{subject}“ je ve složce Odeslaná pošta: server ji přijal. "
                                   "Je označena jako odeslaná.", 0)
            else:
                text = (f"Zpráva „{subject}“ ve složce Odeslaná pošta nalezena nebyla. To ještě neznamená, že nebyla "
                        "doručena: ne každý server ukládá odeslanou poštu. Stav zůstává nejistý.")
                self.SetStatusText(text, 0)
                wx.MessageBox(text, "Nejisté doručení", wx.OK | wx.ICON_INFORMATION, self)
            if self._view_role == "outbox":
                self._reload_outbox()

        self._in_background(lambda: self.core.check_outbox_in_sent(outbox_id), done)

    def _outbox_command(self, command: str, params: Dict[str, Any], failure: str) -> bool:
        try:
            self.core.execute(command, json.dumps(params))
            return True
        except Exception as e:
            wx.MessageBox(f"{failure}\n{e}", "Fronta k odeslání", wx.OK | wx.ICON_ERROR, self)
            return False

    def handle_outbox_item(self, item: Dict[str, Any]) -> None:
        """Offer the actions that are safe in the item's state (§7.1, §7.2)."""
        if not self.core:
            return
        state = str(item.get("status") or "")
        oid = item.get("id")
        subject = item.get("subject") or "(bez předmětu)"
        text = f"Zpráva „{subject}“: {OUTBOX_STATE_LABELS.get(state, state)}.\n\n{outbox_state_explanation(item)}"
        title = "Zpráva k odeslání"

        if state == "QUEUED":
            if self._ask_choice(text, title, ["Zrušit odeslání", "Zavřít"]) == "yes":
                self.cancel_outbox_message(str(oid), subject)
        elif state == "SENDING":
            wx.MessageBox(text, title, wx.OK | wx.ICON_INFORMATION, self)
        elif state in ("FAILED_RETRYABLE", "FAILED_PERMANENT"):
            choice = self._ask_choice(text, title, ["Zkusit odeslat znovu", "Odebrat z fronty", "Zavřít"])
            if choice == "yes":
                if self._outbox_command("outbox.retry", {"outbox_id": oid}, "Zprávu nelze znovu odeslat."):
                    self.SetStatusText(f"Zpráva „{subject}“ se znovu odesílá.", 0)
            elif choice == "no":
                self._discard_outbox_item(oid, subject)
        elif state == "DELIVERY_UNKNOWN":
            options = ["Zkontrolovat ve složce Odeslaná pošta", "Odeslat znovu…", "Odebrat z fronty"]
            picked = self._pick(text, title, options)
            if picked == 0:
                self.check_outbox_in_sent(str(oid), subject)
                return
            choice = {1: "yes", 2: "no"}.get(picked, "cancel")
            if choice == "yes":
                confirm = self._ask_choice(
                    "Server mohl zprávu už přijmout. Pokud ji odešlete znovu, příjemci ji mohou dostat dvakrát.\n\n"
                    "Opravdu odeslat znovu?",
                    "Možné dvojí doručení",
                    ["Odeslat znovu", "Neodesílat"],
                    warning=True,
                )
                if confirm == "yes" and self._outbox_command(
                    "outbox.retry",
                    {"outbox_id": oid, "confirm_possible_duplicate": True},
                    "Zprávu nelze znovu odeslat.",
                ):
                    self.SetStatusText(f"Zpráva „{subject}“ se znovu odesílá na vaši žádost.", 0)
            elif choice == "no":
                self._discard_outbox_item(oid, subject)
        else:  # SENT, CANCELLED
            if self._ask_choice(text, title, ["Odebrat ze seznamu", "Zavřít"]) == "yes":
                self._discard_outbox_item(oid, subject)
        if self._view_role == "outbox":
            self._reload_outbox()

    def _discard_outbox_item(self, oid: Any, subject: str) -> None:
        if self._outbox_command("outbox.discard", {"outbox_id": oid}, "Zprávu nelze odebrat z fronty."):
            self.SetStatusText(f"Zpráva „{subject}“ byla odebrána z fronty. Případný koncept zůstal v Konceptech.", 0)

    def cancel_outbox_message(self, outbox_id: str, subject: str = "") -> bool:
        """Undo-send (§7.2): succeeds only before transmission starts."""
        label = f"„{subject}“ " if subject else ""
        try:
            self.core.execute("outbox.cancel_send", json.dumps({"outbox_id": outbox_id}))
        except Exception:
            msg = (f"Zprávu {label}už nelze zrušit: odesílání začalo nebo skončilo. "
                   "Server ji mohl přijmout; stav najdete ve složce K odeslání.")
            self.SetStatusText(msg, 0)
            wx.MessageBox(msg, "Zrušit odeslání", wx.OK | wx.ICON_WARNING, self)
            return False
        if self._last_enqueued and self._last_enqueued[0] == outbox_id:
            self._last_enqueued = None
        self.SetStatusText(f"Odeslání zprávy {label}zrušeno. Zpráva nebyla odeslána; text zůstal v Konceptech.", 0)
        return True

    def undo_last_send(self) -> None:
        if not self.core or not self._last_enqueued:
            self.SetStatusText("Není žádná zpráva, jejíž odeslání by šlo zrušit.", 0)
            return
        outbox_id, subject = self._last_enqueued
        self.cancel_outbox_message(outbox_id, subject)

    def on_message_enqueued(self, outbox_id: str, subject: str, delay_seconds: int) -> None:
        """Called by the composer once the message is safely stored in the outbox."""
        self._last_enqueued = (outbox_id, subject)
        label = subject or "(bez předmětu)"
        self._outbox_subjects[outbox_id] = label
        if delay_seconds > 0:
            msg = (f"Zpráva „{label}“ je ve frontě a odešle se za {delay_seconds} s. "
                   "Odeslání zrušíte příkazem Zpráva, Zrušit odeslání.")
        else:
            msg = f"Zpráva „{label}“ je ve frontě a odesílá se."
        self.SetStatusText(msg, 0)
        if self._view_role == "outbox":
            self._reload_outbox()

    def send_pending_outbox(self) -> None:
        """Ctrl+M: send queued messages whose undo-send window is over, and due retries."""
        if not self.core:
            self.SetStatusText("Frontu nelze odeslat: jádro aplikace neběží.", 0)
            return
        if self._outbox_command("outbox.send_pending", {}, "Frontu k odeslání se nepodařilo odeslat."):
            self.SetStatusText("Odesílám zprávy čekající ve frontě…", 0)

    def on_rule_applied(self, payload: Dict[str, Any]) -> None:
        """A rule action finished on the server; the list follows only on success (§14)."""
        msg_id = str(payload.get("message_id") or "")
        msg = next((m for m in self.all_messages if str(m.get("id")) == msg_id), None)
        label = f"„{clean_header_text(msg.get('subject', ''))}“ " if msg else ""
        if not payload.get("ok"):
            self.SetStatusText(f"Pravidlo se u zprávy {label}nepodařilo provést ({payload.get('code') or 'chyba'}).", 0)
            return
        action = payload.get("action")
        if action == "move":
            self._remove_message_from_list_and_refocus(msg_id)
            self.SetStatusText(f"Pravidlo přesunulo zprávu {label}do jiné složky.", 0)
        elif msg is not None:
            if action == "mark_read":
                set_read_state(msg, True)
            elif action == "star":
                set_star_state(msg, True)
            self.list_messages.Refresh()
            self.SetStatusText(f"Pravidlo upravilo zprávu {label.strip()}.", 0)

    def on_outbox_event(self, event_type: str, payload: Dict[str, Any]) -> None:
        """Announce outbox progress; ambiguous and failed sends are critical (§11.3)."""
        oid = str(payload.get("outbox_id") or "")
        status = str(payload.get("status") or "")
        subject = self._outbox_subjects.get(oid, "")
        if self._last_enqueued and self._last_enqueued[0] == oid and status != "QUEUED":
            self._last_enqueued = None  # transmission started or ended: undo is no longer possible
        label = f"„{subject}“ " if subject else ""

        if event_type == "outbox.sent":
            self.SetStatusText(f"Zpráva {label}byla odeslána.", 0)
        elif event_type == "outbox.sending":
            self.SetStatusText(f"Odesílám zprávu {label}…", 0)
        elif event_type == "outbox.send_pending":
            count = int(payload.get("count") or 0)
            self.SetStatusText(
                "Odesílám " + czech_count(count, "zprávu", "zprávy", "zpráv") + " z fronty." if count
                else "Ve frontě nejsou žádné zprávy připravené k odeslání.", 0)
        elif event_type == "outbox.failed" and status == "FAILED_RETRYABLE":
            self.SetStatusText(f"Odeslání zprávy {label}se dočasně nezdařilo; zkusí se znovu automaticky.", 0)
        elif event_type in ("outbox.failed", "outbox.delivery_unknown"):
            if status == "DELIVERY_UNKNOWN" or event_type == "outbox.delivery_unknown":
                msg = (f"Nejisté doručení zprávy {label}: server ji mohl přijmout, i když to nepotvrdil. "
                       "Aplikace ji znovu neodešle sama. Zkontrolujte složku Odeslaná pošta; "
                       "možnosti najdete ve složce K odeslání.")
            else:
                msg = (f"Zprávu {label}se nepodařilo odeslat. Podrobnosti a možnost znovu odeslat "
                       "najdete ve složce K odeslání.")
            self.SetStatusText(msg, 0)
            # Data-loss-relevant state: allowed to interrupt (§11.3).
            wx.MessageBox(msg, "Odesílání zprávy", wx.OK | wx.ICON_WARNING, self)

        if self._view_role == "outbox":
            self._reload_outbox()
        elif self._view_role == "drafts" and event_type == "outbox.sent":
            self._reload_drafts()  # the sent message's draft is gone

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

    def add_request_listener(self, request_id: str, callback: Any) -> None:
        """Route events correlated to ``request_id`` to ``callback(event_type, payload)``.

        Used by dialogs (e.g. the OAuth dialog) that own a backend request while
        the main window keeps polling events on the GUI thread (§3.2, §27.2).
        """
        if not hasattr(self, "_request_listeners"):
            self._request_listeners: Dict[str, Any] = {}
        self._request_listeners[request_id] = callback

    def remove_request_listener(self, request_id: str) -> None:
        getattr(self, "_request_listeners", {}).pop(request_id, None)

    def handle_backend_event(self, evt: Any) -> None:
        """Handle incoming EventEnvelope."""
        event_type = getattr(evt, "event_type", "")
        payload_raw = getattr(evt, "payload", "{}")
        try:
            payload = json.loads(payload_raw) if isinstance(payload_raw, str) else payload_raw
        except Exception:
            payload = {}

        self.event_log.record(event_type, payload if isinstance(payload, dict) else {},
                              getattr(evt, "account_id", None))
        if isinstance(payload, dict):
            self._note_folder_changes(event_type, payload, getattr(evt, "account_id", None))

        request_id = getattr(evt, "request_id", None)
        listener = getattr(self, "_request_listeners", {}).get(request_id) if request_id else None
        if listener is not None:
            try:
                listener(event_type, payload if isinstance(payload, dict) else {})
            except Exception:
                pass
            return

        if event_type in ("draft.saved", "draft.deleted"):
            if self._view_role == "drafts":
                self._reload_drafts()
            return

        if event_type == "flags.pending_applied":
            self.SetStatusText(pending_flags_text(payload if isinstance(payload, dict) else {}), 0)
            for m in self.all_messages:
                m.pop("pending_flags", None)
            self.list_messages.Refresh()
            if (payload or {}).get("conflicts"):
                # Not overwritten silently (§6.4): the user hears which messages.
                self.announce(self.GetStatusBar().GetStatusText(0))
            return

        if event_type == "folders.renamed":
            self.on_folders_renamed(payload if isinstance(payload, dict) else {})
            return

        if event_type == "folders.removed":
            self.on_folders_removed(payload if isinstance(payload, dict) else {})
            return

        if event_type == "folders.updated":
            # Folders created or found on the server appear without a restart (§10.2).
            account_id = str(payload.get("account_id") or getattr(evt, "account_id", "") or "")
            if account_id:
                self.add_server_folders_to_tree(account_id)
            return

        if event_type == "rule.target_missing":
            names = ", ".join(f"„{r.get('name')}“" for r in payload.get("rules") or [] if isinstance(r, dict))
            self.SetStatusText(f"Pravidlo {names} se neprovedlo: jeho cílová složka už neexistuje. "
                               "Zvolte novou v nabídce Nástroje, Pravidla zpráv.", 0)
            return

        if event_type == "rule.applied":
            self.on_rule_applied(payload if isinstance(payload, dict) else {})
            return

        if event_type.startswith("outbox."):
            self.on_outbox_event(event_type, payload if isinstance(payload, dict) else {})
            return

        if event_type in ("folder.sent_found", "folder.sent_not_found"):
            account_id = str(payload.get("account_id") or getattr(evt, "account_id", "") or "")
            self.sent_folder_info[account_id] = dict(payload, found=(event_type == "folder.sent_found"))
            if event_type == "folder.sent_not_found":
                self.SetStatusText(self._sent_folder_explanation(account_id), 0)
            if self._view_role == "sent" and self._view_account_id == account_id and not self.messages:
                self.txt_preview_headers.SetLabel(self._sent_folder_explanation(account_id))
            return

        if event_type == "folder.sync_failed":
            # Never swallow a failed sync silently (§6.3 "failed" state).
            account_id = str(payload.get("account_id") or getattr(evt, "account_id", "") or "")
            code = payload.get("code") or "INTERNAL_ERROR"
            key = payload.get("message_key") or ""
            self.last_sync_error = {"account_id": account_id, "code": code, "message_key": key}
            text = self.sync_failure_text(account_id, payload)
            self.SetStatusText(text, 0)
            # The status bar is not announced: the first failure of each kind
            # per account is said in a dialog; repeats (periodic sync) are not.
            shown = self.__dict__.setdefault("_sync_errors_shown", set())
            if (account_id, code, key) not in shown:
                shown.add((account_id, code, key))
                wx.MessageBox(text, "Synchronizace se nezdařila", wx.OK | wx.ICON_ERROR, self)
            if self._view_role == "sent" and not self.messages:
                self.txt_preview_headers.SetLabel(self._sent_folder_explanation(self._view_account_id))
            return

        if event_type == "mail.new":
            self.on_new_mail(payload if isinstance(payload, dict) else {})
            return

        if event_type == "mailbox.changed":
            self.on_mailbox_changed(str(payload.get("account_id") or getattr(evt, "account_id", "") or ""))
            return

        if event_type in ("idle.unsupported", "idle.stopped"):
            # Recorded in the event log above; the user is told once why mail
            # now arrives only with the periodic sync.
            acct = next((a for a in self.accounts if str(a.get("id")) == str(payload.get("account_id"))), None)
            who = account_label(acct) if acct else "účtu"
            if event_type == "idle.unsupported":  # older cores; now the NOOP fallback is used
                text = (f"Server {who} nepodporuje okamžité oznámení nové pošty (IMAP IDLE); "
                        "pošta se synchronizuje podle intervalu a klávesou F5.")
            else:
                text = (f"Okamžité oznámení nové pošty pro {who} se zastavilo (přihlášení: "
                        f"{payload.get('code') or 'chyba'}); pošta se synchronizuje podle intervalu a klávesou F5.")
            self.SetStatusText(text, 0)
            return
        if event_type == "idle.started":
            return

        if event_type == "sync.completed":
            self.ensure_idle()
            if getattr(self, "last_sync_error", None):
                return  # keep the error visible
            self.__dict__.get("_sync_errors_shown", set()).clear()  # a later failure is said again
            parts = [f"Synchronizace dokončena. {self._view_label()}: {len(self.messages)} zpráv."]
            if self._view_role == "sent":
                parts.append(self._sent_folder_explanation(self._view_account_id))
            self.SetStatusText(" ".join(parts), 0)
            return

        if event_type == "account.reauth_required":
            account_id = payload.get("id") or getattr(evt, "account_id", "") or ""
            if not hasattr(self, "accounts_needing_reauth"):
                self.accounts_needing_reauth = set()
            already_known = account_id in self.accounts_needing_reauth
            self.accounts_needing_reauth.add(account_id)
            if not already_known:
                address = payload.get("email_address") or account_id
                self.SetStatusText(
                    f"Účet {address} vyžaduje nové přihlášení. "
                    f"Otevřete Správu účtů a zvolte Přihlásit znovu.",
                    0,
                )
            return

        if event_type == "account.created":
            email_addr = payload.get("email_address", "Nový účet")
            self._add_account_to_tree(payload)

            inbox_msgs = payload.get("messages", [])
            if inbox_msgs:
                self._merge_incoming_messages(inbox_msgs, payload.get("id") or getattr(evt, "account_id", None))
                msg_count = len(self.messages)
                self.SetStatusText(f"Počet zpráv: {msg_count}", 0)
            elif "folders" not in payload:
                # Created without contacting the server (no password yet, e.g. an imported account).
                if payload.get("auth_method") == "oauth2":
                    hint = "Přihlaste se ve Správě účtů tlačítkem Přihlásit znovu."
                else:
                    hint = "Heslo zadejte ve Správě účtů tlačítkem Upravit."
                self.SetStatusText(f"Účet {email_addr} byl přidán, ale zatím není připojen. {hint}", 0)
            else:
                self.SetStatusText(f"Účet {email_addr} byl úspěšně připojen a ověřen", 0)

        elif event_type in ("account.create_failed", "sync.failed", "sync.error"):
            from easymail.ui.account_wizard import TEST_FAILURE_MESSAGES

            key = str(payload.get("message_key") or "")
            reason = (
                TEST_FAILURE_MESSAGES.get(key)
                or REMOTE_ERROR_TEXTS.get(key)
                or payload.get("error")
                or payload.get("reason")
                or " ".join(str(v) for v in (payload.get("code"), key) if v)
                or payload.get("message")
                or "Neznámá chyba"
            )
            status_msg = f"Chyba přihlášení nebo synchronizace: {reason}"
            self.SetStatusText(status_msg, 0)
            wx.MessageBox(status_msg, "Chyba přihlášení nebo synchronizace", wx.OK | wx.ICON_ERROR, self)

        elif event_type == "folder.synced":
            synced_msgs = payload.get("messages", [])
            has_more = payload.get("has_more", False)
            before = {str(m.get("id")) for m in self.all_messages}
            if synced_msgs:
                self._merge_incoming_messages(
                    synced_msgs, payload.get("account_id") or getattr(evt, "account_id", None)
                )
                self.prefetch_new_bodies([m for m in self.all_messages if str(m.get("id")) not in before])

            msg_count = len(self.messages)
            if has_more:
                if self.settings.get("accessibility.announce_progress"):
                    self.SetStatusText(f"Synchronizuji poštu... Počet zpráv: {msg_count}", 0)
            else:
                self.SetStatusText(f"Synchronizace dokončena. Počet zpráv: {msg_count}", 0)

        elif event_type == "vcf.imported":
            count = payload.get("imported_count", 0)
            self.SetStatusText(f"Importováno {count} kontaktů z vCard", 0)

        elif event_type == "mbox.imported":
            count = payload.get("imported_count", 0)
            self.SetStatusText(f"Importováno {count} zpráv z MBOX", 0)

        elif event_type == "message.body_loaded":
            msg_id = payload.get("message_id", "")
            self._body_requests_in_flight.discard(str(msg_id))
            text_body = clean_display_text(payload.get("text_body", ""))
            attachments = payload.get("attachments", [])

            for idx, m in enumerate(self.messages):
                if str(m.get("uid", "")) == str(msg_id) or m.get("id") == msg_id:
                    m["body"] = text_body
                    m["attachments"] = attachments
                    m["body_loaded"] = True
                    if set_attachment_state(m, attachments):
                        self.list_messages.RefreshItem(idx)
                    if isinstance(payload.get("authentication"), dict):
                        self._set_authentication(m, payload["authentication"])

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
            self._body_requests_in_flight.discard(str(msg_id))
            err_msg = payload.get("error", "Chyba při stahování textu zprávy.")
            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                selected_msg = self.messages[idx]
                if str(selected_msg.get("uid", "")) == str(msg_id) or selected_msg.get("id") == msg_id:
                    self.txt_preview.SetValue(err_msg)

        elif event_type == "message.flags_changed":
            msg_id = payload.get("message_id")
            for idx, m in enumerate(self.messages):
                if m.get("id") == msg_id or str(m.get("uid")) == str(msg_id):
                    if "is_read" in payload:
                        set_read_state(m, bool(payload["is_read"]))
                    if "is_flagged" in payload:
                        set_star_state(m, bool(payload["is_flagged"]))
                    self.list_messages.RefreshItem(idx)
                    break

        elif event_type == "messages.flags_updated":
            self.on_server_flags_updated(payload if isinstance(payload, dict) else {})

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
        acct_node = self.tree_folders.AppendItem(self.tree_root, account_label(account_data))

        acct_key = str(account_data.get("id") or "")
        self.tree_folders.SetItemData(acct_node, {"account_id": acct_key, "role": "inbox"})
        for label, role in (
            ("Doručená pošta", "inbox"),
            ("Odeslaná pošta", "sent"),
            ("Koncepty", "drafts"),
            ("K odeslání", "outbox"),
            ("Koš", "trash"),
            ("Nevyžádaná pošta (Spam)", "junk"),
        ):
            node = self.tree_folders.AppendItem(acct_node, label)
            self.tree_folders.SetItemData(node, {"account_id": acct_key, "role": role})

        self.add_server_folders_to_tree(acct_key)
        self.tree_folders.Expand(acct_node)
        return acct_node

    @staticmethod
    def message_role(item: Dict[str, Any]) -> str:
        """Folder role of a message: from the sync header or from its id
        (`acc:…:INBOX|SENT|M<hex>:uid`)."""
        role = item.get("folder_role")
        if role in ("inbox", "sent", "folder"):
            return role
        key = id_folder_key(str(item.get("id") or ""))
        if key == "SENT":
            return "sent"
        return "folder" if key.startswith("M") and key != "M" else "inbox"

    def _view_snapshot(self) -> tuple:
        """(role, account, folder) of the open view; plain values, safe to read from a worker."""
        folder = getattr(self, "_view_folder", None) or {}
        return (self._view_role, str(self._view_account_id or ""), str(folder.get("remote_name") or ""))

    def _order_state(self) -> tuple:
        if not hasattr(self, "_sort_key"):
            self._init_view_state()
        return (self._sort_key, self._sort_descending, self._filter, self._threads)

    @staticmethod
    def _message_key(m: Dict[str, Any]) -> str:
        return str(m.get("id") or m.get("uid") or "")

    def _matches_view(self, item: Dict[str, Any], view: Optional[tuple] = None) -> bool:
        role, account, folder = view or self._view_snapshot()
        if self.message_role(item) != role:
            return False
        if role == "sent":
            return str(item.get("account_id") or "") == account
        if role == "inbox" and account:
            return str(item.get("account_id") or "") == account  # this account's inbox only
        if role == "folder":
            return str(item.get("account_id") or "") == account and str(item.get("folder") or "") == folder
        return True

    def _prepare_messages(self, incoming: List[Dict[str, Any]], account_id: Optional[str] = None,
                          view: Optional[tuple] = None) -> List[Dict[str, Any]]:
        """Rows of the view from stored or synced headers: local ids, decoded
        header texts. Pure (no wx), so it can run on a worker thread."""
        view = view or self._view_snapshot()
        cleaned_incoming = []
        for m in incoming:
            item = dict(m)
            if account_id and not item.get("account_id"):
                item["account_id"] = account_id
            uid_val = item.get("uid")
            role = self.message_role(item)
            if uid_val is not None and (not item.get("id") or str(item.get("id")).isdigit()):
                acct = item.get("account_id")
                key = {"sent": "SENT", "folder": folder_message_key(str(item.get("folder") or ""))}.get(role, "INBOX")
                item["id"] = f"{acct}:{key}:{uid_val}" if acct else str(uid_val)
            item["folder_role"] = role
            if not self._matches_view(item, view):
                continue
            item["subject"] = clean_header_text(item.get("subject", ""))
            if role == "sent":
                item.setdefault("from_sender", clean_header_text(item.get("sender", "")))
                to = clean_header_text(item.get("recipients", "")) or "(bez příjemce)"
                item["sender"] = to if str(to).startswith("Komu:") else f"Komu: {to}"
            else:
                item["sender"] = clean_header_text(item.get("sender", ""))
            item["date"] = clean_header_text(item.get("date", ""))
            read_state_from_flags(item)
            if item.get("has_attachments") is None and item.get("content_type"):
                item["has_attachments"] = attachments_from_content_type(item["content_type"])
            message_timestamp(item)  # computed once, cached on the row
            cleaned_incoming.append(item)
        return cleaned_incoming

    def _prepare_loaded_view(self, incoming: List[Dict[str, Any]], view: tuple, order_state: tuple,
                             known: Dict[str, Dict[str, Any]]) -> Dict[str, Any]:
        """Worker part of a folder load: the complete, ordered view. Rows already
        shown keep their dict (reader windows and the list share it); status
        changes are only recorded here and applied on the GUI thread."""
        rows: List[Dict[str, Any]] = []
        status_updates = []
        for item in self._prepare_messages(incoming, None, view):
            old = known.get(self._message_key(item))
            if old is None:
                rows.append(item)
                continue
            if is_unread(old) != is_unread(item) or is_starred(old) != is_starred(item):
                status_updates.append((old, item))
            rows.append(old)
        rows.sort(key=lambda x: int(x.get("uid") or 0), reverse=True)
        ordered = self.ordered_view(rows, order_state)
        return {"view": view, "order": order_state, "rows": rows, "ordered": ordered,
                "ids": {self._message_key(m) for m in rows}, "status": status_updates}

    def _apply_loaded_view(self, prepared: Dict[str, Any]) -> None:
        """GUI part of a folder load: swap the prepared view in. Live headers
        that arrived meanwhile and are not stored yet are kept."""
        for row, fresh in prepared["status"]:
            take_flag_state(row, fresh)
        rows, ordered = prepared["rows"], prepared["ordered"]
        ids = prepared["ids"]
        extras = [m for m in self.all_messages if self._message_key(m) not in ids]
        if extras:
            rows = sorted(rows + extras, key=lambda x: int(x.get("uid") or 0), reverse=True)
            ordered = self.ordered_view(rows)
        elif prepared["order"] != self._order_state():
            ordered = self.ordered_view(rows)
        self.all_messages = rows
        if self._active_search:
            self._refresh_search()  # the search stays; its result follows the new data
            return
        self.messages = ordered
        self._populate_message_list()

    def _merge_incoming_messages(self, incoming: List[Dict[str, Any]], account_id: Optional[str] = None) -> int:
        """Merge messages of the current folder view and return the number of new ones.

        Live sync headers get the same id as stored messages (`acc:…:INBOX|SENT:uid`),
        so a message is never listed twice; headers of other folders are ignored here
        (the backend stores them). Lookups go through an id index, so a batch
        costs O(n) even in a folder with 100,000 messages.
        """
        if not incoming:
            return 0
        cleaned_incoming = self._prepare_messages(incoming, account_id)
        if not cleaned_incoming:
            return 0

        index = {str(m.get("id") or m.get("uid") or ""): m for m in self.all_messages}
        index.pop("", None)
        new_items = []
        changed = False
        for c_item in cleaned_incoming:
            old = index.get(self._message_key(c_item))
            if old is None:
                new_items.append(c_item)
            elif take_flag_state(old, c_item):
                changed = True

        if not new_items:
            if changed:
                self._populate_message_list()
            return 0

        uid = lambda x: int(x.get("uid") or 0)  # noqa: E731
        new_items.sort(key=uid, reverse=True)
        if not self.all_messages or uid(new_items[-1]) > uid(self.all_messages[0]):
            combined = new_items + list(self.all_messages)  # newer mail: no re-sort needed
        else:
            combined = sorted(list(self.all_messages) + new_items, key=uid, reverse=True)
        self.all_messages = combined
        if self._active_search:
            self._refresh_search()  # new mail is shown only if it matches
            return len(new_items)
        self.messages = self._ordered_with(new_items, combined)
        self._populate_message_list()

        return len(new_items)

    def _ordered_with(self, new_items: List[Dict[str, Any]], combined: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
        """View order after adding `new_items`. When the new rows all sort
        before the current view (new mail, sorted by date), they are put in
        front instead of sorting the whole folder again (§10.5)."""
        sort_key, descending, _filter, threads = self._order_state()
        if threads or not self.messages:
            return self.ordered_view(combined)
        ordered_new = self.ordered_view(new_items)
        if not ordered_new:
            return list(self.messages)
        key, reverse = self.order_key(sort_key, descending)
        last_new, first_old = key(ordered_new[-1]), key(self.messages[0])
        if (last_new >= first_old) if reverse else (last_new <= first_old):
            return ordered_new + self.messages
        return self.ordered_view(combined)

    def _populate_message_list(self, preferred_index: int = 0) -> None:
        """Update virtual ListCtrl count and preserve screen reader focus and selection (§10.1)."""
        count = len(self.messages)
        if count == 0:
            self.list_messages.set_items([])
            self.txt_preview.Clear()
            self._preview_msg = None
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
            # Selected by the application (folder opened, sync batch), not by
            # the user: this never counts as having read the message.
            self._programmatic_selection = True
            try:
                self.list_messages.Select(target_idx)
                self.list_messages.Focus(target_idx)
            finally:
                self._programmatic_selection = False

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

    def _on_tree_selection_changed(self, event: wx.TreeEvent) -> None:
        """Open the selected folder once the selection rests (see FOLDER_SELECT_DELAY_MS)."""
        item = event.GetItem()
        if not item.IsOk():
            return
        self._pending_folder_item = item
        timer = getattr(self, "_folder_select_timer", None)
        if timer is not None and timer.IsRunning():
            timer.Restart(self.FOLDER_SELECT_DELAY_MS)
        else:
            self._folder_select_timer = wx.CallLater(self.FOLDER_SELECT_DELAY_MS, self._open_pending_folder)

    def on_tree_item_activated(self, event: Any) -> None:
        """Enter on a folder: open it without waiting for the selection delay
        and move to the message list (the list fills in as it loads)."""
        item = event.GetItem() if event is not None else self.tree_folders.GetSelection()
        if item is None or not item.IsOk():
            return
        if item != self.tree_folders.GetSelection():
            self.tree_folders.SelectItem(item)
        timer = getattr(self, "_folder_select_timer", None)
        if timer is not None and timer.IsRunning():
            timer.Stop()
            self._open_pending_folder()  # the selection had not opened it yet
        self.list_messages.SetFocus()
        count = len(self.messages)
        self.SetStatusText(f"Seznam zpráv: {self._view_label()}"
                           + (f", {czech_count(count, 'zpráva', 'zprávy', 'zpráv')}." if count else "."), 0)

    def _on_destroy_stop_timers(self, event: wx.WindowDestroyEvent) -> None:
        """No timer of the window may fire into it once it is destroyed.

        wx.Timer(self) keeps a raw pointer to its owner; on GTK a timer that
        fires after the owner is gone crashes the process (SIGSEGV).
        """
        if not self or event.GetEventObject() is self:  # GTK: `self` already counts as deleted
            for attr, value in list(vars(self).items()):
                if isinstance(value, (wx.Timer, wx.CallLater)):
                    value.Stop()
                    if isinstance(value, wx.CallLater):
                        setattr(self, attr, None)
        event.Skip()

    def _open_pending_folder(self) -> None:
        item = getattr(self, "_pending_folder_item", None)
        self._pending_folder_item = None
        if item is None or not item.IsOk() or item != self.tree_folders.GetSelection():
            return
        self.on_folder_selected(_TreeSelection(item))

    def sync_failure_text(self, account_id: str, payload: Dict[str, Any]) -> str:
        """Czech text of a failed sync: which account and why (§3.5)."""
        from easymail.ui.account_wizard import TEST_FAILURE_MESSAGES

        key = str(payload.get("message_key") or "")
        code = str(payload.get("code") or "INTERNAL_ERROR")
        acct = next((a for a in self.accounts if str(a.get("id")) == str(account_id)), None)
        who = f" účtu {account_label(acct)}" if acct else ""
        why = TEST_FAILURE_MESSAGES.get(key) or REMOTE_ERROR_TEXTS.get(key)
        if why is None:
            fake = type("E", (Exception,), {})()
            fake.code, fake.message_key = code, key
            why = remote_error_text(fake)
        return f"Synchronizace{who} se nezdařila: {why} (kód chyby: {key or code})"

    def set_message_list_name(self, name: str) -> None:
        """Name of the message list as screen readers say it: the folder
        chosen in the tree (the label just before the list, see _init_layout)."""
        name = str(name or "").strip() or "Seznam zpráv"
        self.lbl_message_list.SetLabel(name.replace("&", "&&"))  # no mnemonic from "&" in a name
        self.list_messages.SetName(name)
        self.panel_messages.Layout()

    def on_folder_selected(self, event: wx.TreeEvent) -> None:
        item = event.GetItem()
        if not item.IsOk():
            return
        folder_name = self.tree_folders.GetItemText(item)
        data = self.tree_folders.GetItemData(item) or {}
        role = data.get("role") if isinstance(data, dict) else None
        account_id = data.get("account_id") if isinstance(data, dict) else None
        self.SetStatusText(f"Složka: {folder_name}", 0)
        self.set_message_list_name(folder_name)

        if role in ("inbox", "sent"):
            self.show_folder_view(role, account_id)
            return
        if role == "drafts":
            self.show_drafts_view(account_id)
            return
        if role == "outbox":
            self.show_outbox_view(account_id)
            return
        if role in ("trash", "junk") or (isinstance(data, dict) and data.get("remote_name")):
            folder = self.server_folder_for_node(str(account_id or ""), data)
            if folder:
                self.show_server_folder_view(str(account_id or ""), folder)
                return
            text = {"trash": "Na serveru nebyl nalezen koš tohoto účtu.",
                    "junk": "Na serveru nebyla nalezena složka nevyžádané pošty."}.get(
                str(role), f"Složka {folder_name} na serveru není známá.") + " Spusťte synchronizaci (F5)."
            self._show_empty_view(text)
            return

        # Folders that are not synchronised yet: say so instead of pretending to be empty.
        self._view_role = "unsynced"
        self._list_generation += 1
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.txt_preview_headers.SetLabel(f"Složka {folder_name} se zatím nesynchronizuje.")
        self.SetStatusText(f"Složka {folder_name} se zatím nesynchronizuje.", 0)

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
            if msg is self._preview_msg:
                # The same row again: one key press sends "selected" and
                # "focused", list refreshes re-select it. The preview already
                # shows it; only reading state is handled.
                if not (isinstance(msg.get("outbox"), dict) or isinstance(msg.get("draft"), dict)):
                    if self._user_selected_message():
                        self._schedule_mark_read(msg)
                return
            self._preview_msg = msg
            if self._body_fetch_timer is not None:
                self._body_fetch_timer.Stop()  # the previous message is no longer wanted

            if isinstance(msg.get("outbox"), dict):
                item = msg["outbox"]
                self.txt_preview_headers.SetLabel(
                    f"{msg.get('status')} | {clean_sender} | Předmět: {clean_subj} | Zařazeno: {clean_date}"
                )
                self._update_preview_attachments([])
                self.txt_preview.SetValue(outbox_state_explanation(item))
                self.SetStatusText(f"{msg.get('status')}: {clean_subj}. Enter otevře možnosti.", 0)
                return

            if isinstance(msg.get("draft"), dict):
                # Local draft: its text is already here; nothing to fetch from a server.
                self.txt_preview_headers.SetLabel(
                    f"Koncept | {clean_sender} | Předmět: {clean_subj} | Uloženo: {clean_date}"
                )
                self._update_preview_attachments([])
                self.txt_preview.SetValue(body or "")
                self.SetStatusText(f"Koncept: {clean_subj}, {clean_sender}. Enter koncept otevře.", 0)
                return

            self._show_preview_headers(msg)

            atts = msg.get("attachments", [])
            self._update_preview_attachments(atts)

            if body and body.strip():
                self.txt_preview.SetValue(clean_display_text(body))
                if not atts and self.core and not msg.get("body_loaded"):
                    self._request_message_body(msg, wait_for_rest=True)
            else:
                self.txt_preview.SetValue("Načítám tělo zprávy...")
                if self.core:
                    self._request_message_body(msg, wait_for_rest=True)

            auth = msg.get("authentication") or {}
            warning = f" {auth.get('text_cs')}" if auth.get("verdict") == "fail" and auth.get("text_cs") else ""
            self.SetStatusText(f"Zpráva: {clean_subj} od {clean_sender}.{warning}", 0)
            if self._user_selected_message():
                self._schedule_mark_read(msg)
            elif self._mark_read_timer is not None:
                self._mark_read_timer.Stop()

    def _user_selected_message(self) -> bool:
        """The user chose the row (keyboard or mouse in the list), as opposed
        to the application selecting it while loading or updating the list."""
        if getattr(self, "_programmatic_selection", False):
            return False
        focus = wx.Window.FindFocus()
        return focus is not None and focus in (self.list_messages, self.txt_preview)

    def _schedule_mark_read(self, msg: Dict[str, Any]) -> None:
        """Setting "mark read on display": immediately or after the set delay,
        and only if the same message is still selected then."""
        if self._mark_read_timer is not None:
            self._mark_read_timer.Stop()
        if not is_unread(msg) or msg.get("local_only") or not self.settings.get("display.mark_read_on_view"):
            return
        delay = int(self.settings.get("display.mark_read_delay") or 0)
        if delay <= 0:
            self.change_flag(msg, "seen", True, quiet=True)
            return
        if self._mark_read_timer is None:
            self._mark_read_timer = wx.Timer(self)
            self.Bind(wx.EVT_TIMER, lambda _e: self._mark_read_due(), self._mark_read_timer)
        self._mark_read_target = msg
        self._mark_read_timer.StartOnce(delay * 1000)

    def _mark_read_due(self) -> None:
        msg = getattr(self, "_mark_read_target", None)
        if msg is not None and self._get_selected_message() is msg and is_unread(msg):
            self.change_flag(msg, "seen", True, quiet=True)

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
        elif not (event.ControlDown() or event.AltDown() or event.ShiftDown()) and 32 < kc < 127:
            # Single-letter shortcuts: off by default, enabled one by one (§11.1, §13).
            action_id = self.registry.single_letter_action(chr(kc), ActionScope.MESSAGE_LIST)
            if action_id:
                self.on_action(action_id)
                return
        event.Skip()

    def open_message_reader(self, msg: Dict[str, Any]) -> None:
        if isinstance(msg.get("draft"), dict):
            self.open_selected_draft(msg)
            return
        if isinstance(msg.get("outbox"), dict):
            self.handle_outbox_item(msg["outbox"])
            return
        # One Enter can reach us twice on GTK (key press and row activation of
        # the native list): one reading window.
        now = time.monotonic()
        last = getattr(self, "_last_reader_open", None)
        if last is not None and last[0] is msg and now - last[1] < 0.5:
            return
        self._last_reader_open = (msg, now)
        if is_unread(msg) and not msg.get("local_only") and self.settings.get("display.mark_read_on_view"):
            self.change_flag(msg, "seen", True, quiet=True)  # opened in its own window: read now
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
            settings=self.settings,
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

    def _list_account_folders(self, account_id: str) -> List[Dict[str, Any]]:
        if not self.core or not hasattr(self.core, "list_folders"):
            return []
        try:
            parsed = json.loads(self.core.list_folders(account_id))
        except Exception:
            return []
        folders = parsed if isinstance(parsed, list) else []
        self._folder_cache[str(account_id)] = folders
        return folders

    def _cached_account_folders(self, account_id: str) -> List[Dict[str, Any]]:
        """Folder records for opening a folder: from the last read, without a
        database call on the GUI thread per folder switch (§10.5). The cache is
        refreshed by every full read and dropped by every event with folders."""
        cached = self._folder_cache.get(str(account_id))
        return cached if cached is not None else self._list_account_folders(account_id)

    def _note_folder_changes(self, event_type: str, payload: Dict[str, Any], account_id: Optional[str]) -> None:
        """Drop the cached folder records of an account when its folders may
        have changed. Sync batches repeat the known folder list; they keep the
        cache while the set of folder names stays the same (no database read
        per batch)."""
        account = str(account_id or payload.get("account_id") or payload.get("id") or "")
        if event_type.startswith(("folder.created", "folder.renamed", "folder.deleted", "folders.",
                                  "account.")):
            self._forget_cached_folders(account or None)
            return
        folders = payload.get("folders")
        if folders is None:
            return
        cached = self._folder_cache.get(account)
        if cached is None:
            return
        known = {str(f.get("remote_name")) for f in cached if isinstance(f, dict)}
        names = {str(f.get("remote_name") or f.get("name") or f) if isinstance(f, dict) else str(f)
                 for f in folders or []}
        if names != known:  # a folder was added or removed on the server
            self._forget_cached_folders(account)

    def _forget_cached_folders(self, account_id: Optional[str] = None) -> None:
        if account_id:
            self._folder_cache.pop(str(account_id), None)
        else:
            self._folder_cache.clear()

    def _run_remote_message_op(
        self,
        msg: Dict[str, Any],
        call: Any,
        progress: str,
        success: str,
        removes_from_list: bool,
    ) -> None:
        """Run a server operation off the GUI thread; the list changes only
        after the server confirmed it (§4.3). Failures keep the message."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        self.SetStatusText(progress, 0)

        def _worker() -> None:
            try:
                outcome = json.loads(call()).get("outcome")
                wx.CallAfter(self._on_remote_message_op_done, msg_id, outcome, None, success, removes_from_list)
            except Exception as e:  # stable code/message_key from the core
                wx.CallAfter(self._on_remote_message_op_done, msg_id, None, e, success, removes_from_list)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_remote_message_op_done(
        self,
        msg_id: str,
        outcome: Optional[str],
        error: Optional[Exception],
        success: str,
        removes_from_list: bool,
    ) -> None:
        if error is not None:
            text = remote_error_text(error)
            self.SetStatusText(text, 0)
            wx.MessageBox(text, "Operace se zprávou se nezdařila", wx.OK | wx.ICON_WARNING, self)
            return
        if outcome == "marked_deleted":
            success += (" Server nepodporuje přesun, proto byla zpráva zkopírována a původní označena ke smazání; "
                        "zmizí při příštím úklidu složky.")
        if removes_from_list:
            self._remove_message_from_list_and_refocus(msg_id)
        self.SetStatusText(success, 0)

    def move_selected_message(self, is_copy: bool = False) -> None:
        """Move or copy the selected message to a server folder (§4.3, §13)."""
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu k přesunutí nebo kopírování.", "Přesunout zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return
        if not self.core:
            self.SetStatusText("Zprávu nelze přesunout: jádro aplikace neběží.", 0)
            return
        account_id = str(msg.get("account_id") or "")
        dlg = MoveMessageDialog(
            self,
            is_copy=is_copy,
            folders=self._list_account_folders(account_id),
            source_remote_name=message_source_folder(msg),
        )
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.selected_folder:
                return
            target, label = dlg.selected_folder, dlg.selected_label or dlg.selected_folder
        finally:
            dlg.Destroy()
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        verb = "zkopírována do" if is_copy else "přesunuta do"
        self._run_remote_message_op(
            msg,
            lambda: self.core.move_message(msg_id, target, is_copy),
            f"{'Kopíruji' if is_copy else 'Přesouvám'} zprávu do složky {label}…",
            f"Zpráva byla {verb} složky {label}.",
            removes_from_list=not is_copy,
        )

    def delete_selected_message(self, permanent: bool = False) -> None:
        """Delete message to Trash or permanently with confirmation (§4.3, §13, §26.2)."""
        idx = self.list_messages.GetFirstSelected()
        if idx == wx.NOT_FOUND or idx >= len(self.messages):
            wx.MessageBox("Vyberte zprávu, kterou chcete smazat.", "Smazat zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return

        msg = self.messages[idx]
        if isinstance(msg.get("draft"), dict):
            self.delete_selected_draft(msg)
            return
        if isinstance(msg.get("outbox"), dict):
            self.handle_outbox_item(msg["outbox"])
            return
        subj = clean_header_text(msg.get("subject", "")) or "(bez předmětu)"
        if not permanent and self.view_folder_special_use() == "\\trash":
            permanent = True  # already in Trash: Delete means permanent delete, always confirmed
        if permanent:
            # Always confirmed; cannot be disabled (§26.2, §28).
            confirm = wx.MessageBox(
                f"Opravdu chcete zprávu „{subj}“ trvale odstranit ze serveru? Tuto akci nelze vrátit.",
                "Trvale smazat zprávu",
                wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING,
                self,
            )
            if confirm != wx.YES:
                return
        if not self.core:
            self.SetStatusText("Zprávu nelze smazat: jádro aplikace neběží.", 0)
            return

        msg_id = str(msg.get("id") or msg.get("uid") or "")
        self._run_remote_message_op(
            msg,
            lambda: self.core.delete_message(msg_id, permanent),
            "Mažu zprávu…" if permanent else "Přesouvám zprávu do koše…",
            f"Zpráva „{subj}“ byla trvale smazána." if permanent else f"Zpráva „{subj}“ byla přesunuta do koše.",
            removes_from_list=True,
        )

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
        """Search all messages (Ctrl+Shift+F). Focus the accessible search box."""
        self.focus_search()

    #: Typing pause after which the search runs.
    SEARCH_TYPING_DELAY_MS = 400

    def on_search_text(self, _event: wx.CommandEvent) -> None:
        self._search_timer.StartOnce(self.SEARCH_TYPING_DELAY_MS)

    def on_search_enter(self, _event: wx.CommandEvent) -> None:
        """Enter: search now and move to the results."""
        self._search_timer.Stop()
        self._run_search(focus_results=True)

    def _reset_search(self) -> None:
        """A new view: forget the search and empty the box (no text event)."""
        self._search_generation += 1
        self._active_search = ""
        self.last_search_summary = ""
        if hasattr(self, "_search_timer"):
            self._search_timer.Stop()
        if hasattr(self, "txt_search") and self.txt_search.GetValue():
            self.txt_search.ChangeValue("")

    def _refresh_search(self) -> None:
        """The folder's data changed during a search: run it again quietly."""
        self._search_timer.StartOnce(self.SEARCH_TYPING_DELAY_MS)

    def _run_search(self, focus_results: bool) -> None:
        """Full-text search in the core over the current view (§14).

        The database is read on a worker thread; a newer search, Escape or a
        folder switch supersedes a running one and its result is dropped. An
        empty box shows the whole folder again.
        """
        term = self.txt_search.GetValue().strip()
        if not term:
            if self._active_search or focus_results:  # Enter in an empty box: the whole folder
                self.cancel_search()
            return
        self._active_search = term
        if self._view_role in ("drafts", "outbox"):
            self.search_local_items(term, focus_results)
            return
        if not self.core or not hasattr(self.core, "search_messages"):
            self.SetStatusText("Vyhledávání není k dispozici: jádro aplikace neběží.", 0)
            return

        self._search_generation += 1
        generation = self._search_generation
        folder_target = self._current_folder_id
        scope_label = self._view_label()
        self.SetStatusText(f"Vyhledávám „{term}“ v rozsahu {scope_label}…", 0)

        def _search_worker() -> None:
            result: Optional[Dict[str, Any]] = None
            error: Optional[str] = None
            try:
                # First page at once; the counts (all matches, unsearched
                # bodies) follow in a second step (§10.5, §14).
                raw = self.core.search_messages(term, folder_id=folder_target, limit=self.SEARCH_RESULT_LIMIT,
                                                with_counts=False)
                parsed = json.loads(raw) if isinstance(raw, str) else raw
                if isinstance(parsed, dict):
                    result = parsed
                else:
                    error = "neočekávaná odpověď jádra"
            except Exception as exc:  # error code only; never the search text
                error = str(getattr(exc, "code", "") or type(exc).__name__)
            wx.CallAfter(self._on_search_completed, generation, folder_target, term, scope_label, result, error,
                         focus_results)
            if result is None or not result.get("counts_pending") or not hasattr(self.core, "search_counts"):
                return
            counts: Optional[Dict[str, Any]] = None
            try:
                raw_counts = self.core.search_counts(term, folder_id=folder_target)
                parsed_counts = json.loads(raw_counts) if isinstance(raw_counts, str) else raw_counts
                counts = parsed_counts if isinstance(parsed_counts, dict) else None
            except Exception:
                counts = None
            wx.CallAfter(self._on_search_counts, generation, folder_target, term, scope_label, result, counts)

        threading.Thread(target=_search_worker, daemon=True).start()

    def _on_search_completed(
        self,
        generation: int,
        folder_target: str,
        term: str,
        scope_label: str,
        result: Optional[Dict[str, Any]],
        error: Optional[str],
        focus_results: bool = True,
    ) -> None:
        """Show a search result on the GUI thread unless it was superseded."""
        if (generation != self._search_generation or folder_target != self._current_folder_id
                or term != self._active_search):
            return
        if result is None:
            self.SetStatusText(f"Vyhledávání se nezdařilo ({error}).", 0)
            return
        # Rows already in the folder keep their dict: a read / star change
        # in the results is the same change in the folder (and back).
        known = {self._message_key(m): m for m in self.all_messages}
        self.messages = [known.get(self._message_key(m), m) for m in result.get("messages") or []]
        self.last_search_summary = search_summary_text(term, scope_label, result)
        self._populate_message_list()
        if focus_results and self.messages:
            self.list_messages.SetFocus()
        self.SetStatusText(self.last_search_summary, 0)

    def _on_search_counts(
        self,
        generation: int,
        folder_target: str,
        term: str,
        scope_label: str,
        result: Dict[str, Any],
        counts: Optional[Dict[str, Any]],
    ) -> None:
        """Second step of a search: announce the complete summary, unless the
        search was superseded meanwhile."""
        if generation != self._search_generation or folder_target != self._current_folder_id:
            return
        if counts is None:
            self.last_search_summary = (search_summary_text(term, scope_label, result).rstrip(".")
                                        .replace(", celkový počet se zjišťuje", "")
                                        + ", celkový počet se nepodařilo zjistit.")
        else:
            self.last_search_summary = search_summary_text(term, scope_label,
                                                           dict(result, **counts, counts_pending=False))
        self.SetStatusText(self.last_search_summary, 0)

    def on_search_key_down(self, event: wx.KeyEvent) -> None:
        """Escape cancels a running search, clears it and restores the folder."""
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.cancel_search()
            self.list_messages.SetFocus()
            return
        event.Skip()

    def cancel_search(self) -> None:
        """Drop any running search and show the current folder again."""
        self._search_generation += 1
        self._search_timer.Stop()
        self._active_search = ""
        self.last_search_summary = ""
        self.restore_current_folder_messages()

    def search_local_items(self, term: str, focus_results: bool = True) -> None:
        """Drafts and queued messages are local: search their own fields (subject,
        recipients, draft text) instead of the server-message index (§14)."""
        needle = term.lower()

        def text_of(row: Dict[str, Any]) -> str:
            item = row.get("draft") or row.get("outbox") or {}
            parts = [row.get("subject"), row.get("sender"), item.get("body"),
                     " ".join(str(r) for r in (item.get("to") or item.get("recipients") or []))]
            return " ".join(str(p or "") for p in parts).lower()

        self.messages = [m for m in self.all_messages if needle in text_of(m)]
        self._populate_message_list()
        where = "v Konceptech" if self._view_role == "drafts" else "ve frontě K odeslání"
        self.last_search_summary = (f"Hledání „{term}“ {where}: "
                                    + czech_count(len(self.messages), "výsledek", "výsledky", "výsledků")
                                    + f" z {len(self.all_messages)}. Escape hledání zruší.")
        self.SetStatusText(self.last_search_summary, 0)
        if self.messages and focus_results:
            self.list_messages.SetFocus()

    def restore_current_folder_messages(self) -> None:
        """Restore full message list for current folder."""
        self._active_search = ""
        if self.txt_search.GetValue():
            self.txt_search.ChangeValue("")  # no text event: nothing to search
        local = self._view_role in ("drafts", "outbox")
        self.messages = list(self.all_messages) if local else self.ordered_view(self.all_messages)
        self._populate_message_list()
        self.SetStatusText(f"Nalezeno zpráv: {len(self.messages)}", 0)

    def toggle_search_box(self, show: Optional[bool] = None, remember: bool = True) -> None:
        """Show or hide the search box over the message list (Zobrazit menu).
        Hiding it ends a search (the whole folder is shown) and moves focus
        out of it; the choice is remembered."""
        show = (not self.search_visible) if show is None else bool(show)
        if not show:
            if wx.Window.FindFocus() is self.txt_search:
                self.list_messages.SetFocus()
            if self._active_search or self.txt_search.GetValue():
                self.cancel_search()
        self.panel_messages.GetSizer().Show(self._search_sizer, show, recursive=True)
        self.panel_messages.Layout()
        self.search_visible = show
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()
        saved = self.save_setting("display.show_search", show) if remember else ""
        action = self.registry.get("edit.search_messages") if self.registry else None
        key = getattr(action, "current_shortcut", None)
        again = f"Znovu ho zobrazí {key} nebo Zobrazit, Zobrazit nebo skrýt pole pro vyhledávání." if key else             "Znovu ho zobrazí Zobrazit, Zobrazit nebo skrýt pole pro vyhledávání."
        text = "Pole pro vyhledávání zobrazeno." if show else f"Pole pro vyhledávání skryto. {again}"
        self.SetStatusText(text + saved, 0)

    def focus_search(self) -> None:
        """Focus the search box (Ctrl+Shift+F; shown first if hidden)."""
        if not self.search_visible:
            self.toggle_search_box(True)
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

    def _request_message_body(self, msg: Dict[str, Any], wait_for_rest: bool = False) -> None:
        """Show the body from the local encrypted cache at once; otherwise ask the
        backend once, asynchronously. The GUI thread never waits for the network
        nor for the database (§3.2, §10.5): when another thread holds it, the
        cache is read by a worker. `wait_for_rest`: a body that has to come from
        the server is fetched only once the selection rests (arrowing past
        messages downloads nothing)."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        peek = getattr(self.core, "peek_cached_message", None)
        raw = None
        if callable(peek):
            try:
                raw = peek(msg_id)
            except Exception:
                raw = None
        if isinstance(raw, str):
            try:
                info = json.loads(raw)
            except ValueError:
                info = {}
            if info.get("busy"):
                self._load_cached_body_in_background(msg, wait_for_rest)
            elif not self._show_cached_body(msg, info):
                self._fetch_body_from_server(msg, wait_for_rest)
            return

        # Older core (and test doubles): blocking cache calls.
        if hasattr(self.core, "get_cached_message_body"):
            try:
                cached = self.core.get_cached_message_body(msg_id)
            except Exception:
                cached = None
            if cached:
                if "authentication" not in msg and hasattr(self.core, "get_message_authentication"):
                    try:
                        raw_auth = self.core.get_message_authentication(msg_id)
                        if raw_auth:
                            self._set_authentication(msg, json.loads(raw_auth))
                    except Exception:
                        pass
                self._on_body_fetched_direct(msg_id, cached, None)
                return
        self._fetch_body_from_server(msg)

    def _show_cached_body(self, msg: Dict[str, Any], info: Dict[str, Any]) -> bool:
        """Apply a cache result (`peek_cached_message`); False when nothing is stored."""
        body = info.get("body")
        if not isinstance(body, str) or not body.strip():
            return False
        auth = info.get("authentication")
        if isinstance(auth, dict) and "authentication" not in msg:
            self._set_authentication(msg, auth)
        self._on_body_fetched_direct(str(msg.get("id") or msg.get("uid") or ""), body, None)
        return True

    def _load_cached_body_in_background(self, msg: Dict[str, Any], wait_for_rest: bool) -> None:
        """The database is busy: read the cache in a worker (GIL released while
        it waits) and show the result only if the message is still selected."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        load = getattr(self.core, "load_cached_message", None)
        if not callable(load):
            self._fetch_body_from_server(msg, wait_for_rest)
            return

        def done(raw: Any) -> None:
            if not self or self._current_selected_msg_id != msg_id:
                return  # the user moved on
            try:
                info = json.loads(raw) if isinstance(raw, str) else {}
            except ValueError:
                info = {}
            if not self._show_cached_body(msg, info):
                self._fetch_body_from_server(msg, wait_for_rest)

        def work() -> None:
            try:
                raw = load(msg_id)
            except Exception:
                raw = None
            wx.CallAfter(done, raw)

        threading.Thread(target=work, daemon=True).start()

    def _fetch_body_from_server(self, msg: Dict[str, Any], wait_for_rest: bool = False) -> None:
        """Ask the core for a body that is not stored locally."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        if wait_for_rest and self.BODY_FETCH_DELAY_MS > 0:
            if self._body_fetch_timer is not None:
                self._body_fetch_timer.Stop()

            def due() -> None:
                if self and self._current_selected_msg_id == msg_id:
                    self._fetch_body_from_server(msg)

            self._body_fetch_timer = wx.CallLater(self.BODY_FETCH_DELAY_MS, due)
            return
        # Re-selecting the same message (e.g. list refresh during sync) must not
        # download the same body again while a request is still running.
        if msg_id in self._body_requests_in_flight:
            return
        self._body_requests_in_flight.add(msg_id)

        params = {
            "message_id": msg_id,
            "account_id": msg.get("account_id", ""),
            "uid": msg.get("uid", 0),
            "folder": msg.get("folder", ""),
        }
        try:
            self.core.execute("message.get_body", json.dumps(params))
        except Exception as ex:
            self._body_requests_in_flight.discard(msg_id)
            self._on_body_fetched_direct(msg_id, f"Chyba při načítání textu zprávy: {ex}", [])

    def _show_preview_headers(self, msg: Dict[str, Any]) -> None:
        """Header line of the preview, with the sender authentication when known."""
        info = (f"Od: {clean_header_text(msg.get('sender', ''))} | Předmět: {clean_header_text(msg.get('subject', ''))}"
                f" | Datum: {clean_header_text(msg.get('date', ''))}")
        auth = msg.get("authentication") or {}
        if auth.get("short_cs"):
            info += f" | {auth['short_cs']}"
        self.txt_preview_headers.SetLabel(info)

    def _set_authentication(self, msg: Dict[str, Any], auth: Dict[str, Any]) -> None:
        """SPF / DKIM / DMARC result of a message (§9.3): in the preview header
        and open reading windows; a failure is also announced."""
        msg["authentication"] = auth
        selected = self._get_selected_message()
        if selected is msg:
            self._show_preview_headers(msg)
            if auth.get("verdict") == "fail" and auth.get("text_cs"):
                self.announce(str(auth["text_cs"]))
        for reader in list(getattr(self, "open_readers", [])):
            if getattr(reader, "message", None) is msg and hasattr(reader, "show_authentication"):
                reader.show_authentication()

    def _message_index(self, msg_id: str) -> Optional[int]:
        """Row of a message in the list. The selected row is checked first (it
        is the usual case: body of the message the user is on), so moving
        through a 100,000-row folder never scans the whole list (§10.5)."""
        def matches(m: Dict[str, Any]) -> bool:
            return str(m.get("id", "")) == msg_id or str(m.get("uid", "")) == msg_id

        sel = self.list_messages.GetFirstSelected()
        if 0 <= sel < len(self.messages) and matches(self.messages[sel]):
            return sel
        return next((i for i, m in enumerate(self.messages) if matches(m)), None)

    def _on_body_fetched_direct(self, msg_id: str, body_text: Optional[str], attachments: Optional[List[Dict[str, Any]]]) -> None:
        """Update message list cache and preview if the selection still matches."""
        idx = self._message_index(msg_id)
        if idx is not None:
            m = self.messages[idx]
            if body_text is not None:
                m["body"] = body_text
                m["body_loaded"] = True
            if attachments is not None:
                m["attachments"] = attachments
                if set_attachment_state(m, attachments):
                    self.list_messages.RefreshItem(idx)
            self.list_messages.RefreshItem(idx)

        if self._current_selected_msg_id == msg_id:
            if body_text is not None:
                self.txt_preview.SetValue(clean_display_text(body_text))
            if attachments is not None:
                self._update_preview_attachments(attachments)

    def _on_attachment_saved(self, filename: str, path: str, err: Optional[Exception]) -> None:
        """Result of a background attachment save (GUI thread)."""
        if err is None:
            self.SetStatusText(f"Příloha '{filename}' byla uložena", 0)
            wx.MessageBox(
                f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                "Příloha uložena",
                wx.OK | wx.ICON_INFORMATION,
                self,
            )
        else:
            self.SetStatusText("Chyba při ukládání přílohy", 0)
            wx.MessageBox(
                f"Přílohu '{filename}' se nepodařilo uložit:\n{err}",
                "Chyba při ukládání přílohy",
                wx.OK | wx.ICON_ERROR,
                self,
            )

    def _update_preview_attachments(self, attachments: List[Dict[str, Any]] | None) -> None:
        """Show or hide attachment box in preview pane with Czech labels."""
        if not attachments and not self.preview_attachments and not self.list_preview_att.IsShown():
            return  # nothing shown, nothing to show: no relayout per row (§10.5)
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
                    # May download from the server: never on the GUI thread (§3.2).
                    self.SetStatusText(f"Ukládám přílohu '{filename}'…", 0)

                    def _save_worker(m_id=msg_id, idx=att_idx, target=path, name=filename) -> None:
                        try:
                            self.core.save_message_attachment(m_id, idx, target)
                            wx.CallAfter(self._on_attachment_saved, name, target, None)
                        except Exception as err:
                            wx.CallAfter(self._on_attachment_saved, name, target, err)

                    threading.Thread(target=_save_worker, daemon=True).start()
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
        msg = self._get_selected_message()
        if msg is not None:
            read_now = not is_unread(msg)
            self.change_flag(msg, "seen", not read_now)

    def toggle_current_flagged_state(self) -> None:
        """Add or remove the star of the selected message."""
        msg = self._get_selected_message()
        if msg is not None:
            self.change_flag(msg, "flagged", not is_starred(msg))

    def change_flag(self, msg: Dict[str, Any], flag: str, value: bool, quiet: bool = False) -> None:
        """Read / star change (§6.2, §6.4): shown in the list at once, then
        sent to the server in the background. Until the server confirms it the
        row says so; offline it waits for the connection; a refusal puts the
        old state back and is announced. `quiet`: no status text on success
        (marking read on display)."""
        if not self.core or not hasattr(self.core, "change_message_flag"):
            self.SetStatusText("Stav zprávy nelze změnit: jádro aplikace neběží.", 0)
            return
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        label = {("seen", True): "přečtenou", ("seen", False): "nepřečtenou",
                 ("flagged", True): "s hvězdičkou", ("flagged", False): "bez hvězdičky"}[(flag, value)]
        before = not is_unread(msg) if flag == "seen" else is_starred(msg)
        (set_read_state if flag == "seen" else set_star_state)(msg, value)
        msg["flag_unconfirmed"] = True
        self.refresh_message_row(msg)
        if not quiet:
            self.SetStatusText(f"Zpráva označena jako {label}.", 0)
        self._in_background(
            lambda: self.core.change_message_flag(msg_id, flag, value),
            lambda status, error: self._on_flag_changed(msg, flag, before, label, status, error, quiet),
        )

    def _on_flag_changed(self, msg: Dict[str, Any], flag: str, before: bool, label: str,
                         status: Optional[str], error: Optional[Exception], quiet: bool = False) -> None:
        msg.pop("flag_unconfirmed", None)
        if error is not None:
            (set_read_state if flag == "seen" else set_star_state)(msg, before)
            self.refresh_message_row(msg)
            text = f"Zprávu se nepodařilo označit jako {label}: {remote_error_text(error)}"
            self.SetStatusText(text, 0)
            self.announce(text)
            return
        msg["pending_flags"] = status == "pending"
        self.refresh_message_row(msg)
        if status == "pending" and not quiet:
            self.SetStatusText(f"Zpráva je označena jako {label}; změna se na server odešle po připojení.", 0)

    def refresh_message_row(self, msg: Dict[str, Any]) -> None:
        """Redraw the row of this message (and the reader windows showing it)."""
        for idx, m in enumerate(self.messages):
            if m is msg:
                self.list_messages.RefreshItem(idx)
                break
        for reader in list(getattr(self, "open_readers", [])):
            if getattr(reader, "message", None) is msg and hasattr(reader, "show_read_state"):
                reader.show_read_state()

    def on_server_flags_updated(self, payload: Dict[str, Any]) -> None:
        """Read / star changes and removals made by another program or device,
        found by the sync (§6.3 syncing_flags): applied to the open list at once."""
        changed = {str(c.get("id")): c for c in payload.get("changed") or [] if isinstance(c, dict)}
        removed = {str(r) for r in payload.get("removed") or []}
        if not changed and not removed:
            return
        touched = False
        for m in self.all_messages:
            c = changed.get(str(m.get("id")))
            if c is not None and not m.get("flag_unconfirmed"):
                touched |= take_flag_state(m, {"is_read": c.get("is_read"), "is_flagged": c.get("is_flagged")})
        if removed and any(str(m.get("id")) in removed for m in self.all_messages):
            index = self.list_messages.GetFirstSelected()
            self.all_messages = [m for m in self.all_messages if str(m.get("id")) not in removed]
            self.messages = self.ordered_view(self.all_messages)
            # The neighbour takes the place of a removed selected message.
            self._populate_message_list(preferred_index=max(index, 0))
            return
        if touched:
            sort_key, _desc, view_filter, _threads = self._order_state()
            if view_filter != "all" or sort_key == "read":
                self.messages = self.ordered_view(self.all_messages)  # filter / order by state
                self._populate_message_list()
            else:
                self.list_messages.Refresh()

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

    def toggle_preview(self, remember: bool = True) -> None:
        """F8: show or hide the preview pane; the choice is remembered
        (`remember=False` when applying the stored setting itself)."""
        if self.preview_visible:
            # Focus inside the hidden pane would be lost: back to the list.
            focus = wx.Window.FindFocus()
            in_preview = focus is not None and (focus is self.preview_panel or self.preview_panel.IsDescendant(focus))
            self.splitter_vertical.Unsplit(self.preview_panel)
            self.preview_visible = False
            if in_preview:
                self.list_messages.SetFocus()
            text = "Náhled zprávy skryt"
        else:
            # The same two panes as at start: the list's panel, not the list itself
            # (the splitter only accepts its own children).
            self.splitter_vertical.SplitHorizontally(self.panel_messages, self.preview_panel, 350)
            self.preview_panel.Show()
            self.preview_visible = True
            text = "Náhled zprávy zobrazen"
        saved = self.save_setting("display.show_preview", self.preview_visible) if remember else ""
        self.SetStatusText(text + saved, 0)
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()

    def show_settings_dialog(self) -> None:
        """Settings (§27.4): stored in the encrypted database and applied at once."""
        dlg = SettingsDialog(self, settings=self.settings, accounts=self.accounts, core=self.core)
        try:
            answer = dlg.ShowModal()
            panel = getattr(dlg, "storage_panel", None)
            if panel is not None and panel.restart_requested:
                wx.CallAfter(self.restart_application)
                return
            if answer != wx.ID_OK or dlg.result is None:
                self.SetStatusText("Změny nastavení zrušeny", 0)
                return
            updated = dlg.result
        finally:
            dlg.Destroy()
        changed = updated.changed_keys(self.settings)
        if not changed:
            self.SetStatusText("Nastavení se nezměnilo.", 0)
            return
        try:
            if not self.core:
                raise RuntimeError("jádro aplikace neběží")
            updated.save(self.core)
        except Exception as e:
            text = f"Nastavení se nepodařilo uložit ({getattr(e, 'code', e)}); nic se nezměnilo."
            wx.MessageBox(text, "Nastavení", wx.OK | wx.ICON_ERROR, self)
            self.SetStatusText(text, 0)
            return
        self.settings = updated
        self.apply_settings(changed=changed)
        restart = [k for k in changed if BY_KEY[k].restart]
        self.SetStatusText("Nastavení uloženo." + (" Některé změny se projeví po restartu." if restart else ""), 0)

    def show_contacts_dialog(self) -> None:
        def _on_compose_to(email_addr: str) -> None:
            self.open_new_composer(initial_draft={"to": [email_addr]})

        dlg = AccessibleContactsDialog(self, core=self.core, on_compose_to=_on_compose_to)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_rules_dialog(self, prefill_sender: Optional[str] = None) -> None:
        dlg = MessageRulesDialog(self, core=self.core, prefill_sender=prefill_sender, accounts=self.accounts)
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
            accounts=self.accounts,
        )
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_event_log_dialog(self) -> None:
        dlg = EventLogDialog(self, events=list(self.event_log.lines))
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_diagnostics_dialog(self) -> None:
        """Diagnostic information (§16): the full report is shown before it is saved."""
        from easymail.ui.diagnostics_dialog import DiagnosticsDialog
        from easymail.ui.menu import APP_VERSION

        if self.core is None or not hasattr(self.core, "diagnostic_report"):
            wx.MessageBox("Diagnostické informace nejsou dostupné, protože jádro aplikace neběží.",
                          "Diagnostické informace", wx.OK | wx.ICON_INFORMATION, self)
            return
        report = self.core.diagnostic_report(APP_VERSION)
        dlg = DiagnosticsDialog(self, report=report, save=self.core.save_text_file)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_shortcuts_manager(self) -> None:
        """Shortcut manager (§27.3): saved shortcuts apply at once, without a restart."""
        dlg = ShortcutManagerDialog(
            self, registry=self.registry, safe_single_letter=bool(self.settings.get("accessibility.safe_single_letter"))
        )
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.saved:
                self.SetStatusText("Změny zkratek zrušeny.", 0)
                return
        finally:
            dlg.Destroy()
        self.settings.values["accessibility.safe_single_letter"] = self.registry.safe_single_letter
        try:
            if self.core:
                self.core.save_keybindings(json.dumps(keybinding_rows(self.registry)))
                self.settings.save(self.core)
            saved = "Zkratky byly uloženy a platí okamžitě."
        except Exception as e:
            saved = f"Zkratky platí do ukončení aplikace, ale nepodařilo se je uložit ({getattr(e, 'code', e)})."
        self.rebuild_menus_and_shortcuts()
        self.SetStatusText(saved, 0)

    def apply_settings(self, initial: bool = False, changed: Optional[List[str]] = None) -> None:
        """Apply settings to the window (on start and after the settings dialog)."""
        st = self.settings
        if changed is None or "display.show_preview" in changed:
            if bool(st.get("display.show_preview")) != self.preview_visible:
                self.toggle_preview(remember=False)
        if changed is not None and "display.list_columns" in changed:
            self.list_messages.set_columns(st.get("display.list_columns"))
        order_keys = ("display.sort_key", "display.sort_descending", "display.threads")
        if changed is None or any(k in changed for k in order_keys):
            # Remembered order of the list; applied without saving it again.
            if not hasattr(self, "_sort_key"):
                self._init_view_state()
            before = self._order_state()
            self._sort_key = str(st.get("display.sort_key"))
            self._sort_descending = bool(st.get("display.sort_descending"))
            self._threads = bool(st.get("display.threads"))
            if self._order_state() != before and self.all_messages:
                self.messages = self.ordered_view(self.all_messages)
                self._populate_message_list()
            if getattr(self, "menu_bar", None) is not None:
                self.menu_bar.refresh_checks()
        if changed is not None and "sync.idle" in changed:
            if st.get("sync.idle"):
                self.ensure_idle()
            elif self.core and hasattr(self.core, "stop_idle"):
                self.core.stop_idle()  # every account
        if changed is not None and any(k.startswith("appearance.") for k in changed):
            from easymail.ui import appearance

            look_filter = appearance.current()
            if look_filter is not None:
                look_filter.apply_everywhere()
        if changed is None or "display.show_search" in changed:
            if bool(st.get("display.show_search")) != self.search_visible:
                self.toggle_search_box(bool(st.get("display.show_search")), remember=False)
        if changed is None or "display.show_status_bar" in changed:
            bar = self.GetStatusBar()
            if bar.IsShown() != bool(st.get("display.show_status_bar")):
                self.toggle_status_bar(remember=False)
        if changed is None or "display.compact_braille" in changed:
            if self._compact_braille != bool(st.get("display.compact_braille")):
                self.toggle_compact_braille(remember=False)
        self.registry.safe_single_letter = bool(st.get("accessibility.safe_single_letter"))
        if changed is None or "sync.interval_minutes" in changed:
            minutes = int(st.get("sync.interval_minutes"))
            if self._sync_timer is None:
                self._sync_timer = wx.Timer(self)
                self.Bind(wx.EVT_TIMER, lambda _e: self._on_periodic_sync(), self._sync_timer)
            self._sync_timer.Stop()
            if minutes > 0:
                self._sync_timer.Start(minutes * 60_000)
        if initial and st.get("sync.start_offline") and self.core and hasattr(self.core, "set_offline"):
            try:
                self.core.set_offline(True)
                self.SetStatusText("Offline", 1)
            except Exception:
                pass

    def startup_storage_tasks(self) -> None:
        """At start: announce a restore done at this start, then make the
        automatic backup when the newest one is older than the setting."""
        if not self.core or not hasattr(self.core, "storage_info"):
            return
        try:
            raw = self.core.take_restore_result() if hasattr(self.core, "take_restore_result") else None
            if raw:
                result = json.loads(raw)
                if result.get("ok"):
                    text = "Záloha byla obnovena. Předchozí stav databáze je uložen mezi zálohami."
                else:
                    from easymail.ui.storage_panel import restore_error_text

                    reason = restore_error_text(result, "Zálohu se nepodařilo obnovit")
                    text = f"{reason} Aplikace pokračuje s dosavadní databází, nic se nezměnilo."
                wx.MessageBox(text, "Obnova zálohy", wx.OK | wx.ICON_INFORMATION, self)
                self.SetStatusText(text, 0)
        except Exception:
            pass
        days = int(self.settings.get("storage.backup_interval_days") or 0)
        if days <= 0:
            return
        try:
            info = json.loads(self.core.storage_info())
        except Exception:
            return
        import datetime

        newest = next((b for b in info.get("backups") or [] if str(b.get("name", "")).startswith("easymail-")), None)
        if newest:
            try:
                age = datetime.datetime.now(datetime.timezone.utc) - datetime.datetime.fromisoformat(newest["modified"])
                if age < datetime.timedelta(days=days):
                    return
            except (KeyError, TypeError, ValueError):
                pass
        keep = int(self.settings.get("storage.backup_keep"))

        def done(_r: Any, error: Optional[Exception]) -> None:
            if error is not None:
                self.SetStatusText(f"Automatickou zálohu se nepodařilo vytvořit ({getattr(error, 'code', error)}).", 0)

        self._in_background(lambda: self.core.backup_database(keep), done)

    def _on_periodic_sync(self) -> None:
        if self.core and self.accounts and not self._core_offline():
            self.sync_all_accounts()

    def prefetch_new_bodies(self, messages: List[Dict[str, Any]]) -> None:
        """Body prefetch (§1, opt-in): fetch bodies of newly synced messages."""
        if not self.core or not self.settings.get("sync.prefetch_bodies") or self._core_offline():
            return
        for m in messages[:50]:
            msg_id = str(m.get("id") or "")
            if not msg_id or msg_id in self._body_requests_in_flight:
                continue
            self._body_requests_in_flight.add(msg_id)
            try:
                self.core.execute("message.get_body", json.dumps({
                    "message_id": msg_id, "account_id": m.get("account_id", ""), "uid": m.get("uid", 0),
                    "folder": m.get("folder", ""), "prefetch": True,
                }))
            except Exception:
                self._body_requests_in_flight.discard(msg_id)

    def show_account_wizard(self, account_to_edit: Optional[Dict[str, Any]] = None) -> None:
        dlg = AddAccountDialog(self, core=self.core, account_to_edit=account_to_edit)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                data = dlg.account_data
                email_addr = data.get("email_address", "").strip()

                self.SetStatusText(f"Ověřuji a připojuji účet {email_addr}...", 0)

                # The core stores the password in the OS credential store; the
                # session file only keeps non-secret data.
                save_gui_session(strip_secrets(data))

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
                    finally:
                        # The secret was handed to the core; drop it from UI memory.
                        data.pop("password", None)
                else:
                    data.pop("password", None)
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

    def action_handlers(self) -> Dict[str, Any]:
        """Every action the main window can perform (§13). Menus enable only
        these; a test fails when an enabled menu action has no entry here."""
        if getattr(self, "_handlers", None) is None:
            self._handlers = {
                "app.exit": self.Close,
                "help.about": lambda: show_about_dialog(self),
                "help.event_log": self.show_event_log_dialog,
                "help.diagnostics": self.show_diagnostics_dialog,
                "file.import_export": self.show_import_export_dialog,
                "tools.accounts": self.show_account_manager,
                "tools.contacts": self.show_contacts_dialog,
                "tools.rules": self.show_rules_dialog,
                "tools.shortcuts": self.show_shortcuts_manager,
                "tools.settings": self.show_settings_dialog,
                "msg.new": self.open_new_composer,
                "msg.reply": lambda: self.reply_to_selected(reply_all=False),
                "msg.reply_all": lambda: self.reply_to_selected(reply_all=True),
                "msg.forward": self.forward_selected,
                "msg.move": lambda: self.move_selected_message(is_copy=False),
                "msg.copy": lambda: self.move_selected_message(is_copy=True),
                "msg.delete": lambda: self.delete_selected_message(permanent=False),
                "msg.delete_permanent": lambda: self.delete_selected_message(permanent=True),
                "msg.mark_read": self.toggle_current_read_state,
                "msg.undo_send": self.undo_last_send,
                "sync.all": self.sync_all_accounts,
                "sync.outbox": self.send_pending_outbox,
                "edit.quick_filter": self.quick_filter,
                "edit.search_messages": self.focus_search,
                "edit.undo": lambda: self._text_command("Undo", "CanUndo", "Není co vrátit zpět."),
                "edit.redo": lambda: self._text_command("Redo", "CanRedo", "Není co opakovat."),
                "edit.cut": lambda: self._text_command("Cut", "CanCut", "Není vybrán text k vyjmutí."),
                "edit.copy": lambda: self._text_command("Copy", "CanCopy", "Není vybrán text ke kopírování."),
                "edit.paste": lambda: self._text_command("Paste", "CanPaste", "Ve schránce není text k vložení."),
                "edit.select_all": lambda: self._text_command("SelectAll", None, "Kurzor není v textovém poli."),
                "msg.toggle_star": self.toggle_current_flagged_state,
                "view.focus_folders": self.focus_folders,
                "view.focus_messages": self.focus_messages,
                "view.focus_preview": self.focus_preview,
                "view.toggle_preview": self.toggle_preview,
            }
            self._handlers.update(self.extra_action_handlers())
        return self._handlers

    def extra_action_handlers(self) -> Dict[str, Any]:
        """Reading, view, folder and maintenance handlers (see main_actions.py)."""
        return self.view_action_handlers()

    def has_action(self, action_id: str) -> bool:
        return action_id in self.action_handlers()

    def _focused_text_control(self) -> Optional[wx.Window]:
        focus = wx.Window.FindFocus()
        if isinstance(focus, (wx.TextCtrl, wx.ComboBox, wx.SearchCtrl)):
            return focus
        return None

    def _text_command(self, method: str, can: Optional[str], nothing: str) -> None:
        """Standard editing command on the focused text field (§26.2)."""
        ctrl = self._focused_text_control()
        if ctrl is not None and (can is None or getattr(ctrl, can)()):
            getattr(ctrl, method)()
        else:
            self.SetStatusText(nothing, 0)

    def _text_field_takes_precedence(self, action_id: str) -> bool:
        """When a text field has focus, Delete / Shift+Delete edit text (§13)."""
        ctrl = self._focused_text_control()
        if ctrl is None or action_id not in ("msg.delete", "msg.delete_permanent"):
            return False
        if action_id == "msg.delete_permanent":
            ctrl.Cut()
            return True
        start, end = ctrl.GetSelection()
        if start == end:
            end = min(start + 1, ctrl.GetLastPosition())
        if end > start:
            ctrl.Remove(start, end)
        return True

    def on_action(self, action_id: str) -> None:
        """Central action dispatcher: menus, accelerators and keys all end here."""
        if self._text_field_takes_precedence(action_id):
            return
        if self._view_role in ("drafts", "outbox") and action_id in self.SERVER_MESSAGE_ACTIONS:
            # Drafts and queued messages exist only locally; server message actions do not apply.
            what = "koncepty" if self._view_role == "drafts" else "zprávy ve frontě k odeslání"
            self.SetStatusText(f"Tato akce není pro {what} dostupná. Možnosti otevřete klávesou Enter.", 0)
            return
        action_id = self.ACTION_ALIASES.get(action_id, action_id)
        handler = self.action_handlers().get(action_id)
        if handler is None:
            # Never pretend: an action without a handler is reported as unavailable.
            action = self.registry.get(action_id)
            self.SetStatusText(f"Akce {action.name_cs if action else action_id} zatím není k dispozici.", 0)
            return
        handler()

    def sync_all_accounts(self) -> None:
        if not self.core:
            self.SetStatusText("Synchronizace není možná: jádro aplikace neběží.", 0)
            return
        try:
            self.last_sync_error = None
            # F5, the periodic timer and going online also refresh the open
            # folder, in the same connection as Inbox and Sent.
            folder = self._view_folder if self._view_role == "folder" else None
            params: Dict[str, Any] = {}
            if folder:
                params["extra_folders"] = {str(self._view_account_id): [folder.get("remote_name")]}
            if self.settings.get("sync.all_folders"):
                # Every other folder too, after Inbox, Sent and the open folder.
                params["all_folders"] = True
            self.core.execute("sync.all", json.dumps(params)) if params else self.core.execute("sync.all")
        except Exception as e:
            err_text = f"Chyba přihlášení nebo synchronizace: {e}"
            self.SetStatusText(err_text, 0)
            wx.MessageBox(err_text, "Chyba synchronizace", wx.OK | wx.ICON_ERROR, self)
            return
        if folder:
            self.SetStatusText(f"Probíhá synchronizace všech účtů a složky {self._view_label()}…", 0)
        else:
            self.SetStatusText("Probíhá synchronizace všech účtů…", 0)

    def _setup_shortcuts(self) -> None:
        """Accelerators from the Action Registry for actions not in a menu (§13).

        Menu items carry their own shortcut (shown after a tab, so assistive
        technology announces it); nothing here is hard-coded."""
        in_menus = set(self.menu_bar.menu_item_map.values())
        ids: Dict[str, int] = {}

        def bind(action_id: str) -> int:
            if action_id not in ids:
                ids[action_id] = wx.NewIdRef()
                self.Bind(wx.EVT_MENU, lambda _e, a=action_id: self.on_action(a), id=ids[action_id])
            return ids[action_id]

        candidates = [
            a.action_id for a in self.registry.all_actions()
            if a.action_id not in in_menus and self.has_action(a.action_id)
        ]
        self.SetAcceleratorTable(wx.AcceleratorTable(accelerator_entries(self.registry, candidates, bind)))

    def rebuild_menus_and_shortcuts(self) -> None:
        """Apply changed shortcuts without a restart (§27.3)."""
        old = self.GetMenuBar()
        self.menu_bar = EasyMailMenuBar(
            self.registry, dispatcher=self.on_action, is_available=self.has_action, is_checked=self.is_action_checked
        )
        self.SetMenuBar(self.menu_bar)
        if old is not None and old is not self.menu_bar:
            old.Destroy()
        self._setup_shortcuts()

    #: A burst of IDLE notifications (several messages at once) makes one sync.
    IDLE_SYNC_DELAY_MS = 1500

    def ensure_idle(self) -> None:
        """Watch every signed-in account's inbox with IMAP IDLE (§6.2) when the
        setting is on and the application is online; already watched ones
        are left alone."""
        if not self.core or not hasattr(self.core, "start_idle") or self._core_offline():
            return
        if not self.settings.get("sync.idle"):
            return
        for acct in self.accounts:
            account_id = str(acct.get("id") or "")
            if account_id and self._has_account_credential(acct):
                try:
                    self.core.start_idle(account_id)
                except Exception:
                    pass  # e.g. offline meanwhile; the periodic sync still runs

    def on_mailbox_changed(self, account_id: str) -> None:
        """The server reported a change of the inbox: sync that account soon
        (one sync for a burst of notifications)."""
        if not account_id or not self.core:
            return
        timers = self.__dict__.setdefault("_idle_sync_timers", {})
        timer = timers.get(account_id)
        if timer is not None and timer.IsRunning():
            timer.Restart(self.IDLE_SYNC_DELAY_MS)
            return
        timers[account_id] = wx.CallLater(self.IDLE_SYNC_DELAY_MS, self._sync_changed_account, account_id)

    def _sync_changed_account(self, account_id: str) -> None:
        if not self.core or self._core_offline():
            return
        try:
            self.core.execute("sync.account", json.dumps({"account_id": account_id}))
        except Exception:
            pass  # the next periodic sync catches up

    #: Two syncs ending together (all accounts, the open folder): one sound.
    NEW_MAIL_SOUND_GAP_S = 3.0

    def on_new_mail(self, payload: Dict[str, Any]) -> None:
        """A sync finished and stored new unread inbox mail (the core reports
        it once per sync, after all of it): the sound from the settings."""
        count = int(payload.get("count") or 0)
        if count <= 0:
            return
        if not self.settings.get("general.new_mail_sound"):
            return
        now = time.monotonic()
        if now - getattr(self, "_last_new_mail_sound", -1e9) < self.NEW_MAIL_SOUND_GAP_S:
            return
        self._last_new_mail_sound = now
        sounds.play(str(self.settings.get("general.new_mail_sound_kind") or "mail"))

    def _on_menu_open(self, event: wx.MenuEvent) -> None:
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()
        event.Skip()

    def restart_application(self) -> bool:
        """Close everything and start EasyMail again (a scheduled restore runs
        at start). An editor the user keeps open cancels the restart; the
        restore then stays scheduled for the next start."""
        kept_open = False
        for composer in list(self.open_composers):
            try:
                kept_open = not composer.Close() or kept_open  # False: the user kept editing
            except Exception:
                pass
        if kept_open:
            text = "Restart zrušen, rozepsaná zpráva zůstala otevřená. Obnova proběhne při příštím spuštění."
            self.SetStatusText(text, 0)
            wx.MessageBox(text, "Restartovat EasyMail", wx.OK | wx.ICON_INFORMATION, self)
            return False
        app = wx.GetApp()
        if app is not None:
            app.restart_requested = True
        self.Close()
        return True

    def on_close(self, event: wx.CloseEvent) -> None:
        """Safe shutdown."""
        if hasattr(self, "event_timer") and self.event_timer.IsRunning():
            self.event_timer.Stop()
        if hasattr(self, "_coalescing_timer") and self._coalescing_timer and self._coalescing_timer.IsRunning():
            self._coalescing_timer.Stop()
        for timer in self.__dict__.get("_idle_sync_timers", {}).values():
            timer.Stop()
        if self.core and hasattr(self.core, "stop_idle"):
            try:
                self.core.stop_idle()  # the IDLE connections are closed now, not at process exit
            except Exception:
                pass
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
