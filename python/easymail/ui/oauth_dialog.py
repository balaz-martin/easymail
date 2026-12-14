"""OAuth sign-in dialog per specification sections 8, 27.2 and 27.6.

Shows the account, provider and requested permissions and an
"Otevřít prohlížeč a přihlásit se" button. Sign-in happens in the system
browser; the Rust core listens for the loopback callback, exchanges the code
and stores the tokens in the OS credential store. Python never sees a token.

States (each announced through the status text, §11.3, §27.6):
opening browser, waiting for completion, cancelled, timed out, denied,
administrator required, consent/MFA required, invalid callback, different
address authorized, token stored, token storage error, not configured.

While EasyMail's Google registration is not verified by Google (testing mode,
at most 100 test users), the dialog shows what Google's "unverified app" and
consent screens ask for and asks once before opening the browser; a grant
without the Gmail permission ends in ``scope_not_granted`` (ADR 0003).

Rules:
* Only one attempt at a time; "Zkusit znovu" is disabled while one runs.
* Cancel asks the core to cancel and the dialog closes only after the
  correlated request has completed.
* An OAuth failure never offers a password as a fallback.
"""

import json
import webbrowser
from typing import Any, Callable, Dict, Optional

import wx

PROVIDER_NAMES = {
    "google": "Google (Gmail, Google Workspace)",
    "microsoft": "Microsoft (Outlook.com, Microsoft 365)",
}

#: Czech, screen-reader friendly texts for every state (§27.2, §27.6).
STATE_MESSAGES = {
    "ready": "Připraveno. Stiskněte tlačítko Otevřít prohlížeč a přihlásit se.",
    "opening_browser": "Otevírám prohlížeč s přihlašovací stránkou poskytovatele…",
    "waiting_for_browser": (
        "Čekám na dokončení přihlášení v prohlížeči. Po přihlášení se vraťte do EasyMail. "
        "Přihlášení můžete kdykoli zrušit."
    ),
    "cancelling": "Ruším přihlášení…",
    "cancelled": "Přihlášení bylo zrušeno.",
    "timed_out": "Časový limit pro přihlášení vypršel. Můžete to zkusit znovu.",
    "denied": "Přístup nebyl udělen. Přihlášení jste zrušili nebo ho poskytovatel odmítl.",
    "admin_required": (
        "Přístup aplikace EasyMail musí schválit správce vaší organizace. "
        "Obraťte se na správce IT; nejde o chybné heslo."
    ),
    "consent_required": "Je potřeba udělit souhlas s požadovanými oprávněními. Zkuste přihlášení znovu.",
    "interaction_required": (
        "Vaše organizace vyžaduje další ověření, například vícefaktorové ověření nebo "
        "podmíněný přístup. Dokončete ho v prohlížeči a zkuste to znovu."
    ),
    "invalid_callback": "Prohlížeč vrátil neplatnou odpověď. Zkuste přihlášení znovu.",
    "configuration_error": (
        "Registrace aplikace EasyMail u poskytovatele byla odmítnuta. "
        "Kontaktujte prosím vydavatele EasyMail."
    ),
    "token_exchange_failed": "Přihlášení se nepodařilo dokončit u poskytovatele. Zkuste to znovu.",
    "invalid_identity": "Totožnost přihlášeného účtu se nepodařilo ověřit. Zkuste to znovu.",
    "reauth_required": "Platnost přihlášení skončila nebo byl souhlas odvolán. Přihlaste se znovu.",
    "network_error": (
        "Nelze se spojit se serverem poskytovatele. Zkontrolujte připojení k internetu a zkuste to znovu."
    ),
    "token_storage_error": (
        "Přihlášení proběhlo, ale tokeny se nepodařilo uložit do úložiště přihlašovacích údajů "
        "systému. Účet nebyl přidán."
    ),
    "not_configured": (
        "Toto sestavení EasyMail nemá registraci aplikace u tohoto poskytovatele, "
        "proto přihlášení není k dispozici. Heslo nelze použít jako náhradu."
    ),
    "already_in_progress": "Jiné přihlášení již probíhá. Dokončete ho nebo ho zrušte.",
    "identity_mismatch": "",
    "identity_rejected": "Přihlášená adresa nebyla použita. Můžete se přihlásit jiným účtem.",
    "wrong_account": "Přihlásili jste se jiným účtem, než který obnovujete. Přihlaste se správným účtem.",
    "token_stored": "Přihlášení bylo úspěšné a tokeny jsou bezpečně uložené.",
    "scope_not_granted": (
        "Přihlášení proběhlo, ale nepovolili jste přístup ke Gmailu, proto EasyMail nemůže "
        "číst ani odesílat poštu. Účet nebyl přidán. Zkuste to znovu a na stránce Googlu "
        "s oprávněními zaškrtněte přístup ke Gmailu."
    ),
}

#: States after which "Zkusit znovu" makes sense.
RETRYABLE_STATES = {
    "cancelled", "timed_out", "denied", "consent_required", "interaction_required",
    "invalid_callback", "token_exchange_failed", "invalid_identity", "reauth_required",
    "network_error", "token_storage_error", "identity_rejected", "admin_required",
    "wrong_account", "scope_not_granted",
}

#: Publishing states of EasyMail's Google registration that make Google show
#: its "unverified app" screen (ADR 0003, "Google verification").
UNVERIFIED_STATES = ("testing", "unverified")

_GOOGLE_STEPS = (
    "V prohlížeči uvidíte:\n"
    "1. Stránku „Google tuto aplikaci neověřil“. Zvolte Pokračovat; pokud tam tlačítko "
    "není, zvolte Rozšířená nastavení a potom Přejít na EasyMail.\n"
    "2. Stránku s oprávněními. Zaškrtněte přístup ke Gmailu (čtení, psaní, odesílání "
    "a mazání e-mailů) a zvolte Pokračovat. Bez toho EasyMail poštu číst ani odesílat nemůže.\n\n"
)

#: Notice shown in the dialog before Google sign-in, per publishing state.
UNVERIFIED_NOTICES = {
    "testing": (
        "Google aplikaci EasyMail zatím neověřil. EasyMail je u Googlu v testovacím režimu: "
        "přihlásit se mohou jen adresy, které vydavatel EasyMail zařadil mezi testery "
        "(nejvýše 100 účtů).\n\n"
        + _GOOGLE_STEPS
        + "Pokud Google napíše „Přístup zablokován“ nebo „Chyba 403: access_denied“, vaše adresa "
        "mezi testery není. Vraťte se do EasyMail, přihlášení zrušte a požádejte vydavatele "
        "EasyMail o přidání adresy. Jak ho kontaktovat, najdete v nápovědě v části Účty.\n\n"
        "V testovacím režimu Google ukončí platnost přihlášení po 7 dnech. EasyMail pak oznámí, "
        "že je potřeba se přihlásit znovu (Správa účtů, Přihlásit znovu)."
    ),
    "unverified": (
        "Google aplikaci EasyMail zatím neověřil, a proto ji může používat nejvýše 100 účtů Google.\n\n"
        + _GOOGLE_STEPS
        + "Pokud Google napíše „Přístup zablokován“, limit uživatelů je vyčerpaný. Vraťte se "
        "do EasyMail, přihlášení zrušte a obraťte se na vydavatele EasyMail."
    ),
}

CONFIRM_UNVERIFIED = (
    "Google aplikaci EasyMail zatím neověřil a v prohlížeči vás na to upozorní stránkou "
    "„Google tuto aplikaci neověřil“. Je to očekávané. Co v prohlížeči zvolit, najdete "
    "v poli Upozornění před přihlášením v okně přihlášení.\n\n"
    "Chcete pokračovat a povolit EasyMail přístup k vaší poště Gmail?"
)

TIMEOUT_HINT_UNVERIFIED = (
    " Pokud Google zobrazil „Přístup zablokován“, vaše adresa nemůže EasyMail zatím používat; "
    "obraťte se na vydavatele EasyMail."
)


def ask_yes_no(parent: wx.Window, message: str, title: str) -> bool:
    """Modal Yes/No question read by screen readers as a standard message box."""
    dlg = wx.MessageDialog(parent, message, title, style=wx.YES_NO | wx.YES_DEFAULT | wx.ICON_WARNING)
    dlg.SetYesNoLabels("&Ano, pokračovat", "&Ne")
    try:
        return dlg.ShowModal() == wx.ID_YES
    finally:
        dlg.Destroy()


def find_event_router(window: Optional[wx.Window]) -> Optional[Any]:
    """Return the nearest ancestor that routes backend events by request id."""
    while window is not None:
        if hasattr(window, "add_request_listener") and hasattr(window, "remove_request_listener"):
            return window
        window = window.GetParent()
    return None


class OAuthDialog(wx.Dialog):
    """Modal OAuth sign-in dialog. On success ``self.result`` holds the
    non-secret ``oauth.token_stored`` payload (account id, address, settings)."""

    def __init__(
        self,
        parent: wx.Window,
        core: Any,
        provider: str,
        email_hint: str = "",
        account_id: Optional[str] = None,
        router: Optional[Any] = None,
        open_browser: Callable[[str], bool] = webbrowser.open,
        confirm: Optional[Callable[[wx.Window, str, str], bool]] = None,
    ):
        title = "Přihlášení k účtu"
        super().__init__(parent, title=title, size=(600, 600),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName("Dialog přihlášení k účtu přes prohlížeč")
        self.core = core
        self.provider = provider
        self.email_hint = email_hint.strip()
        self.account_id = account_id
        self.router = router if router is not None else find_event_router(parent)
        self._open_browser = open_browser
        self._confirm = confirm or ask_yes_no
        # The unverified-app question is asked once per dialog, not on every retry.
        self._unverified_confirmed = False
        self.result: Optional[Dict[str, Any]] = None
        self.state = "ready"
        self._request_id: Optional[str] = None
        self._confirm_request_id: Optional[str] = None
        self._authorization_id: Optional[str] = None
        self._close_after_completion = False

        self._init_ui()
        self.Bind(wx.EVT_CHAR_HOOK, self._on_char_hook)
        self.Bind(wx.EVT_CLOSE, self._on_close)
        self._apply_state("ready" if self._is_configured() else "not_configured")
        self.CentreOnParent()

    # ------------------------------------------------------------------ UI
    def _init_ui(self) -> None:
        sizer = wx.BoxSizer(wx.VERTICAL)

        provider_name = PROVIDER_NAMES.get(self.provider, self.provider)
        account_text = self.email_hint or "(adresu vyberete při přihlášení)"
        self.lbl_account = wx.StaticText(self, label=f"Účet: {account_text}")
        self.lbl_account.SetName(f"Účet: {account_text}")
        self.lbl_provider = wx.StaticText(self, label=f"Poskytovatel: {provider_name}")
        self.lbl_provider.SetName(f"Poskytovatel: {provider_name}")
        sizer.Add(self.lbl_account, 0, wx.ALL, 8)
        sizer.Add(self.lbl_provider, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)

        lbl_perm = wx.StaticText(self, label="Požadovaná oprávnění:")
        self.txt_permissions = wx.TextCtrl(
            self, value=self._permissions_text(),
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_WORDWRAP, size=(-1, 90),
        )
        self.txt_permissions.SetName("Požadovaná oprávnění")
        sizer.Add(lbl_perm, 0, wx.LEFT | wx.RIGHT, 8)
        sizer.Add(self.txt_permissions, 0, wx.EXPAND | wx.ALL, 8)

        # Before the browser opens, explain Google's "unverified app" screen
        # and what to choose there; readable at any time during sign-in.
        self.txt_notice: Optional[wx.TextCtrl] = None
        notice = self.unverified_notice()
        if notice:
            lbl_notice = wx.StaticText(self, label="Upozornění před přihlášením:")
            self.txt_notice = wx.TextCtrl(
                self, value=notice,
                style=wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_WORDWRAP, size=(-1, 150),
            )
            self.txt_notice.SetName("Upozornění před přihlášením: Google aplikaci EasyMail zatím neověřil")
            sizer.Add(lbl_notice, 0, wx.LEFT | wx.RIGHT, 8)
            sizer.Add(self.txt_notice, 0, wx.EXPAND | wx.ALL, 8)

        self.lbl_status = wx.StaticText(self, label="")
        self.lbl_status.SetName("Stav přihlášení")
        sizer.Add(self.lbl_status, 1, wx.EXPAND | wx.ALL, 8)

        # Shown only when the browser could not be opened automatically.
        self.txt_url = wx.TextCtrl(self, style=wx.TE_READONLY)
        self.txt_url.SetName("Adresa přihlašovací stránky ke zkopírování do prohlížeče")
        self.txt_url.Hide()
        sizer.Add(self.txt_url, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 8)

        btns = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_open = wx.Button(self, label="Otevřít prohlížeč a přihlásit se")
        self.btn_open.SetName("Otevřít prohlížeč a přihlásit se")
        self.btn_open.Bind(wx.EVT_BUTTON, self._on_open)
        self.btn_accept_identity = wx.Button(self, label="Použít přihlášenou adresu")
        self.btn_accept_identity.SetName("Použít přihlášenou adresu")
        self.btn_accept_identity.Bind(wx.EVT_BUTTON, lambda _e: self._confirm_identity(True))
        self.btn_reject_identity = wx.Button(self, label="Zpět")
        self.btn_reject_identity.SetName("Zpět, nepoužívat přihlášenou adresu")
        self.btn_reject_identity.Bind(wx.EVT_BUTTON, lambda _e: self._confirm_identity(False))
        self.btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit přihlášení")
        self.btn_cancel.Bind(wx.EVT_BUTTON, self._on_cancel)
        for b in (self.btn_open, self.btn_accept_identity, self.btn_reject_identity, self.btn_cancel):
            btns.Add(b, 0, wx.RIGHT, 6)
        self.btn_accept_identity.Hide()
        self.btn_reject_identity.Hide()
        sizer.Add(btns, 0, wx.ALIGN_RIGHT | wx.ALL, 8)
        self.SetSizer(sizer)

    def _providers(self) -> list:
        if not self.core:
            return []
        try:
            raw = self.core.query("oauth.providers", None)
            data = json.loads(raw) if isinstance(raw, str) else raw
            return data if isinstance(data, list) else []
        except Exception:
            return []

    def _provider_info(self) -> Dict[str, Any]:
        for p in self._providers():
            if isinstance(p, dict) and p.get("provider") == self.provider:
                return p
        return {}

    def _is_configured(self) -> bool:
        return bool(self._provider_info().get("configured"))

    def _permissions_text(self) -> str:
        return self._provider_info().get("permissions") or "Oprávnění nejsou k dispozici."

    def publishing_status(self) -> str:
        """Publishing state of the provider registration ("verified" if unknown)."""
        return str(self._provider_info().get("publishing_status") or "verified")

    def unverified_notice(self) -> str:
        """Notice about Google's unverified-app screen, or "" when not applicable."""
        if self.provider != "google" or not self._is_configured():
            return ""
        return UNVERIFIED_NOTICES.get(self.publishing_status(), "")

    # --------------------------------------------------------------- states
    def _apply_state(self, state: str, text: Optional[str] = None) -> None:
        self.state = state
        message = text if text is not None else STATE_MESSAGES.get(state, state)
        self.lbl_status.SetLabel(message)
        self.lbl_status.Wrap(max(self.GetClientSize().width - 24, 200))

        busy = state in ("opening_browser", "waiting_for_browser", "cancelling", "confirming")
        mismatch = state == "identity_mismatch"
        can_start = not busy and not mismatch and state not in ("not_configured", "token_stored")
        self.btn_open.Enable(can_start)
        self.btn_open.SetLabel(
            "Zkusit znovu" if state in RETRYABLE_STATES else "Otevřít prohlížeč a přihlásit se"
        )
        self.btn_open.SetName(self.btn_open.GetLabel())
        self.btn_accept_identity.Show(mismatch)
        self.btn_reject_identity.Show(mismatch)
        self.btn_cancel.Enable(state != "cancelling")
        self.Layout()
        if mismatch:
            self.btn_reject_identity.SetFocus()
        elif can_start:
            self.btn_open.SetFocus()

    # -------------------------------------------------------------- actions
    def _register(self, request_id: str) -> None:
        if self.router is not None:
            self.router.add_request_listener(request_id, self.on_backend_event)

    def _unregister(self, request_id: Optional[str]) -> None:
        if request_id and self.router is not None:
            self.router.remove_request_listener(request_id)

    def _on_open(self, _event: Optional[wx.CommandEvent]) -> None:
        if self._request_id is not None or not self.core:
            return  # never start concurrent attempts (§27.6)
        if self.unverified_notice() and not self._unverified_confirmed:
            if not self._confirm(self, CONFIRM_UNVERIFIED, "Aplikace neověřená Googlem"):
                self.btn_open.SetFocus()
                return
            self._unverified_confirmed = True
        params = {"provider": self.provider}
        if self.email_hint:
            params["email_hint"] = self.email_hint
        if self.account_id:
            params["account_id"] = self.account_id
        self.txt_url.Hide()
        self._apply_state("opening_browser")
        try:
            self._request_id = self.core.execute("oauth.start", json.dumps(params))
        except Exception:
            self._request_id = None
            self._apply_state("network_error")
            return
        self._register(self._request_id)

    def _on_cancel(self, _event: Optional[wx.CommandEvent]) -> None:
        if self._request_id is not None:
            # Close only after the correlated request has completed (§27.2).
            self._close_after_completion = True
            self._apply_state("cancelling")
            try:
                self.core.cancel(self._request_id)
            except Exception:
                self._finish_request()
                self.EndModal(wx.ID_CANCEL)
            return
        if self.state == "identity_mismatch":
            self._confirm_identity(False, close=True)
            return
        self.EndModal(wx.ID_CANCEL)

    def _on_char_hook(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self._on_cancel(None)
        else:
            event.Skip()

    def _on_close(self, event: wx.CloseEvent) -> None:
        if self._request_id is not None and event.CanVeto():
            event.Veto()
            self._on_cancel(None)
            return
        event.Skip()

    def _confirm_identity(self, accept: bool, close: bool = False) -> None:
        if not self._authorization_id or not self.core:
            return
        self._close_after_completion = close
        self._apply_state("confirming", "Zpracovávám volbu…")
        payload = {"authorization_id": self._authorization_id, "accept": accept}
        try:
            self._confirm_request_id = self.core.execute("oauth.confirm_identity", json.dumps(payload))
        except Exception:
            self._confirm_request_id = None
            self._apply_state("token_storage_error")
            return
        self._register(self._confirm_request_id)

    def _finish_request(self) -> None:
        self._unregister(self._request_id)
        self._unregister(self._confirm_request_id)
        self._request_id = None
        self._confirm_request_id = None

    # --------------------------------------------------------------- events
    def on_backend_event(self, event_type: str, payload: Dict[str, Any]) -> None:
        """Handle an event correlated to this dialog's request (GUI thread)."""
        state = str(payload.get("state") or "")

        if event_type == "oauth.browser_ready":
            url = str(payload.get("authorization_url") or "")
            opened = False
            try:
                opened = bool(url) and bool(self._open_browser(url))
            except Exception:
                opened = False
            if not opened and url:
                self.txt_url.SetValue(url)
                self.txt_url.Show()
            minutes = max(int(payload.get("timeout_seconds") or 300) // 60, 1)
            text = STATE_MESSAGES["waiting_for_browser"] + f" Časový limit: {minutes} min."
            if not opened:
                text = ("Prohlížeč se nepodařilo otevřít automaticky. Zkopírujte adresu z pole níže "
                        "do prohlížeče. ") + text
            self._apply_state("waiting_for_browser", text)
            return

        if event_type == "oauth.identity_mismatch":
            self._finish_request()
            self._authorization_id = str(payload.get("authorization_id") or "")
            expected = payload.get("expected_email", "")
            authorized = payload.get("authorized_email", "")
            self._apply_state(
                "identity_mismatch",
                f"Přihlásili jste se jinou adresou, než jakou jste zadali.\n"
                f"Zadaná adresa: {expected}\nPřihlášená adresa: {authorized}\n"
                f"Chcete přidat účet s přihlášenou adresou?",
            )
            return

        if event_type == "oauth.token_stored":
            self._finish_request()
            self.result = {k: v for k, v in payload.items() if k != "state"}
            self._apply_state("token_stored")
            self.EndModal(wx.ID_OK)
            return

        if event_type in ("oauth.failed", "oauth.discarded", "command.cancelled"):
            self._finish_request()
            if event_type == "command.cancelled":
                state = "cancelled"
            if self._close_after_completion:
                self._close_after_completion = False
                self.EndModal(wx.ID_CANCEL)
                return
            if state == "wrong_account":
                self._apply_state(
                    state,
                    f"Přihlásili jste se jiným účtem, než který obnovujete.\n"
                    f"Obnovovaný účet: {payload.get('expected_email', '')}\n"
                    f"Přihlášený účet: {payload.get('authorized_email', '')}\n"
                    f"Stávající přihlášení zůstalo beze změny. Zkuste to znovu se správným účtem.",
                )
                return
            if state == "timed_out" and self.unverified_notice():
                # Google's "access blocked" page never redirects back, so the
                # attempt only ends by timeout; name the likely cause.
                self._apply_state(state, STATE_MESSAGES[state] + TIMEOUT_HINT_UNVERIFIED)
                return
            self._apply_state(state if state in STATE_MESSAGES else "token_exchange_failed")
