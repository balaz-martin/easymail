"""Export and import of account settings (ADR 0012).

The file holds only non-secret settings; the Rust core writes, reads,
validates and compares it with the existing accounts. This module presents
the result:

* Export: choose the accounts, choose the file, a note that no passwords or
  tokens are included.
* Import: choose the file, the core analyses it, a preview lists every entry
  with its status. New accounts are chosen by default; existing accounts with
  other settings only when the user ticks them and confirms overwriting
  (§15). Entries that cannot be imported explain why. Unencrypted servers need
  the same confirmation as in the account wizard (ADR 0011). For password
  accounts the password can be entered at once or later in Správa účtů.

The accounts are then created or changed with the normal `account.create` /
`account.update` commands, so the password goes only to the OS credential
store. File and core work runs off the GUI thread.
"""

import datetime
import json
import os
import threading
from typing import Any, Callable, Dict, List, Optional, Tuple

import wx

ACCOUNT_FILE_WILDCARD = "Účty EasyMailu (*.json)|*.json|Všechny soubory (*.*)|*.*"

EXPORT_NOTE = (
    "Soubor obsahuje nastavení účtů: jména, e-mailové adresy, servery, porty, zabezpečení a přihlašovací "
    "jména. Hesla ani přihlašovací tokeny neobsahuje; po importu heslo zadáte znovu a u Gmailu "
    "a Microsoft 365 se znovu přihlásíte v prohlížeči. Soubor není šifrovaný, ukládejte ho jen na "
    "bezpečné místo."
)

STATUS_TEXT = {
    "new": "Nový účet",
    "unchanged": "Beze změny",
    "changed": "Existující účet s jiným nastavením",
    "conflict": "Nelze importovat",
    "duplicate": "Duplicitní záznam",
    "invalid": "Neplatný záznam",
}

FIELD_TEXT = {
    "display_name": "jméno",
    "incoming_protocol": "protokol příchozí pošty",
    "imap_host": "server příchozí pošty",
    "imap_port": "port příchozí pošty",
    "imap_tls": "zabezpečení příchozí pošty",
    "smtp_host": "server odchozí pošty",
    "smtp_port": "port odchozí pošty",
    "smtp_tls": "zabezpečení odchozí pošty",
    "username": "přihlašovací jméno",
}

REASON_TEXT = {
    "account_import.entry_not_object": "záznam nemá očekávanou podobu",
    "account_import.invalid_email": "neplatná e-mailová adresa",
    "account_import.invalid_name": "neplatné jméno",
    "account_import.invalid_provider": "neznámý poskytovatel",
    "account_import.invalid_auth_method": "neznámý způsob přihlášení",
    "account_import.invalid_protocol": "neznámý protokol příchozí pošty",
    "account_import.invalid_host": "neplatný název serveru",
    "account_import.invalid_port": "neplatný port",
    "account_import.invalid_security": "neznámé zabezpečení spojení",
    "account_import.invalid_username": "neplatné přihlašovací jméno",
    "account_import.oauth_provider": "přihlášení přes prohlížeč je jen pro Gmail a Microsoft 365",
    "pop3.oauth_unsupported": "Gmail a Microsoft 365 se připojují jen přes IMAP",
    "account.plaintext_oauth_refused": "Gmail a Microsoft 365 nelze používat bez šifrování",
    "account_import.duplicate_in_file": "stejná adresa je v souboru už dříve",
    "account_import.auth_method_differs": (
        "účet s touto adresou už existuje s jiným způsobem přihlášení nebo poskytovatelem; "
        "chcete-li ho nahradit, nejdříve ho odstraňte ve Správě účtů"
    ),
}

FILE_ERROR_TEXT = {
    "import.not_found": "Soubor nebyl nalezen.",
    "import.read_failed": "Soubor se nepodařilo přečíst.",
    "account_import.too_large": "Soubor je příliš velký na soubor s nastavením účtů (nejvýše 1 MiB).",
    "account_import.too_many": "Soubor obsahuje příliš mnoho účtů (nejvýše 500).",
    "account_import.not_json": "Soubor není soubor s nastavením účtů EasyMailu (není ve formátu JSON).",
    "account_import.wrong_format": "Soubor není soubor s nastavením účtů EasyMailu.",
    "account_import.newer_version": (
        "Soubor vytvořila novější verze EasyMailu. Aktualizujte EasyMail a import opakujte."
    ),
    "account_export.nothing": "Není vybraný žádný účet k exportu.",
    "export.write_failed": "Soubor se nepodařilo uložit. Zkontrolujte, že do složky lze zapisovat.",
}

SECURITY_TEXT = {"ssl_tls": "SSL/TLS", "starttls": "STARTTLS", "plaintext": "bez šifrování"}

#: Statuses the user can choose; the others are shown but never imported.
IMPORTABLE = ("new", "changed")


def error_text(error: Exception) -> str:
    key = str(getattr(error, "message_key", "") or "")
    return FILE_ERROR_TEXT.get(key, f"Operace se nezdařila ({getattr(error, 'code', '')} {key or error}).")


def default_export_name(today: Optional[datetime.date] = None) -> str:
    return f"easymail-ucty-{(today or datetime.date.today()).isoformat()}.json"


def default_export_dir() -> str:
    docs = os.path.join(os.path.expanduser("~"), "Documents")
    return docs if os.path.isdir(docs) else os.path.expanduser("~")


def server_text(account: Dict[str, Any]) -> str:
    protocol = "POP3" if account.get("incoming_protocol") == "pop3" else "IMAP"
    return (
        f"{protocol} {account.get('imap_host')}:{account.get('imap_port')} "
        f"{SECURITY_TEXT.get(str(account.get('imap_tls')), account.get('imap_tls'))}, "
        f"SMTP {account.get('smtp_host')}:{account.get('smtp_port')} "
        f"{SECURITY_TEXT.get(str(account.get('smtp_tls')), account.get('smtp_tls'))}"
    )


def entry_label(entry: Dict[str, Any]) -> str:
    """One line per entry, complete without the detail pane (screen readers, Braille)."""
    status = str(entry.get("status"))
    account = entry.get("account") or {}
    who = entry.get("label") or f"záznam {entry.get('index')}"
    if account.get("display_name") and account.get("display_name") != who:
        who = f"{account['display_name']} <{who}>"
    parts = [f"{STATUS_TEXT.get(status, status)}: {who}"]
    if status == "changed":
        parts.append("liší se " + ", ".join(FIELD_TEXT.get(f, f) for f in entry.get("changes") or []))
    elif entry.get("reason"):
        parts.append(REASON_TEXT.get(str(entry["reason"]), str(entry["reason"])))
    if entry.get("plaintext"):
        parts.append("POZOR, bez šifrování")
    if entry.get("ignored_secret"):
        parts.append("heslo ze souboru nebylo načteno")
    return "; ".join(parts)


def entry_details(entry: Dict[str, Any]) -> str:
    account = entry.get("account") or {}
    lines = [entry_label(entry)]
    if account:
        method = "přihlášení přes prohlížeč (OAuth)" if account.get("auth_method") == "oauth2" else "heslo"
        lines.append(f"Servery: {server_text(account)}.")
        lines.append(f"Přihlášení: {method}" + (f", jméno {account['username']}" if account.get("username") else "")
                     + ".")
    if entry.get("status") == "new" and account.get("auth_method") == "oauth2":
        lines.append("Po importu se přihlaste ve Správě účtů tlačítkem Přihlásit znovu.")
    if entry.get("ignored_secret"):
        lines.append("Soubor obsahoval heslo nebo token. EasyMail ho nenačetl; hesla se přenášejí jen ručně.")
    return "\n".join(lines)


def summary_text(analysis: Dict[str, Any]) -> str:
    parts = [
        f"nové {analysis.get('new', 0)}",
        f"změněné {analysis.get('changed', 0)}",
        f"beze změny {analysis.get('unchanged', 0)}",
    ]
    skipped = sum(int(analysis.get(k, 0) or 0) for k in ("conflict", "duplicate", "invalid"))
    if skipped:
        parts.append(f"nelze importovat {skipped}")
    return f"Soubor obsahuje {len(analysis.get('entries') or [])} účtů: " + ", ".join(parts) + "."


def create_params(entry: Dict[str, Any], password: str = "", allow_plaintext: bool = False) -> Dict[str, Any]:
    """Parameters of `account.create` for a new account from the file."""
    params = dict(entry["account"])
    if password and params.get("auth_method") != "oauth2":
        params["password"] = password
    if allow_plaintext:
        params["allow_plaintext"] = True
    return params


def update_params(entry: Dict[str, Any], allow_plaintext: bool = False) -> Dict[str, Any]:
    """Parameters of `account.update` for an existing account (only the settings that may change)."""
    account = entry["account"]
    params: Dict[str, Any] = {"id": entry["existing_id"], "display_name": account["display_name"]}
    if account.get("auth_method") != "oauth2":
        for key in ("incoming_protocol", "imap_host", "imap_port", "imap_tls",
                    "smtp_host", "smtp_port", "smtp_tls", "username"):
            params[key] = account[key]
    if allow_plaintext:
        params["allow_plaintext"] = True
    return params


def apply_import(
    core: Any,
    chosen: List[Dict[str, Any]],
    passwords: Optional[Dict[str, str]] = None,
    plaintext_confirmed: Optional[set] = None,
) -> Dict[str, Any]:
    """Send the chosen entries to the core. Returns what was sent and what failed."""
    passwords = passwords or {}
    plaintext_confirmed = plaintext_confirmed or set()
    result: Dict[str, Any] = {"created": [], "updated": [], "skipped": [], "failed": []}
    for entry in chosen:
        account = entry.get("account") or {}
        email = str(account.get("email_address") or entry.get("label") or "")
        status = entry.get("status")
        if status not in IMPORTABLE or not account:
            result["skipped"].append(email)
            continue
        allow = bool(entry.get("plaintext")) and email in plaintext_confirmed
        if entry.get("plaintext") and not allow:
            result["skipped"].append(email)
            continue
        try:
            if status == "new":
                core.execute("account.create", json.dumps(create_params(entry, passwords.get(email, ""), allow)))
                result["created"].append(email)
            else:
                core.execute("account.update", json.dumps(update_params(entry, allow)))
                result["updated"].append(email)
        except Exception:
            result["failed"].append(email)
    return result


def result_text(result: Dict[str, Any], without_password: List[str]) -> str:
    parts = []
    if result["created"]:
        parts.append(f"Přidáno účtů: {len(result['created'])}.")
    if result["updated"]:
        parts.append(f"Změněno účtů: {len(result['updated'])}.")
    if result["skipped"]:
        parts.append(f"Přeskočeno: {', '.join(result['skipped'])}.")
    if result["failed"]:
        parts.append(f"Nepodařilo se: {', '.join(result['failed'])}.")
    if without_password:
        parts.append(
            "Bez hesla: " + ", ".join(without_password)
            + ". Heslo zadejte ve Správě účtů tlačítkem Upravit; do té doby se pošta nestahuje."
        )
    if not parts:
        parts.append("Nic nebylo importováno.")
    return " ".join(parts)


def run_in_background(work: Callable[[], Any], done: Callable[[Any, Optional[Exception]], None]) -> None:
    def worker() -> None:
        try:
            result, error = work(), None
        except Exception as e:
            result, error = None, e
        wx.CallAfter(done, result, error)

    threading.Thread(target=worker, daemon=True).start()


def account_text(a: Dict[str, Any]) -> str:
    name, email = a.get("display_name") or "", a.get("email_address") or ""
    return f"{name} <{email}>" if name and name != email else str(email)


def chosen_indices(checked: List[int], current: int, count: int) -> List[int]:
    """What the user chose in a check list: the ticked rows, or, when none is
    ticked, the row the cursor is on. (Moving to a row and pressing Enter must
    act on that row, not on rows ticked by default.)"""
    ticked = [i for i in checked if 0 <= i < count]
    if ticked:
        return ticked
    return [current] if 0 <= current < count else []


class AccountExportDialog(wx.Dialog):
    """Choose the accounts to export: the ticked ones, else the one under the cursor."""

    def __init__(self, parent: Optional[wx.Window], accounts: List[Dict[str, Any]],
                 preselected_id: Optional[str] = None):
        super().__init__(parent, title="Export nastavení účtů", size=(620, 460),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.accounts = accounts
        self.SetName("Export nastavení účtů")
        sizer = wx.BoxSizer(wx.VERTICAL)
        hint = wx.StaticText(self, label=(
            "Mezerníkem zaškrtněte účty, které chcete exportovat. Když nezaškrtnete žádný, exportuje se účet, "
            "na kterém stojíte."))
        hint.Wrap(580)
        sizer.Add(hint, 0, wx.ALL, 10)
        lbl = wx.StaticText(self, label="Ú&čty:")
        sizer.Add(lbl, 0, wx.LEFT | wx.RIGHT, 10)
        self.list = wx.CheckListBox(self, choices=[f"{account_text(a)}; {server_text(a)}" for a in accounts])
        self.list.SetName("Účty k exportu")
        start = next((i for i, a in enumerate(accounts) if preselected_id and str(a.get("id")) == preselected_id), 0)
        if accounts:
            if preselected_id and str(accounts[start].get("id")) == preselected_id:
                self.list.Check(start, True)
            self.list.SetSelection(start)
        self.list.Bind(wx.EVT_CHECKLISTBOX, lambda _e: self._update())
        self.list.Bind(wx.EVT_LISTBOX, lambda _e: self._update())
        sizer.Add(self.list, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        buttons = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_all = wx.Button(self, label="Zaškrtnout &vše")
        self.btn_all.SetName("Zaškrtnout všechny účty")
        self.btn_all.Bind(wx.EVT_BUTTON, lambda _e: self._check_all(True))
        buttons.Add(self.btn_all, 0, wx.RIGHT, 6)
        self.btn_none = wx.Button(self, label="Zrušit &zaškrtnutí")
        self.btn_none.SetName("Zrušit zaškrtnutí všech účtů")
        self.btn_none.Bind(wx.EVT_BUTTON, lambda _e: self._check_all(False))
        buttons.Add(self.btn_none, 0)
        sizer.Add(buttons, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.lbl_choice = wx.StaticText(self, label="")
        self.lbl_choice.SetName("Co se exportuje")
        sizer.Add(self.lbl_choice, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        note = wx.StaticText(self, label=EXPORT_NOTE)
        note.Wrap(580)
        note.SetName("Upozornění k exportu účtů")
        sizer.Add(note, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        row = wx.BoxSizer(wx.HORIZONTAL)
        row.AddStretchSpacer(1)
        self.btn_ok = wx.Button(self, wx.ID_OK, label="&Exportovat…")
        self.btn_ok.SetDefault()
        row.Add(self.btn_ok, 0, wx.RIGHT, 6)
        btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        btn_cancel.SetName("Zrušit export účtů")
        row.Add(btn_cancel, 0)
        sizer.Add(row, 0, wx.EXPAND | wx.ALL, 10)
        self.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        self._update()
        self.list.SetFocus()

    def _check_all(self, value: bool) -> None:
        for i in range(self.list.GetCount()):
            self.list.Check(i, value)
        self._update()
        self.list.SetFocus()

    def chosen_accounts(self) -> List[Dict[str, Any]]:
        idx = chosen_indices(list(self.list.GetCheckedItems()), self.list.GetSelection(), len(self.accounts))
        return [self.accounts[i] for i in idx]

    def selected_ids(self) -> List[str]:
        return [str(a.get("id")) for a in self.chosen_accounts()]

    def _update(self) -> None:
        chosen = self.chosen_accounts()
        if not chosen:
            text = "Není vybraný žádný účet."
        elif len(chosen) == 1:
            text = f"Exportuje se účet {account_text(chosen[0])}."
        else:
            text = f"Exportuje se {len(chosen)} účtů: " + ", ".join(str(a.get("email_address")) for a in chosen) + "."
        self.lbl_choice.SetLabel(text)
        self.btn_ok.SetName(f"Exportovat do souboru. {text}")
        self.btn_ok.Enable(bool(chosen))


class AccountImportDialog(wx.Dialog):
    """Preview of an account import with the entries to apply."""

    def __init__(self, parent: Optional[wx.Window], analysis: Dict[str, Any], path: str):
        super().__init__(parent, title="Náhled importu účtů", size=(720, 520),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.entries: List[Dict[str, Any]] = list(analysis.get("entries") or [])
        self.SetName("Náhled importu účtů")
        sizer = wx.BoxSizer(wx.VERTICAL)
        self.lbl_summary = wx.StaticText(self, label=f"{summary_text(analysis)} Soubor: {path}")
        self.lbl_summary.Wrap(680)
        self.lbl_summary.SetName("Souhrn importu účtů")
        sizer.Add(self.lbl_summary, 0, wx.ALL, 10)
        hint = wx.StaticText(self, label=(
            "Mezerníkem zaškrtněte účty, které chcete importovat. Když nezaškrtnete žádný, importuje se účet, "
            "na kterém stojíte. Existující účet s jiným nastavením se změní jen po dalším potvrzení. Záznamy "
            "označené Nelze importovat, Neplatný, Duplicitní a Beze změny se neimportují."))
        hint.Wrap(680)
        sizer.Add(hint, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        sizer.Add(wx.StaticText(self, label="Úč&ty v souboru:"), 0, wx.LEFT | wx.RIGHT, 10)
        self.list = wx.CheckListBox(self, choices=[entry_label(e) for e in self.entries])
        self.list.SetName("Účty v souboru")
        self.list.Bind(wx.EVT_CHECKLISTBOX, self._on_check)
        self.list.Bind(wx.EVT_LISTBOX, lambda _e: self._show_details())
        sizer.Add(self.list, 1, wx.EXPAND | wx.ALL, 10)
        buttons = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_all_new = wx.Button(self, label="Zaškrtnout všechny &nové")
        self.btn_all_new.SetName("Zaškrtnout všechny nové účty")
        self.btn_all_new.Bind(wx.EVT_BUTTON, lambda _e: self._check_new())
        buttons.Add(self.btn_all_new, 0, wx.RIGHT, 6)
        self.btn_none = wx.Button(self, label="Zrušit &zaškrtnutí")
        self.btn_none.SetName("Zrušit zaškrtnutí všech účtů")
        self.btn_none.Bind(wx.EVT_BUTTON, lambda _e: self._uncheck_all())
        buttons.Add(self.btn_none, 0)
        sizer.Add(buttons, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.lbl_choice = wx.StaticText(self, label="")
        self.lbl_choice.SetName("Co se importuje")
        sizer.Add(self.lbl_choice, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        sizer.Add(wx.StaticText(self, label="&Podrobnosti vybraného účtu:"), 0, wx.LEFT | wx.RIGHT, 10)
        self.details = wx.TextCtrl(self, style=wx.TE_MULTILINE | wx.TE_READONLY, size=(-1, 90))
        self.details.SetName("Podrobnosti vybraného účtu")
        sizer.Add(self.details, 0, wx.EXPAND | wx.ALL, 10)
        self.lbl_status = wx.StaticText(self, label="")
        self.lbl_status.SetName("Stav náhledu importu")
        sizer.Add(self.lbl_status, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)
        row = wx.BoxSizer(wx.HORIZONTAL)
        row.AddStretchSpacer(1)
        self.btn_ok = wx.Button(self, wx.ID_OK, label="&Importovat vybrané")
        self.btn_ok.SetName("Importovat zaškrtnuté účty")
        self.btn_ok.SetDefault()
        self.btn_ok.Bind(wx.EVT_BUTTON, self._on_ok)
        row.Add(self.btn_ok, 0, wx.RIGHT, 6)
        btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        btn_cancel.SetName("Zrušit import účtů")
        row.Add(btn_cancel, 0)
        sizer.Add(row, 0, wx.EXPAND | wx.ALL, 10)
        self.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        if self.entries:
            self.list.SetSelection(0)
            self._show_details()
        self.list.SetFocus()

    def _show_details(self) -> None:
        i = self.list.GetSelection()
        self.details.SetValue(entry_details(self.entries[i]) if 0 <= i < len(self.entries) else "")
        self._update()

    def _on_check(self, event: wx.CommandEvent) -> None:
        i = event.GetInt()
        if 0 <= i < len(self.entries) and self.entries[i].get("status") not in IMPORTABLE and self.list.IsChecked(i):
            self.list.Check(i, False)
            self.lbl_status.SetLabel(f"Tento záznam nelze importovat: {entry_label(self.entries[i])}")
        self._update()

    def _check_new(self) -> None:
        for i, e in enumerate(self.entries):
            self.list.Check(i, e.get("status") == "new")
        self._update()
        self.list.SetFocus()

    def _uncheck_all(self) -> None:
        for i in range(self.list.GetCount()):
            self.list.Check(i, False)
        self._update()
        self.list.SetFocus()

    def _update(self) -> None:
        if not hasattr(self, "lbl_choice"):
            return
        chosen = self.chosen()
        if not chosen:
            text = "Není vybraný žádný účet, který lze importovat."
        else:
            text = f"Importuje se {len(chosen)} účtů: " + ", ".join(str(e.get("label")) for e in chosen) + "."
        self.lbl_choice.SetLabel(text)
        self.btn_ok.SetName(f"Importovat. {text}")

    def _on_ok(self, event: wx.CommandEvent) -> None:
        if not self.chosen():
            self.lbl_status.SetLabel("Není vybraný žádný účet, který lze importovat.")
            return
        event.Skip()

    def chosen(self) -> List[Dict[str, Any]]:
        idx = chosen_indices(list(self.list.GetCheckedItems()), self.list.GetSelection(), len(self.entries))
        return [self.entries[i] for i in idx if self.entries[i].get("status") in IMPORTABLE]


def _file_dialog(parent: Optional[wx.Window], title: str, style: int, default_file: str = "") -> Optional[str]:
    dlg = wx.FileDialog(parent, title, defaultDir=default_export_dir(), defaultFile=default_file,
                        wildcard=ACCOUNT_FILE_WILDCARD, style=style)
    try:
        return dlg.GetPath() if dlg.ShowModal() == wx.ID_OK else None
    finally:
        dlg.Destroy()


def _list_accounts(core: Any) -> List[Dict[str, Any]]:
    try:
        rows = json.loads(core.query("account.list", None))
    except Exception:
        return []
    return rows if isinstance(rows, list) else []


def run_account_export(parent: Optional[wx.Window], core: Any, report: Callable[[str], None],
                       run_async: Callable = run_in_background, preselected_id: Optional[str] = None) -> None:
    """Export flow: choose accounts, choose the file, write it in the background.
    `preselected_id`: the account selected where the export was started (Správa účtů)."""
    accounts = _list_accounts(core)
    if not accounts:
        report("Nejsou nastavené žádné účty k exportu.")
        return
    dlg = AccountExportDialog(parent, accounts, preselected_id=preselected_id)
    try:
        if dlg.ShowModal() != wx.ID_OK:
            report("Export účtů zrušen.")
            return
        ids = dlg.selected_ids()
    finally:
        dlg.Destroy()
    names = ", ".join(str(a.get("email_address")) for a in accounts if str(a.get("id")) in ids)
    if not ids:
        report("Není vybraný žádný účet; nic nebylo exportováno.")
        return
    path = _file_dialog(parent, "Uložit nastavení účtů", wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT, default_export_name())
    if not path:
        report("Export účtů zrušen.")
        return
    report("Exportuji nastavení účtů…")

    def done(count: Any, error: Optional[Exception]) -> None:
        if error is not None:
            text = error_text(error)
            report(text)
            wx.MessageBox(text, "Export účtů", wx.OK | wx.ICON_WARNING, parent)
            return
        report(f"Do souboru {path} bylo exportováno nastavení {count} účtů ({names}), "
               "bez hesel a přihlašovacích tokenů.")

    run_async(lambda: core.export_accounts(path, ids), done)


def _ask_password(parent: Optional[wx.Window], account: Dict[str, Any]) -> Optional[str]:
    """Password for an imported account; empty = later, None = cancel the import."""
    dlg = wx.PasswordEntryDialog(
        parent,
        f"Heslo k účtu {account.get('email_address')} ({server_text(account)}).\n\n"
        "Nechte prázdné a zadejte heslo později ve Správě účtů tlačítkem Upravit.",
        "Heslo importovaného účtu",
    )
    try:
        return dlg.GetValue() if dlg.ShowModal() == wx.ID_OK else None
    finally:
        dlg.Destroy()


def run_account_import(parent: Optional[wx.Window], core: Any, report: Callable[[str], None],
                       run_async: Callable = run_in_background,
                       on_done: Optional[Callable[[], None]] = None) -> None:
    """Import flow: choose the file, analyse it in the background, preview, confirm, apply."""
    path = _file_dialog(parent, "Importovat nastavení účtů", wx.FD_OPEN | wx.FD_FILE_MUST_EXIST)
    if not path:
        report("Import účtů zrušen.")
        return
    report("Analyzuji soubor s nastavením účtů…")

    def analysed(raw: Any, error: Optional[Exception]) -> None:
        if error is not None:
            text = error_text(error)
            report(text)
            wx.MessageBox(text, "Import účtů", wx.OK | wx.ICON_WARNING, parent)
            return
        analysis = json.loads(raw)
        if not (analysis.get("new") or analysis.get("changed")):
            report(summary_text(analysis) + " Žádný účet není k importu.")
            wx.MessageBox(summary_text(analysis) + " Žádný účet není k importu.", "Import účtů",
                          wx.OK | wx.ICON_INFORMATION, parent)
            return
        dlg = AccountImportDialog(parent, analysis, path)
        try:
            if dlg.ShowModal() != wx.ID_OK:
                report("Import účtů zrušen; nic nebylo změněno.")
                return
            chosen = dlg.chosen()
        finally:
            dlg.Destroy()
        confirmed = confirm_and_collect(parent, chosen)
        if confirmed is None:
            report("Import účtů zrušen; nic nebylo změněno.")
            return
        passwords, plaintext_ok, without_password = confirmed
        result = apply_import(core, chosen, passwords, plaintext_ok)
        passwords.clear()  # handed to the core once, which keeps them only in the OS credential store
        report(result_text(result, without_password))
        if on_done:
            on_done()

    run_async(lambda: core.analyze_accounts_file(path), analysed)


def confirm_and_collect(
    parent: Optional[wx.Window],
    chosen: List[Dict[str, Any]],
    ask_password: Callable = _ask_password,
    confirm_plaintext: Optional[Callable[[Optional[wx.Window], str], bool]] = None,
) -> Optional[Tuple[Dict[str, str], set, List[str]]]:
    """Confirm overwriting, confirm unencrypted servers, ask for passwords.

    Returns (passwords by address, addresses confirmed for no encryption,
    addresses imported without a password), or None when the user cancelled.
    """
    if confirm_plaintext is None:
        from easymail.ui.account_wizard import confirm_plaintext
    if not chosen:
        return None
    listing = "\n".join(f"  {entry_label(e)}" for e in chosen[:20])
    if len(chosen) > 20:
        listing += f"\n  … a dalších {len(chosen) - 20}"
    if wx.MessageBox(f"Importovat {len(chosen)} účtů?\n\n{listing}", "Potvrzení importu účtů",
                     wx.YES_NO | wx.ICON_QUESTION, parent) != wx.YES:
        return None
    changed = [e for e in chosen if e.get("status") == "changed"]
    if changed:
        names = ", ".join(str(e["account"]["email_address"]) for e in changed)
        if wx.MessageBox(
            f"Změnit nastavení existujících účtů podle souboru? {names}\n\n"
            "Stažená pošta a hesla zůstanou zachované.",
            "Přepsat nastavení existujících účtů", wx.YES_NO | wx.NO_DEFAULT | wx.ICON_QUESTION, parent,
        ) != wx.YES:
            return None
    plaintext_ok = set()
    for e in chosen:
        if e.get("plaintext"):
            email = str(e["account"]["email_address"])
            if confirm_plaintext(parent, f"účtu {email}"):
                plaintext_ok.add(email)
    passwords: Dict[str, str] = {}
    without_password: List[str] = []
    for e in chosen:
        account = e["account"]
        email = str(account["email_address"])
        if e.get("status") != "new" or account.get("auth_method") == "oauth2":
            continue
        if e.get("plaintext") and email not in plaintext_ok:
            continue
        value = ask_password(parent, account)
        if value is None:
            return None
        if value:
            passwords[email] = value
        else:
            without_password.append(email)
    return passwords, plaintext_ok, without_password
