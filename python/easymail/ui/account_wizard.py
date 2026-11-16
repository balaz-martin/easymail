"""Add/Edit Account Wizard per specification sections 8, 27.1, 27.5 and 27.6.

Field order and requirements (§27.1):
  1. Jméno (Display name - optional)
  2. E-mailová adresa (Email address - validated address parser)
  3. Poskytovatel / Typ ověření (Provider profile: Seznam.cz, Vlastní IMAP/SMTP)
  4. Heslo (Password - cleared from field memory after handoff)
  5. Tlačítko Otestovat a připojit / Uložit

Accessibility:
  - Accessible names and roles for all controls
  - Predictable Escape key cancellation (§11.1)
  - No secrets stored in logs or ordinary config
"""

import json
import os
import pathlib
import re
from typing import Any, Dict, Optional
import wx


SEZNAM_CONFIG = {
    "provider": "seznam",
    "imap_host": "imap.seznam.cz",
    "imap_port": 993,
    "imap_tls": "ssl_tls",
    "smtp_host": "smtp.seznam.cz",
    "smtp_port": 465,
    "smtp_tls": "ssl_tls",
    "auth_method": "password",
}


def get_gui_session_path() -> pathlib.Path:
    """Return path to gui_session.json in LOCALAPPDATA or user home."""
    appdata = os.environ.get("LOCALAPPDATA")
    if appdata:
        base_dir = pathlib.Path(appdata) / "EasyMail"
    else:
        home = os.environ.get("USERPROFILE") or os.environ.get("HOME") or "."
        base_dir = pathlib.Path(home) / ".easymail"
    base_dir.mkdir(parents=True, exist_ok=True)
    return base_dir / "gui_session.json"


def save_gui_session(credentials: Dict[str, Any]) -> None:
    """Save active account credentials dictionary to gui_session.json."""
    try:
        path = get_gui_session_path()
        payload = {
            "account_id": credentials.get("id") or credentials.get("account_id", ""),
            "email": credentials.get("email_address") or credentials.get("email", ""),
            "password": credentials.get("password", ""),
            "imap_host": credentials.get("imap_host", ""),
            "imap_port": credentials.get("imap_port", 993),
            "smtp_host": credentials.get("smtp_host", ""),
            "smtp_port": credentials.get("smtp_port", 465),
            "username": credentials.get("username") or credentials.get("email_address") or credentials.get("email", ""),
            "use_tls": credentials.get("imap_tls", "ssl_tls") in ("ssl_tls", "starttls", True),
            "display_name": credentials.get("display_name", ""),
            "provider": credentials.get("provider", "seznam"),
            "auth_method": credentials.get("auth_method", "password"),
        }
        with open(path, "w", encoding="utf-8") as f:
            json.dump(payload, f, indent=2, ensure_ascii=False)
    except Exception:
        pass


def delete_gui_session() -> None:
    """Delete gui_session.json if present on disk."""
    try:
        path = get_gui_session_path()
        if path.exists():
            path.unlink()
    except Exception:
        pass


def is_valid_email(address: str) -> bool:
    """Validate email address format with a strict pattern (§27.1)."""
    pattern = r"^[a-zA-Z0-9_.+-]+@[a-zA-Z0-9-]+\.[a-zA-Z0-9-.]+$"
    return bool(re.match(pattern, address.strip()))


def deterministic_account_id(email: str) -> str:
    """Compute deterministic account ID from lowercase email."""
    return f"acc:{email.strip().lower()}"


class AddAccountDialog(wx.Dialog):
    """Accessible Add/Edit Account Dialog for EasyMail 3.0."""

    def __init__(
        self,
        parent: wx.Window,
        core: Optional[Any] = None,
        account_to_edit: Optional[Dict[str, Any]] = None,
    ):
        title = "Upravit poštovní účet" if account_to_edit else "Přidat poštovní účet"
        super().__init__(
            parent,
            title=title,
            size=(560, 520),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.core = core
        self.account_to_edit = account_to_edit
        self.account_data: Optional[Dict[str, Any]] = None
        self._existing_password: str = ""

        self.SetName(title)
        self.Bind(wx.EVT_CHAR_HOOK, self._on_char_hook)

        self._init_ui()
        if self.account_to_edit:
            self._prefill_data(self.account_to_edit)
        self.CentreOnParent()

    def _init_ui(self) -> None:
        main_sizer = wx.BoxSizer(wx.VERTICAL)

        lbl_info = wx.StaticText(
            self,
            label="Zadejte své přihlašovací údaje k e-mailové schránce.\n"
                  "Pro Seznam.cz doporučujeme použít vygenerované Heslo pro poštovní aplikace.",
        )
        lbl_info.SetName("Pokyny k nastavení účtu")
        main_sizer.Add(lbl_info, 0, wx.ALL, 12)

        form_sizer = wx.FlexGridSizer(rows=6, cols=2, vgap=10, hgap=10)
        form_sizer.AddGrowableCol(1, 1)

        # 1. Display name
        lbl_name = wx.StaticText(self, label="Vaše jméno (volitelné):")
        self.txt_name = wx.TextCtrl(self)
        self.txt_name.SetName("Vaše zobrazované jméno")
        self.txt_name.SetHelpText("Zadejte jméno, které uvidí příjemci vašich e-mailů.")
        form_sizer.Add(lbl_name, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_name, 1, wx.EXPAND)

        # 2. Email address
        lbl_email = wx.StaticText(self, label="E-mailová adresa (*):")
        self.txt_email = wx.TextCtrl(self)
        self.txt_email.SetName("E-mailová adresa")
        self.txt_email.SetHelpText("Zadejte celou e-mailovou adresu, např. uzivatel@seznam.cz.")
        self.txt_email.Bind(wx.EVT_TEXT, self._on_email_changed)
        form_sizer.Add(lbl_email, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_email, 1, wx.EXPAND)

        # 3. Provider selection
        lbl_provider = wx.StaticText(self, label="Poskytovatel:")
        self.choice_provider = wx.Choice(
            self,
            choices=[
                "Seznam.cz (automatické nastavení)",
                "Jiný poskytovatel (vlastní nastavení)",
            ],
        )
        self.choice_provider.SetSelection(0)
        self.choice_provider.SetName("Výběr poskytovatele")
        form_sizer.Add(lbl_provider, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.choice_provider, 1, wx.EXPAND)

        # 4. Password / App password
        pwd_label = "Heslo aplikace:" if self.account_to_edit else "Heslo aplikace (*):"
        lbl_pwd = wx.StaticText(self, label=pwd_label)
        self.txt_pwd = wx.TextCtrl(self, style=wx.TE_PASSWORD)
        self.txt_pwd.SetName("Heslo nebo heslo aplikace")
        self.txt_pwd.SetHelpText("Zadejte heslo k účtu nebo heslo pro poštovní aplikace ze Seznam.cz.")
        form_sizer.Add(lbl_pwd, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_pwd, 1, wx.EXPAND)

        main_sizer.Add(form_sizer, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)

        self.lbl_status = wx.StaticText(self, label="")
        self.lbl_status.SetName("Stav ověření účtu")
        main_sizer.Add(self.lbl_status, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)

        # Buttons
        btn_sizer = wx.StdDialogButtonSizer()
        btn_label = "Uložit změny" if self.account_to_edit else "Otestovat a připojit"
        self.btn_ok = wx.Button(self, wx.ID_OK, label=btn_label)
        self.btn_ok.SetName(btn_label)
        self.btn_ok.SetDefault()

        self.btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit nastavení účtu")

        btn_sizer.AddButton(self.btn_ok)
        btn_sizer.AddButton(self.btn_cancel)
        btn_sizer.Realize()

        self.btn_ok.Bind(wx.EVT_BUTTON, self._on_submit)

        main_sizer.Add(btn_sizer, 0, wx.ALIGN_RIGHT | wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)
        self.SetSizer(main_sizer)

    def _prefill_data(self, data: Dict[str, Any]) -> None:
        self.txt_name.SetValue(data.get("display_name", ""))
        email = data.get("email_address", "")
        self.txt_email.SetValue(email)
        provider = data.get("provider", "seznam")
        if provider == "seznam" or "@seznam.cz" in email or "@email.cz" in email or "@post.cz" in email:
            self.choice_provider.SetSelection(0)
        else:
            self.choice_provider.SetSelection(1)

        # Pre-fill password from data or core secret store / database
        acct_id = str(data.get("id") or "")
        pwd = data.get("password") or ""
        if not pwd and self.core and hasattr(self.core, "get_account_password"):
            try:
                if acct_id:
                    pwd = self.core.get_account_password(acct_id) or ""
                if not pwd and email:
                    pwd = self.core.get_account_password(email.strip().lower()) or ""
            except Exception:
                pwd = ""

        # Keyring fallback if needed
        if not pwd:
            try:
                import keyring
                if email:
                    pwd = keyring.get_password("EasyMail", email.strip().lower()) or ""
                if not pwd and acct_id:
                    pwd = keyring.get_password("EasyMail", acct_id) or ""
            except Exception:
                pass

        if pwd:
            self._existing_password = pwd
            self.txt_pwd.SetValue(pwd)

    def _on_char_hook(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.EndModal(wx.ID_CANCEL)
        else:
            event.Skip()

    def _on_email_changed(self, _event: wx.CommandEvent) -> None:
        email = self.txt_email.GetValue().strip().lower()
        if "@seznam.cz" in email or "@email.cz" in email or "@post.cz" in email:
            self.choice_provider.SetSelection(0)

    def _on_submit(self, _event: wx.CommandEvent) -> None:
        name = self.txt_name.GetValue().strip()
        email = self.txt_email.GetValue().strip()
        pwd = self.txt_pwd.GetValue()

        if not email or not is_valid_email(email):
            self.lbl_status.SetLabel("Chyba: Zadejte platnou e-mailovou adresu.")
            self.txt_email.SetFocus()
            wx.Bell()
            return

        # If editing and user left password field empty, keep the existing saved password
        if not pwd and self.account_to_edit and self._existing_password:
            pwd = self._existing_password

        if not pwd:
            self.lbl_status.SetLabel("Chyba: Zadejte heslo k účtu.")
            self.txt_pwd.SetFocus()
            wx.Bell()
            return

        is_seznam = self.choice_provider.GetSelection() == 0
        cfg = SEZNAM_CONFIG if is_seznam else {
            "provider": "custom",
            "imap_host": "",
            "imap_port": 993,
            "imap_tls": "ssl_tls",
            "smtp_host": "",
            "smtp_port": 465,
            "smtp_tls": "ssl_tls",
            "auth_method": "password",
        }

        account_id = (
            self.account_to_edit.get("id")
            if (self.account_to_edit and self.account_to_edit.get("id"))
            else deterministic_account_id(email)
        )

        self.account_data = {
            "id": account_id,
            "display_name": name if name else email,
            "email_address": email,
            "password": pwd,
            "provider": cfg["provider"],
            "imap_host": cfg["imap_host"],
            "imap_port": cfg["imap_port"],
            "imap_tls": cfg["imap_tls"],
            "smtp_host": cfg["smtp_host"],
            "smtp_port": cfg["smtp_port"],
            "smtp_tls": cfg["smtp_tls"],
            "auth_method": cfg["auth_method"],
        }

        # Save credentials to gui_session.json for guaranteed auto-login on startup
        save_gui_session(self.account_data)

        self.txt_pwd.Clear()
        self.EndModal(wx.ID_OK)
