"""Add/Edit Account Wizard per specification sections 8, 27.1, 27.5 and 27.6.

Field order and requirements (§27.1):
  1. Jméno (Display name - optional)
  2. E-mailová adresa (Email address - validated address parser)
  3. Poskytovatel / Typ ověření (Provider profile: Seznam.cz, Centrum.cz, Atlas.cz,
     Volný.cz, Gmail, Microsoft 365, Vlastní IMAP/SMTP)
  4. Heslo (Password - handed to the Rust core once, which stores it only in the
     OS credential store; it is never written to files or read back into Python)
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


def _password_preset(provider: str, imap_host: str, smtp_host: str) -> Dict[str, Any]:
    return {
        "provider": provider,
        "imap_host": imap_host,
        "imap_port": 993,
        "imap_tls": "ssl_tls",
        "smtp_host": smtp_host,
        "smtp_port": 465,
        "smtp_tls": "ssl_tls",
        "auth_method": "password",
    }


#: Known Czech providers with IMAP+SMTP over SSL/TLS and a password (§27.6:
#: known servers are configured automatically). Checked 2026-12-10 against the
#: servers' greetings and certificates. Atlas.cz has no own SMTP server; it is
#: run by Centrum and sends through smtp.centrum.cz. Unlike Seznam, these are
#: saved only after a successful login test of both servers.
#: Tiscali.cz is not here: it has no IMAP and its POP3 works only unencrypted;
#: it can still be set up manually after the unencrypted-connection warning.
PROVIDER_PRESETS: Dict[str, Dict[str, Any]] = {
    "seznam": SEZNAM_CONFIG,
    "centrum": _password_preset("centrum", "imap.centrum.cz", "smtp.centrum.cz"),
    "atlas": _password_preset("atlas", "imap.atlas.cz", "smtp.centrum.cz"),
    "volny": _password_preset("volny", "imap.volny.cz", "smtp.volny.cz"),
    # Gmail with a Google app password (owner decision 2026-12-14, ADR 0017):
    # for accounts outside the OAuth test-user list. Stored as provider
    # "google" with auth_method "password".
    "google_app": _password_preset("google", "imap.gmail.com", "smtp.gmail.com"),
}

#: Presets saved only after the connection test passes.
TESTED_PRESETS = ("centrum", "atlas", "volny", "google_app")

#: Shown in the wizard when "Gmail s heslem pro aplikace" is chosen.
GOOGLE_APP_PASSWORD_STEPS = (
    "Gmail s heslem pro aplikace: místo přihlášení přes Google zadáte do EasyMail "
    "zvláštní heslo, které vytvoříte ve svém účtu Google. Běžné heslo k účtu Google "
    "Gmail nepřijme.\n"
    "1. Zapněte v účtu Google dvoufázové ověření (myaccount.google.com, Zabezpečení).\n"
    "2. Otevřete stránku myaccount.google.com/apppasswords, zadejte název, například "
    "EasyMail, a zvolte Vytvořit.\n"
    "3. Google zobrazí heslo o 16 písmenech. Opište ho do pole Heslo aplikace; mezery "
    "můžete vynechat i ponechat.\n"
    "Heslo pro aplikace dává přístup k celé schránce. Kdykoli ho můžete na stejné "
    "stránce odvolat. Ve firemním účtu Google Workspace může správce hesla pro "
    "aplikace zakázat."
)

#: Added to a rejected login of a Gmail app-password account.
GOOGLE_APP_PASSWORD_REJECTED = (
    " Gmail přijímá jen heslo pro aplikace, ne běžné heslo k účtu Google. Zkontrolujte, "
    "že máte zapnuté dvoufázové ověření a že jste heslo opsali správně."
)


#: Keys that must never be written to UI session files (§5.4, §16).
SECRET_KEYS = ("password", "credential", "token", "refresh_token", "access_token")


def strip_secrets(data: Dict[str, Any]) -> Dict[str, Any]:
    """Return a copy of ``data`` without any secret fields."""
    return {k: v for k, v in data.items() if k not in SECRET_KEYS}


def get_gui_session_path() -> pathlib.Path:
    """Return path to gui_session.json in the EasyMail data directory.

    Honors ``EASYMAIL_DATA_DIR`` (same as the Rust core) so tests stay isolated.
    """
    custom = os.environ.get("EASYMAIL_DATA_DIR")
    appdata = os.environ.get("LOCALAPPDATA")
    if custom:
        base_dir = pathlib.Path(custom)
    elif appdata:
        base_dir = pathlib.Path(appdata) / "EasyMail"
    else:
        home = os.environ.get("USERPROFILE") or os.environ.get("HOME") or "."
        base_dir = pathlib.Path(home) / ".easymail"
    base_dir.mkdir(parents=True, exist_ok=True)
    return base_dir / "gui_session.json"


def save_gui_session(credentials: Dict[str, Any]) -> None:
    """Save non-secret account session data to gui_session.json (never passwords)."""
    try:
        path = get_gui_session_path()
        payload = {
            "account_id": credentials.get("id") or credentials.get("account_id", ""),
            "email": credentials.get("email_address") or credentials.get("email", ""),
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


#: Provider choices in the wizard: (key, Czech label). Order is significant.
PROVIDER_CHOICES = [
    ("seznam", "Seznam.cz, Email.cz, Post.cz (heslo pro poštovní aplikace, automatické nastavení)"),
    ("centrum", "Centrum.cz (automatické nastavení)"),
    ("atlas", "Atlas.cz (automatické nastavení)"),
    ("volny", "Volný.cz (automatické nastavení)"),
    ("google", "Gmail nebo Google Workspace (přihlášení přes Google v prohlížeči)"),
    ("google_app", "Gmail nebo Google Workspace s heslem pro aplikace (bez přihlášení v prohlížeči)"),
    ("microsoft", "Outlook.com nebo Microsoft 365 (přihlášení přes Microsoft v prohlížeči)"),
    ("custom", "Jiný poskytovatel (vlastní nastavení)"),
]

#: Providers that use OAuth2 only — never a password (§1, §27.6).
OAUTH_PROVIDERS = ("google", "microsoft")

_SEZNAM_DOMAINS = ("seznam.cz", "email.cz", "post.cz", "spoluzaci.cz", "stream.cz")
_GOOGLE_DOMAINS = ("gmail.com", "googlemail.com")
_MICROSOFT_DOMAINS = ("outlook.com", "outlook.cz", "hotmail.com", "hotmail.cz", "live.com", "live.cz", "msn.com")


def suggest_provider(email: str) -> Optional[str]:
    """Local preliminary recognition of known consumer domains (§27.6 step 2).

    Only a suggestion: custom domains may run on Google Workspace or Microsoft 365.
    """
    domain = email.strip().lower().rpartition("@")[2]
    if domain in _SEZNAM_DOMAINS:
        return "seznam"
    if domain in ("centrum.cz", "atlas.cz", "volny.cz"):
        return domain.partition(".")[0]
    if domain in _GOOGLE_DOMAINS:
        return "google"
    if domain in _MICROSOFT_DOMAINS:
        return "microsoft"
    return None


#: Transport security choices for manual setup. "plaintext" (no encryption) is
#: an owner-approved exception to §251 for testing old local servers; it is
#: last, never preselected, and needs a confirmation (confirm_plaintext).
SECURITY_CHOICES = [
    ("ssl_tls", "SSL/TLS"),
    ("starttls", "STARTTLS"),
    ("plaintext", "Bez šifrování (nedoporučujeme, jen pro testování)"),
]
DEFAULT_PORTS = {"imap": {"ssl_tls": 993, "starttls": 143, "plaintext": 143},
                 "pop3": {"ssl_tls": 995, "starttls": 110, "plaintext": 110},
                 "smtp": {"ssl_tls": 465, "starttls": 587, "plaintext": 25}}

#: Incoming protocol for manual setup. POP3 keeps mail on the server and has
#: one mailbox: no server folders, flags are local only.
PROTOCOL_CHOICES = [
    ("imap", "IMAP (doporučeno: složky a stav zpráv na serveru)"),
    ("pop3", "POP3 (jen Doručená pošta, zprávy zůstávají na serveru)"),
]

PLAINTEXT_WARNING = (
    "Opravdu se připojovat k serveru {what} bez šifrování?\n\n"
    "Nedoporučujeme to. Heslo k účtu i všechny zprávy půjdou sítí jako čitelný text: kdokoli "
    "ve stejné síti (Wi-Fi, poskytovatel, kdokoli po cestě) je může přečíst nebo změnit, a EasyMail "
    "nemůže ověřit, že mluví se skutečným serverem.\n\n"
    "Použijte to jen pro testování starého serveru ve vlastní místní síti a ideálně s heslem, "
    "které nepoužíváte nikde jinde."
)


def confirm_plaintext(parent: Optional[wx.Window], what: str) -> bool:
    """The warning before an unencrypted server is used; "Ne" is the default."""
    answer = wx.MessageBox(PLAINTEXT_WARNING.format(what=what), "Nešifrované připojení – nedoporučujeme",
                           wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, parent)
    return answer == wx.YES

_HOSTNAME_RE = re.compile(
    r"^(?=.{1,253}$)[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?"
    r"(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*$"
)


def is_valid_hostname(host: str) -> bool:
    """Plain host name or IPv4 address — no scheme, port, path or spaces."""
    return bool(_HOSTNAME_RE.match(host.strip()))


#: Czech explanations for connection test failures, keyed by message key (§3.5).
TEST_FAILURE_MESSAGES = {
    "account.invalid_server_settings": "Vyplňte adresy a porty příchozího i odchozího serveru.",
    "account.no_password": "Zadejte heslo k účtu, aby bylo možné spojení otestovat.",
    "imap.connect_failed": "Nelze se připojit k příchozímu serveru. Zkontrolujte jeho adresu a port.",
    "imap.connect_timeout": "Příchozí server neodpověděl včas. Zkontrolujte adresu, port a připojení k internetu.",
    "imap.tls_handshake_failed": (
        "Zabezpečené spojení s příchozím serverem se nepodařilo navázat nebo jeho certifikát "
        "není důvěryhodný. Zkontrolujte port a typ zabezpečení."
    ),
    "imap.starttls_unsupported": "Příchozí server nepodporuje STARTTLS. Zvolte SSL/TLS (obvykle port 993).",
    "imap.auth_rejected": "Příchozí server odmítl e-mailovou adresu nebo heslo.",
    "imap.greeting_failed": "Příchozí server neodpověděl jako server IMAP. Zkontrolujte port.",
    "imap.server_not_ready": "Příchozí server neodpověděl jako server IMAP. Zkontrolujte port.",
    "smtp.resolve_failed": "Adresu odchozího serveru se nepodařilo najít. Zkontrolujte ji.",
    "smtp.connect_failed": "Nelze se připojit k odchozímu serveru. Zkontrolujte jeho adresu a port.",
    "smtp.tls_handshake_failed": (
        "Zabezpečené spojení s odchozím serverem se nepodařilo navázat nebo jeho certifikát "
        "není důvěryhodný. Zkontrolujte port a typ zabezpečení."
    ),
    "smtp.starttls_unsupported": "Odchozí server nepodporuje STARTTLS. Zvolte SSL/TLS (obvykle port 465).",
    "smtp.starttls_failed": "Odchozí server nedokázal zahájit STARTTLS. Zvolte SSL/TLS (obvykle port 465).",
    "smtp.auth_rejected": "Odchozí server odmítl e-mailovou adresu nebo heslo.",
    "smtp.ehlo_rejected": "Odchozí server odmítl úvodní příkaz (EHLO). Zkontrolujte port a typ zabezpečení.",
    "smtp.command_failed": "Spojení s odchozím serverem se přerušilo. Zkontrolujte port a typ zabezpečení.",
    "pop3.read_failed": "Server POP3 přestal odpovídat. Zkontrolujte port a typ zabezpečení.",
    "pop3.connection_closed": (
        "Server POP3 ukončil spojení. Bývá to tím, že je schránka právě otevřená v jiném programu "
        "(POP3 dovoluje jen jedno připojení najednou), jinak zkontrolujte port a typ zabezpečení."
    ),
    "pop3.mailbox_in_use": (
        "Schránka POP3 je právě otevřená v jiném programu nebo zařízení (POP3 dovoluje jen jedno připojení "
        "najednou). EasyMail to zkusí znovu při příští synchronizaci."
    ),
    "pop3.list_failed": "Server POP3 nevrátil seznam zpráv.",
    "pop3.message_too_large": "Zpráva na serveru POP3 je větší než 50 MB a nestáhne se.",
    "imap.tls_init_failed": "Šifrování se nepodařilo připravit.",
    "smtp.greeting_failed": "Odchozí server neodpověděl jako server SMTP. Zkontrolujte port.",
    "smtp.server_not_ready": "Odchozí server neodpověděl jako server SMTP. Zkontrolujte port.",
    "pop3.connect_failed": "Nelze se připojit k příchozímu serveru POP3. Zkontrolujte jeho adresu a port.",
    "pop3.connect_timeout": "Příchozí server POP3 neodpověděl včas. Zkontrolujte adresu a port.",
    "pop3.tls_handshake_failed": (
        "Zabezpečené spojení se serverem POP3 se nepodařilo navázat nebo jeho certifikát není důvěryhodný. "
        "Zkontrolujte port a typ zabezpečení."
    ),
    "pop3.stls_unsupported": "Server POP3 nepodporuje STARTTLS (STLS). Zvolte SSL/TLS (obvykle port 995).",
    "pop3.auth_rejected": "Server POP3 odmítl uživatelské jméno nebo heslo.",
    "pop3.greeting_failed": "Příchozí server neodpověděl jako server POP3. Zkontrolujte port.",
    "pop3.server_not_ready": "Příchozí server neodpověděl jako server POP3. Zkontrolujte port.",
    "pop3.uidl_unsupported": (
        "Server POP3 nepodporuje příkaz UIDL, bez kterého nelze zprávy nechávat na serveru a nestahovat je "
        "opakovaně. Použijte IMAP."
    ),
    "pop3.oauth_unsupported": "Účty Gmail a Microsoft 365 se připojují jen přes IMAP s přihlášením v prohlížeči.",
    "account.plaintext_not_confirmed": "Nešifrované připojení nebylo potvrzeno. Zvolte SSL/TLS nebo STARTTLS.",
    "account.plaintext_oauth_refused": "Účty Gmail a Microsoft 365 se nikdy nepřipojují bez šifrování.",
}


def describe_test_failure(payload: Dict[str, Any]) -> str:
    key = str(payload.get("message_key") or "")
    stage = str(payload.get("stage") or "")
    if key in TEST_FAILURE_MESSAGES:
        return TEST_FAILURE_MESSAGES[key]
    # Unknown cause: say which server and give the code, so it can be looked up.
    code = str(payload.get("code") or "")
    detail = f" (kód chyby: {key or code})" if (key or code) else ""
    if stage == "imap":
        return f"Test příchozího serveru (IMAP) selhal. Zkontrolujte nastavení.{detail}"
    if stage == "pop3":
        return f"Test příchozího serveru (POP3) selhal. Zkontrolujte nastavení.{detail}"
    if stage == "smtp":
        return f"Test odchozího serveru (SMTP) selhal. Zkontrolujte nastavení.{detail}"
    return f"Test spojení se nezdařil.{detail}"


def deterministic_account_id(email: str) -> str:
    """Compute deterministic account ID from lowercase email."""
    return f"acc:{email.strip().lower()}"


class AddAccountDialog(wx.Dialog):
    """Accessible Add/Edit Account Dialog for EasyMail."""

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
        self._has_stored_credential: bool = False
        self._provider_chosen_by_user: bool = False
        self._prefilling: bool = False
        self._test_request_id: Optional[str] = None
        self._pending_account: Optional[Dict[str, Any]] = None
        self.router: Optional[Any] = None
        #: servers ("imap", "smtp") the user confirmed to use without
        #: encryption in this dialog, or that already were (editing)
        self._plaintext_ok: set = set()
        self._security_shown: Dict[str, str] = {"imap": "ssl_tls", "smtp": "ssl_tls"}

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
            label="Zadejte svou e-mailovou adresu a vyberte poskytovatele.\n"
                  "Gmail a Microsoft 365 se přihlašují bezpečně v prohlížeči, bez hesla v EasyMail;\n"
                  "Gmail můžete připojit také heslem pro aplikace.\n"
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

        # 3. Provider / authentication method (§27.1, §27.6)
        lbl_provider = wx.StaticText(self, label="Poskytovatel a způsob přihlášení:")
        self.choice_provider = wx.Choice(self, choices=[label for _k, label in PROVIDER_CHOICES])
        self.choice_provider.SetSelection(0)
        self.choice_provider.SetName("Výběr poskytovatele a způsobu přihlášení")
        self.choice_provider.Bind(wx.EVT_CHOICE, self._on_provider_chosen)
        form_sizer.Add(lbl_provider, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.choice_provider, 1, wx.EXPAND)

        # 4. Password only where the method safely supports it (§27.1 step 4)
        pwd_label = "Heslo aplikace:" if self.account_to_edit else "Heslo aplikace (*):"
        self.lbl_pwd = wx.StaticText(self, label=pwd_label)
        self.txt_pwd = wx.TextCtrl(self, style=wx.TE_PASSWORD)
        self.txt_pwd.SetName("Heslo nebo heslo aplikace")
        self.txt_pwd.SetHelpText("Zadejte heslo k účtu nebo heslo pro poštovní aplikace ze Seznam.cz.")
        form_sizer.Add(self.lbl_pwd, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_pwd, 1, wx.EXPAND)

        main_sizer.Add(form_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)

        # Steps for a Google app password; a focusable read-only field right
        # after the password, so screen-reader users reach it with Tab.
        self.lbl_gmail_steps = wx.StaticText(self, label="Jak získat heslo pro aplikace Gmail:")
        self.txt_gmail_steps = wx.TextCtrl(
            self, value=GOOGLE_APP_PASSWORD_STEPS,
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_WORDWRAP, size=(-1, 130),
        )
        self.txt_gmail_steps.SetName("Jak získat heslo pro aplikace Gmail")
        main_sizer.Add(self.lbl_gmail_steps, 0, wx.LEFT | wx.RIGHT, 12)
        main_sizer.Add(self.txt_gmail_steps, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)

        # 5. Manual server settings (§8): host, port and TLS mode per server.
        self.box_servers = wx.StaticBoxSizer(wx.VERTICAL, self, "Ruční nastavení serverů")
        server_grid = wx.FlexGridSizer(cols=2, vgap=8, hgap=10)
        server_grid.AddGrowableCol(1, 1)
        self._server_controls = []

        def add_row(label: str, make, name: str, help_text: str):
            """Label first, then its control: screen readers (MSAA: NVDA, JAWS,
            Narrator) name a control after the text label created just before
            it, not after SetName. Creating the control first gave every field
            the label of the previous row."""
            lbl = wx.StaticText(self, label=label)
            ctrl = make()
            ctrl.SetName(name)
            ctrl.SetHelpText(help_text)
            server_grid.Add(lbl, 0, wx.ALIGN_CENTER_VERTICAL)
            server_grid.Add(ctrl, 1, wx.EXPAND)
            self._server_controls.extend([lbl, ctrl])
            return lbl, ctrl

        def choice(options):
            c = wx.Choice(self, choices=[text for _k, text in options])
            c.SetSelection(0)
            return c

        _l, self.choice_protocol = add_row(
            "Typ příchozího serveru:", lambda: choice(PROTOCOL_CHOICES), "Typ příchozího serveru",
            "IMAP zachová složky a stav zpráv na serveru. POP3 stahuje jen Doručenou poštu; zprávy "
            "zůstávají na serveru a mazání i příznaky se týkají jen kopie v EasyMail.")
        self.lbl_imap_host, self.txt_imap_host = add_row(
            "Adresa příchozího serveru (IMAP):", lambda: wx.TextCtrl(self), "Adresa příchozího serveru IMAP",
            "Například imap.vasedomena.cz nebo pop3.vasedomena.cz, bez https:// a bez portu.")
        self.lbl_imap_port, self.spin_imap_port = add_row(
            "Port příchozího serveru (IMAP):", lambda: wx.SpinCtrl(self, min=1, max=65535, initial=993),
            "Port příchozího serveru IMAP",
            "IMAP: obvykle 993 pro SSL/TLS nebo 143 pro STARTTLS. POP3: 995 pro SSL/TLS nebo 110.")
        self.lbl_imap_tls, self.choice_imap_tls = add_row(
            "Zabezpečení příchozího serveru (IMAP):", lambda: choice(SECURITY_CHOICES),
            "Zabezpečení příchozího serveru IMAP",
            "SSL/TLS nebo STARTTLS. Bez šifrování jen pro testování starého serveru v místní síti; "
            "nedoporučujeme.")
        _l, self.txt_smtp_host = add_row(
            "Adresa odchozího serveru (SMTP):", lambda: wx.TextCtrl(self), "Adresa odchozího serveru SMTP",
            "Například smtp.vasedomena.cz, bez https:// a bez portu.")
        _l, self.spin_smtp_port = add_row(
            "Port odchozího serveru (SMTP):", lambda: wx.SpinCtrl(self, min=1, max=65535, initial=465),
            "Port odchozího serveru SMTP", "Obvykle 465 pro SSL/TLS nebo 587 pro STARTTLS.")
        _l, self.choice_smtp_tls = add_row(
            "Zabezpečení odchozího serveru (SMTP):", lambda: choice(SECURITY_CHOICES),
            "Zabezpečení odchozího serveru SMTP",
            "SSL/TLS nebo STARTTLS. Bez šifrování jen pro testování starého serveru v místní síti; "
            "nedoporučujeme.")
        _l, self.txt_username = add_row(
            "Uživatelské jméno (volitelné):", lambda: wx.TextCtrl(self),
            "Uživatelské jméno pro příchozí i odchozí server",
            "Vyplňte jen tehdy, když se k serveru nepřihlašujete e-mailovou adresou. "
            "Prázdné pole znamená přihlášení e-mailovou adresou.")
        self.txt_username.SetHint("Ponechte prázdné, pokud je jménem e-mailová adresa")
        self.choice_imap_tls.Bind(wx.EVT_CHOICE, lambda _e: self._on_security_changed("imap"))
        self.choice_protocol.Bind(wx.EVT_CHOICE, lambda _e: self._on_protocol_changed())
        self.choice_smtp_tls.Bind(wx.EVT_CHOICE, lambda _e: self._on_security_changed("smtp"))

        self.lbl_servers_info = wx.StaticText(
            self,
            label="Bez vyplněného uživatelského jména se přihlašuje e-mailovou adresou. Před uložením "
                  "EasyMail otestuje přihlášení k oběma serverům; u šifrovaného spojení odešle heslo "
                  "až po ověření certifikátu serveru.",
        )
        self.lbl_servers_info.SetName("Informace k ručnímu nastavení serverů")
        self.box_servers.Add(server_grid, 0, wx.EXPAND | wx.ALL, 6)
        self.box_servers.Add(self.lbl_servers_info, 0, wx.ALL, 6)
        self._server_controls.append(self.lbl_servers_info)
        main_sizer.Add(self.box_servers, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)

        self.lbl_provider_hint = wx.StaticText(self, label="")
        self.lbl_provider_hint.SetName("Poznámka k výběru poskytovatele")
        main_sizer.Add(self.lbl_provider_hint, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)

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
        self.btn_cancel.Bind(wx.EVT_BUTTON, self._on_cancel)

        main_sizer.Add(btn_sizer, 0, wx.ALIGN_RIGHT | wx.LEFT | wx.RIGHT | wx.BOTTOM, 12)
        self.SetSizer(main_sizer)
        self._update_auth_controls()

    # ------------------------------------------------------------ provider
    def selected_provider(self) -> str:
        idx = self.choice_provider.GetSelection()
        return PROVIDER_CHOICES[idx][0] if 0 <= idx < len(PROVIDER_CHOICES) else "custom"

    def _select_provider(self, key: str) -> None:
        for idx, (k, _label) in enumerate(PROVIDER_CHOICES):
            if k == key:
                self.choice_provider.SetSelection(idx)
                break
        self._update_auth_controls()

    def _on_provider_chosen(self, _event: wx.CommandEvent) -> None:
        self._provider_chosen_by_user = True
        self.lbl_provider_hint.SetLabel("")
        self._update_auth_controls()

    def _update_auth_controls(self) -> None:
        """Hide the password for OAuth providers; never offer it as a substitute (§27.6)."""
        is_oauth = self.selected_provider() in OAUTH_PROVIDERS
        is_manual = self.selected_provider() == "custom"
        self.lbl_pwd.Show(not is_oauth)
        self.txt_pwd.Show(not is_oauth)
        is_gmail_app = self.selected_provider() == "google_app"
        self.lbl_gmail_steps.Show(is_gmail_app)
        self.txt_gmail_steps.Show(is_gmail_app)
        self.box_servers.GetStaticBox().Show(is_manual)
        for ctrl in self._server_controls:
            ctrl.Show(is_manual)
        if is_oauth:
            self.txt_pwd.Clear()
            label = "Uložit změny" if (self.account_to_edit and self._has_stored_credential) \
                else "Pokračovat k přihlášení v prohlížeči"
        else:
            label = "Uložit změny" if self.account_to_edit else "Otestovat a připojit"
        self.btn_ok.SetLabel(label)
        self.btn_ok.SetName(label)
        self.Layout()

    def _prefill_data(self, data: Dict[str, Any]) -> None:
        self.txt_name.SetValue(data.get("display_name", ""))
        email = data.get("email_address", "")
        self._prefilling = True
        self.txt_email.SetValue(email)
        self._prefilling = False

        # The stored password is never read back into the UI (§5.2). Leaving the
        # field empty keeps the credential already held in the OS credential store.
        self._has_stored_credential = self._account_has_credential(data)

        provider = str(data.get("provider") or "").lower()
        if data.get("auth_method") == "oauth2" and provider in OAUTH_PROVIDERS:
            self._select_provider(provider)
        elif provider == "google":
            self._select_provider("google_app")  # Gmail with an app password
        elif provider in PROVIDER_PRESETS:
            self._select_provider(provider)
        elif suggest_provider(email) == "seznam":
            self._select_provider("seznam")
        else:
            self._select_provider("custom")
        self._provider_chosen_by_user = True

        if self.selected_provider() == "custom":
            self._set_server_fields(data)

        if self._has_stored_credential and self.selected_provider() not in OAUTH_PROVIDERS:
            self.txt_pwd.SetHint("Ponechte prázdné pro zachování uloženého hesla")
            self.txt_pwd.SetHelpText(
                "Heslo je uloženo v úložišti přihlašovacích údajů systému. "
                "Ponechte pole prázdné, chcete-li ho zachovat, nebo zadejte nové heslo."
            )

    def _account_has_credential(self, data: Dict[str, Any]) -> bool:
        if data.get("has_credential"):
            return True
        if not self.core or not hasattr(self.core, "has_account_credential"):
            return False
        for candidate in (str(data.get("id") or ""), str(data.get("email_address") or "").strip().lower()):
            if not candidate:
                continue
            try:
                if self.core.has_account_credential(candidate):
                    return True
            except Exception:
                pass
        return False

    def _on_char_hook(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self._on_cancel(None)
        else:
            event.Skip()

    def _on_cancel(self, _event: Optional[wx.CommandEvent]) -> None:
        """Escape/Zrušit: first cancels a running connection test, then closes."""
        if self._test_request_id is not None:
            try:
                self.core.cancel(self._test_request_id)
            except Exception:
                pass
            self._finish_test()
            self.lbl_status.SetLabel("Test spojení byl zrušen. Účet nebyl uložen.")
            return
        self.EndModal(wx.ID_CANCEL)

    # ------------------------------------------------------- manual servers
    @staticmethod
    def _security_key(choice: wx.Choice) -> str:
        idx = choice.GetSelection()
        return SECURITY_CHOICES[idx][0] if 0 <= idx < len(SECURITY_CHOICES) else "ssl_tls"

    @staticmethod
    def _select_security(choice: wx.Choice, key: str) -> None:
        for idx, (k, _label) in enumerate(SECURITY_CHOICES):
            if k == key:
                choice.SetSelection(idx)
                return
        choice.SetSelection(0)

    def _on_security_changed(self, kind: str) -> None:
        """Switch the port to the new mode's default if it still had the old
        default. Choosing "Bez šifrování" asks first; "Ne" restores the
        previous mode, so the unencrypted choice is never made by accident."""
        choice = self.choice_imap_tls if kind == "imap" else self.choice_smtp_tls
        spin = self.spin_imap_port if kind == "imap" else self.spin_smtp_port
        ports = DEFAULT_PORTS[self.incoming_protocol() if kind == "imap" else "smtp"]
        key = self._security_key(choice)
        if key == "plaintext" and kind not in self._plaintext_ok:
            what = f"příchozí pošty ({self.incoming_protocol().upper()})" if kind == "imap" \
                else "odchozí pošty (SMTP)"
            if not confirm_plaintext(self, what):
                self._select_security(choice, self._security_shown[kind])
                self.lbl_status.SetLabel("Šifrování zůstává zapnuté.")
                return
            self._plaintext_ok.add(kind)
        self._security_shown[kind] = key
        if spin.GetValue() in ports.values():
            spin.SetValue(ports[key])
        self._announce_plaintext()

    def incoming_protocol(self) -> str:
        idx = self.choice_protocol.GetSelection()
        return PROTOCOL_CHOICES[idx][0] if 0 <= idx < len(PROTOCOL_CHOICES) else "imap"

    def _select_protocol(self, key: str) -> None:
        keys = [k for k, _l in PROTOCOL_CHOICES]
        self.choice_protocol.SetSelection(keys.index(key) if key in keys else 0)
        self._name_incoming_controls()

    def _name_incoming_controls(self) -> None:
        """Accessible names say which protocol the incoming server speaks."""
        proto = self.incoming_protocol().upper()
        for lbl, ctrl, what in ((self.lbl_imap_host, self.txt_imap_host, "Adresa"),
                                (self.lbl_imap_port, self.spin_imap_port, "Port"),
                                (self.lbl_imap_tls, self.choice_imap_tls, "Zabezpečení")):
            # The visible label is what the screen reader reads.
            lbl.SetLabel(f"{what} příchozího serveru ({proto}):")
            ctrl.SetName(f"{what} příchozího serveru {proto}")
        self.Layout()

    def _on_protocol_changed(self) -> None:
        """IMAP ⇄ POP3: the port follows when it still had a default."""
        old = "pop3" if self.incoming_protocol() == "imap" else "imap"
        new = self.incoming_protocol()
        key = self._security_key(self.choice_imap_tls)
        if self.spin_imap_port.GetValue() in DEFAULT_PORTS[old].values():
            self.spin_imap_port.SetValue(DEFAULT_PORTS[new][key])
        self._name_incoming_controls()
        if new == "pop3":
            self.lbl_status.SetLabel("POP3: stahuje se jen Doručená pošta a zprávy zůstávají na serveru. "
                                     "Mazání a příznaky se týkají jen kopie v EasyMail.")
        else:
            self.lbl_status.SetLabel("")
            self._announce_plaintext()

    def _announce_plaintext(self) -> None:
        plain = [n for k, n in (("imap", "příchozí"), ("smtp", "odchozí")) if self._security_shown[k] == "plaintext"]
        if plain:
            self.lbl_status.SetLabel(
                f"Upozornění: {' i '.join(plain).capitalize()} server bez šifrování. Heslo a zprávy půjdou "
                "sítí jako čitelný text; nedoporučujeme.")

    def _set_server_fields(self, data: Dict[str, Any]) -> None:
        self._select_protocol("pop3" if str(data.get("incoming_protocol") or "").lower() == "pop3" else "imap")
        self.txt_username.SetValue(str(data.get("username") or ""))
        self.txt_imap_host.SetValue(str(data.get("imap_host") or ""))
        self.txt_smtp_host.SetValue(str(data.get("smtp_host") or ""))
        try:
            self.spin_imap_port.SetValue(int(data.get("imap_port") or 993))
            self.spin_smtp_port.SetValue(int(data.get("smtp_port") or 465))
        except (TypeError, ValueError):
            pass
        imap_tls = str(data.get("imap_tls") or "")
        smtp_tls = str(data.get("smtp_tls") or "")
        self._select_security(self.choice_imap_tls,
                              imap_tls or ("starttls" if self.spin_imap_port.GetValue() in (143, 110) else "ssl_tls"))
        self._select_security(self.choice_smtp_tls,
                              smtp_tls or ("starttls" if self.spin_smtp_port.GetValue() == 587 else "ssl_tls"))
        for kind, choice in (("imap", self.choice_imap_tls), ("smtp", self.choice_smtp_tls)):
            self._security_shown[kind] = self._security_key(choice)
            if self._security_shown[kind] == "plaintext":
                self._plaintext_ok.add(kind)  # confirmed when the account was set up
        self._announce_plaintext()

    def _manual_settings(self) -> Optional[Dict[str, Any]]:
        """Validated manual server settings, or None after announcing the problem."""
        imap_host = self.txt_imap_host.GetValue().strip()
        smtp_host = self.txt_smtp_host.GetValue().strip()
        for host, ctrl, what in ((imap_host, self.txt_imap_host, "příchozího serveru IMAP"),
                                 (smtp_host, self.txt_smtp_host, "odchozího serveru SMTP")):
            if not is_valid_hostname(host):
                self.lbl_status.SetLabel(
                    f"Chyba: Zadejte platnou adresu {what}, například mail.vasedomena.cz "
                    f"(bez https:// a bez portu)."
                )
                ctrl.SetFocus()
                wx.Bell()
                return None
        username = self.txt_username.GetValue().strip()
        if len(username) > 320 or any(ord(c) < 32 for c in username):
            self.lbl_status.SetLabel("Chyba: Uživatelské jméno obsahuje nepovolené znaky nebo je příliš dlouhé.")
            self.txt_username.SetFocus()
            wx.Bell()
            return None
        settings = {
            "incoming_protocol": self.incoming_protocol(),
            "username": username,
            "imap_host": imap_host,
            "imap_port": self.spin_imap_port.GetValue(),
            "imap_tls": self._security_key(self.choice_imap_tls),
            "smtp_host": smtp_host,
            "smtp_port": self.spin_smtp_port.GetValue(),
            "smtp_tls": self._security_key(self.choice_smtp_tls),
        }
        plain = [k for k in ("imap", "smtp") if settings[f"{k}_tls"] == "plaintext"]
        if plain:
            if any(k not in self._plaintext_ok for k in plain):
                return None  # cannot happen through the controls; never unconfirmed
            # The core accepts an unencrypted server only with this confirmation.
            settings["allow_plaintext"] = True
        return settings

    # ------------------------------------------------------ connection test
    def _router(self) -> Optional[Any]:
        if self.router is None:
            from easymail.ui.oauth_dialog import find_event_router
            self.router = find_event_router(self.GetParent())
        return self.router

    def _start_connection_test(self, account: Dict[str, Any], password: str) -> None:
        if self._test_request_id is not None:
            return  # one test at a time; prevents duplicate submission (§27.1)
        router = self._router()
        if router is None:
            self.lbl_status.SetLabel("Spojení teď nelze otestovat. Účet nebyl uložen.")
            return
        params = {k: account[k] for k in ("id", "email_address", "username", "imap_host", "imap_port",
                                          "imap_tls", "smtp_host", "smtp_port", "smtp_tls")}
        if account.get("allow_plaintext"):
            params["allow_plaintext"] = True
        if account.get("incoming_protocol") == "pop3":
            params["incoming_protocol"] = "pop3"
        if password:
            params["password"] = password
        try:
            self._test_request_id = self.core.execute("account.test", json.dumps(params))
        except Exception:
            self._test_request_id = None
            self.lbl_status.SetLabel("Test spojení se nepodařilo spustit. Účet nebyl uložen.")
            return
        self._pending_account = dict(account, **({"password": password} if password else {}))
        router.add_request_listener(self._test_request_id, self.on_test_event)
        self.btn_ok.Disable()
        self.lbl_status.SetLabel(
            "Testuji přihlášení k příchozímu a odchozímu serveru… Test můžete zrušit klávesou Escape."
        )

    def _finish_test(self) -> None:
        if self._test_request_id is not None and self._router() is not None:
            self._router().remove_request_listener(self._test_request_id)
        self._test_request_id = None
        self.btn_ok.Enable()

    def on_test_event(self, event_type: str, payload: Dict[str, Any]) -> None:
        """Result of the correlated `account.test` request (GUI thread)."""
        pending = self._pending_account
        self._finish_test()
        if event_type == "account.test_ok" and pending is not None:
            self._pending_account = None
            self.account_data = pending
            save_gui_session(strip_secrets(pending))
            self.txt_pwd.Clear()
            self.lbl_status.SetLabel("Test spojení proběhl úspěšně. Účet se ukládá.")
            self.EndModal(wx.ID_OK)
            return
        if event_type == "command.cancelled":
            self.lbl_status.SetLabel("Test spojení byl zrušen. Účet nebyl uložen.")
            return
        text = describe_test_failure(payload)
        if (pending or {}).get("provider") == "google" and \
                str(payload.get("message_key") or "") in ("imap.auth_rejected", "smtp.auth_rejected"):
            text += GOOGLE_APP_PASSWORD_REJECTED
        text += " Účet nebyl uložen."
        self.lbl_status.SetLabel("Chyba: " + text)
        # A changed label is not announced by screen readers: the failure is
        # said in a dialog, then focus returns to the form.
        wx.MessageBox(text, "Test spojení se nezdařil", wx.OK | wx.ICON_ERROR, self)
        self.btn_ok.SetFocus()

    def _on_email_changed(self, _event: wx.CommandEvent) -> None:
        """Suggest a provider from well-known domains — a suggestion, not proof (§27.6)."""
        if getattr(self, "_prefilling", False) or getattr(self, "_provider_chosen_by_user", False):
            return
        suggestion = suggest_provider(self.txt_email.GetValue())
        if suggestion:
            self._select_provider(suggestion)
            self.lbl_provider_hint.SetLabel(
                "Poskytovatel byl navržen podle adresy. Pokud vaše schránka běží jinde "
                "(např. firemní doména na Microsoft 365 nebo Google Workspace), vyberte ho ručně."
            )

    # -------------------------------------------------------------- submit
    def _run_oauth(self, provider: str, email: str) -> Optional[Dict[str, Any]]:
        """Open the OAuth dialog; return the non-secret grant payload or None."""
        from easymail.ui.oauth_dialog import OAuthDialog

        account_id = self.account_to_edit.get("id") if self.account_to_edit else None
        dlg = OAuthDialog(self, core=self.core, provider=provider, email_hint=email,
                          account_id=account_id)
        try:
            ok = dlg.ShowModal() == wx.ID_OK
            return dlg.result if ok else None
        finally:
            dlg.Destroy()

    def _on_submit(self, _event: Optional[wx.CommandEvent]) -> None:
        name = self.txt_name.GetValue().strip()
        email = self.txt_email.GetValue().strip()
        provider = self.selected_provider()

        if not email or not is_valid_email(email):
            self.lbl_status.SetLabel("Chyba: Zadejte platnou e-mailovou adresu.")
            self.txt_email.SetFocus()
            wx.Bell()
            return

        new_method = "oauth2" if provider in OAUTH_PROVIDERS else "password"
        old_method = str((self.account_to_edit or {}).get("auth_method") or "")
        if old_method and old_method != new_method:
            # Switching browser sign-in <-> password would leave the other
            # credential behind in the OS store; the account is re-added instead.
            self.lbl_status.SetLabel(
                "Chyba: Způsob přihlášení u existujícího účtu nelze změnit. Odeberte účet ve Správě "
                "účtů a přidejte ho znovu s novým způsobem přihlášení."
            )
            self.choice_provider.SetFocus()
            wx.Bell()
            return

        if provider in OAUTH_PROVIDERS:
            self._submit_oauth(provider, name, email)
            return

        pwd = self.txt_pwd.GetValue()
        if provider == "google_app":
            # Google shows app passwords as four groups of four letters.
            pwd = "".join(pwd.split())
        # Editing with an empty field keeps the credential already in the OS store.
        keep_stored = not pwd and bool(self.account_to_edit) and self._has_stored_credential

        if not pwd and not keep_stored:
            self.lbl_status.SetLabel("Chyba: Zadejte heslo k účtu.")
            self.txt_pwd.SetFocus()
            wx.Bell()
            return

        if provider in PROVIDER_PRESETS:
            cfg = PROVIDER_PRESETS[provider]
        else:
            manual = self._manual_settings()
            if manual is None:
                return
            cfg = dict(manual, provider="custom", auth_method="password")

        account_id = (
            self.account_to_edit.get("id")
            if (self.account_to_edit and self.account_to_edit.get("id"))
            else deterministic_account_id(email)
        )

        self.account_data = {
            "id": account_id,
            "display_name": name if name else email,
            "email_address": email,
            "provider": cfg["provider"],
            "imap_host": cfg["imap_host"],
            "imap_port": cfg["imap_port"],
            "imap_tls": cfg["imap_tls"],
            "smtp_host": cfg["smtp_host"],
            "smtp_port": cfg["smtp_port"],
            "smtp_tls": cfg["smtp_tls"],
            "auth_method": cfg["auth_method"],
            # Optional login name (manual setup); empty = the e-mail address.
            "username": cfg.get("username", ""),
        }
        if cfg.get("allow_plaintext"):
            self.account_data["allow_plaintext"] = True
        # Preset and OAuth accounts are IMAP; manual setup may choose POP3.
        self.account_data["incoming_protocol"] = cfg.get("incoming_protocol", "imap")

        if (provider == "custom" or provider in TESTED_PRESETS) and self.core:
            # Manual setup and the newer presets are saved only after a
            # successful incoming+outgoing test (§8, §27.1).
            account = self.account_data
            self.account_data = None
            self._start_connection_test(account, pwd)
            return

        # The password is handed to the core exactly once (account.create/update),
        # which stores it in the OS credential store. It is not kept in session files.
        if pwd:
            self.account_data["password"] = pwd
        save_gui_session(strip_secrets(self.account_data))

        self.txt_pwd.Clear()
        self.EndModal(wx.ID_OK)

    def _submit_oauth(self, provider: str, name: str, email: str) -> None:
        """OAuth path: sign in via the browser; no password is ever collected."""
        editing = bool(self.account_to_edit)
        if editing and self._has_stored_credential:
            base = dict(self.account_to_edit or {})
            base.update({"display_name": name or email, "provider": provider, "auth_method": "oauth2"})
            self.account_data = strip_secrets(base)
            save_gui_session(self.account_data)
            self.EndModal(wx.ID_OK)
            return

        self.lbl_status.SetLabel("Otevírám dialog přihlášení přes prohlížeč…")
        grant = self._run_oauth(provider, email)
        if not grant:
            # Specific cause was shown in the OAuth dialog; no password fallback (§27.6).
            self.lbl_status.SetLabel("Přihlášení nebylo dokončeno. Účet nebyl přidán.")
            self.btn_ok.SetFocus()
            return

        settings = grant.get("settings") or {}
        authorized_email = grant.get("email_address") or email
        self.account_data = {
            "id": grant.get("account_id") or deterministic_account_id(authorized_email),
            "display_name": name if name else authorized_email,
            "email_address": authorized_email,
            "provider": provider,
            "auth_method": "oauth2",
            "imap_host": settings.get("imap_host", ""),
            "imap_port": settings.get("imap_port", 993),
            "imap_tls": settings.get("imap_tls", "ssl_tls"),
            "smtp_host": settings.get("smtp_host", ""),
            "smtp_port": settings.get("smtp_port", 465),
            "smtp_tls": settings.get("smtp_tls", "ssl_tls"),
        }
        save_gui_session(self.account_data)
        self.EndModal(wx.ID_OK)
