"""OAuth dialog, wizard OAuth path and event routing (§8, §27.1, §27.2, §27.6)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui.account_wizard import AddAccountDialog, suggest_provider
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.oauth_dialog import OAuthDialog


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


class Router:
    def __init__(self):
        self.listeners = {}

    def add_request_listener(self, rid, cb):
        self.listeners[rid] = cb

    def remove_request_listener(self, rid):
        self.listeners.pop(rid, None)

    def send(self, rid, event_type, payload):
        self.listeners[rid](event_type, payload)


def make_core(configured=True):
    core = MagicMock()
    core.query.return_value = json.dumps([
        {"provider": "google", "configured": configured, "permissions": "Přístup k poště přes IMAP a SMTP"},
        {"provider": "microsoft", "configured": False, "permissions": None},
    ])
    ids = iter(f"req-{i}" for i in range(1, 100))
    core.execute.side_effect = lambda *_a, **_k: next(ids)
    return core


@pytest.fixture
def frame(wx_app):
    f = wx.Frame(None)
    yield f
    f.Destroy()


def make_dialog(frame, core, router, opener=None):
    dlg = OAuthDialog(frame, core=core, provider="google", email_hint="jan@gmail.com",
                      router=router, open_browser=opener or (lambda url: True))
    dlg.ended = []
    dlg.EndModal = lambda code: dlg.ended.append(code)
    return dlg


def test_suggest_provider_is_only_a_hint_for_known_domains():
    assert suggest_provider("a@gmail.com") == "google"
    assert suggest_provider("a@outlook.com") == "microsoft"
    assert suggest_provider("a@seznam.cz") == "seznam"
    assert suggest_provider("a@firma.cz") is None


def test_not_configured_build_offers_no_sign_in_and_no_password(frame):
    dlg = make_dialog(frame, make_core(configured=False), Router())
    try:
        assert dlg.state == "not_configured"
        assert not dlg.btn_open.IsEnabled()
        assert "Heslo nelze použít" in dlg.lbl_status.GetLabel()
    finally:
        dlg.Destroy()


def test_dialog_shows_account_provider_and_permissions(frame):
    dlg = make_dialog(frame, make_core(), Router())
    try:
        assert "jan@gmail.com" in dlg.lbl_account.GetLabel()
        assert "Google" in dlg.lbl_provider.GetLabel()
        assert "IMAP" in dlg.txt_permissions.GetValue()
        assert dlg.btn_open.GetLabel() == "Otevřít prohlížeč a přihlásit se"
        assert dlg.lbl_status.GetName() == "Stav přihlášení"
    finally:
        dlg.Destroy()


def test_successful_sign_in_flow(frame):
    core, router, opened = make_core(), Router(), []
    dlg = make_dialog(frame, core, router, opener=lambda url: opened.append(url) or True)
    try:
        dlg._on_open(None)
        cmd, params = core.execute.call_args.args
        assert cmd == "oauth.start"
        assert json.loads(params) == {"provider": "google", "email_hint": "jan@gmail.com"}
        assert dlg.state == "opening_browser" and not dlg.btn_open.IsEnabled()

        # Retry while running must not start a concurrent attempt.
        dlg._on_open(None)
        assert core.execute.call_count == 1

        router.send("req-1", "oauth.browser_ready",
                    {"authorization_url": "https://accounts.google.com/o/oauth2/v2/auth?x=1",
                     "timeout_seconds": 300})
        assert opened == ["https://accounts.google.com/o/oauth2/v2/auth?x=1"]
        assert dlg.state == "waiting_for_browser"
        assert "5 min" in dlg.lbl_status.GetLabel()

        router.send("req-1", "oauth.token_stored",
                    {"state": "token_stored", "account_id": "acc:jan@gmail.com",
                     "email_address": "jan@gmail.com", "settings": {"imap_host": "imap.gmail.com"}})
        assert dlg.ended == [wx.ID_OK]
        assert dlg.result["account_id"] == "acc:jan@gmail.com"
        assert "req-1" not in router.listeners
    finally:
        dlg.Destroy()


@pytest.mark.parametrize("state,needle", [
    ("admin_required", "správce"),
    ("timed_out", "Časový limit"),
    ("denied", "Přístup nebyl udělen"),
    ("interaction_required", "vícefaktorové"),
    ("invalid_callback", "neplatnou odpověď"),
    ("token_storage_error", "úložiště"),
])
def test_failures_are_explained_and_retry_is_offered(frame, state, needle):
    core, router = make_core(), Router()
    dlg = make_dialog(frame, core, router)
    try:
        dlg._on_open(None)
        router.send("req-1", "oauth.failed", {"state": state})
        assert needle in dlg.lbl_status.GetLabel()
        assert dlg.btn_open.IsEnabled() and dlg.btn_open.GetLabel() == "Zkusit znovu"
        assert "heslo" not in dlg.lbl_status.GetLabel().lower() or state == "admin_required"
        assert dlg.ended == []
        dlg._on_open(None)
        assert core.execute.call_count == 2, "retry starts exactly one new attempt"
    finally:
        dlg.Destroy()


def test_cancel_closes_only_after_correlated_completion(frame):
    core, router = make_core(), Router()
    dlg = make_dialog(frame, core, router)
    try:
        dlg._on_open(None)
        dlg._on_cancel(None)
        core.cancel.assert_called_once_with("req-1")
        assert dlg.ended == [], "must wait for the correlated request"
        assert dlg.state == "cancelling"
        router.send("req-1", "oauth.failed", {"state": "cancelled"})
        assert dlg.ended == [wx.ID_CANCEL]
    finally:
        dlg.Destroy()


def test_identity_mismatch_requires_explicit_choice(frame):
    core, router = make_core(), Router()
    dlg = make_dialog(frame, core, router)
    try:
        dlg._on_open(None)
        router.send("req-1", "oauth.identity_mismatch",
                    {"authorization_id": "req-1", "expected_email": "jan@gmail.com",
                     "authorized_email": "jiny@gmail.com"})
        text = dlg.lbl_status.GetLabel()
        assert "jan@gmail.com" in text and "jiny@gmail.com" in text
        assert dlg.btn_accept_identity.IsShown() and dlg.btn_reject_identity.IsShown()
        assert not dlg.btn_open.IsEnabled()

        dlg._confirm_identity(True)
        cmd, params = core.execute.call_args.args
        assert cmd == "oauth.confirm_identity"
        assert json.loads(params) == {"authorization_id": "req-1", "accept": True}
        router.send("req-2", "oauth.token_stored", {"account_id": "acc:jiny@gmail.com",
                                                     "email_address": "jiny@gmail.com"})
        assert dlg.ended == [wx.ID_OK]
        assert dlg.result["email_address"] == "jiny@gmail.com"
    finally:
        dlg.Destroy()


def test_browser_open_failure_shows_copyable_url(frame):
    core, router = make_core(), Router()
    dlg = make_dialog(frame, core, router, opener=lambda url: False)
    try:
        dlg._on_open(None)
        router.send("req-1", "oauth.browser_ready", {"authorization_url": "https://x/auth"})
        assert dlg.txt_url.IsShown() and dlg.txt_url.GetValue() == "https://x/auth"
        assert "nepodařilo otevřít" in dlg.lbl_status.GetLabel()
    finally:
        dlg.Destroy()


def _wizard(frame, core=None, edit=None):
    dlg = AddAccountDialog(frame, core=core or make_core(), account_to_edit=edit)
    dlg.ended = []
    dlg.EndModal = lambda code: dlg.ended.append(code)
    return dlg


def test_wizard_oauth_provider_hides_password_and_uses_authorized_identity(frame):
    dlg = _wizard(frame)
    try:
        dlg.txt_email.SetValue("jan@gmail.com")
        assert dlg.selected_provider() == "google", "suggested from the domain"
        assert not dlg.txt_pwd.IsShown()
        dlg._run_oauth = lambda provider, email: {
            "account_id": "acc:jan.novak@gmail.com", "email_address": "jan.novak@gmail.com",
            "settings": {"imap_host": "imap.gmail.com", "imap_port": 993,
                         "smtp_host": "smtp.gmail.com", "smtp_port": 465},
        }
        dlg._on_submit(None)
        assert dlg.ended == [wx.ID_OK]
        data = dlg.account_data
        assert data["auth_method"] == "oauth2"
        assert data["email_address"] == "jan.novak@gmail.com"
        assert data["id"] == "acc:jan.novak@gmail.com"
        assert data["imap_host"] == "imap.gmail.com"
        assert "password" not in data
    finally:
        dlg.Destroy()


def test_wizard_oauth_failure_never_falls_back_to_password(frame):
    dlg = _wizard(frame)
    try:
        dlg.txt_email.SetValue("eva@firma.cz")
        dlg._select_provider("microsoft")  # Microsoft 365 chosen manually
        dlg._on_provider_chosen(None)
        dlg._run_oauth = lambda provider, email: None
        dlg._on_submit(None)
        assert dlg.ended == []
        assert dlg.account_data is None
        assert not dlg.txt_pwd.IsShown()
        assert "nebylo dokončeno" in dlg.lbl_status.GetLabel()
    finally:
        dlg.Destroy()


def test_wizard_custom_domain_is_not_auto_assigned_to_oauth(frame):
    dlg = _wizard(frame)
    try:
        dlg.txt_email.SetValue("eva@firma.cz")
        assert dlg.selected_provider() == "seznam", "unknown domain keeps the default; no OAuth guess"
    finally:
        dlg.Destroy()


def test_main_window_routes_events_by_request_id(wx_app):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    win = EasyMailMainWindow(core=core)
    try:
        got = []
        win.add_request_listener("r-1", lambda t, p: got.append((t, p)))
        win.handle_backend_event(SimpleNamespace(event_type="oauth.browser_ready", request_id="r-1",
                                                 payload=json.dumps({"state": "waiting_for_browser"})))
        assert got == [("oauth.browser_ready", {"state": "waiting_for_browser"})]
        win.remove_request_listener("r-1")
        win.handle_backend_event(SimpleNamespace(event_type="oauth.failed", request_id="r-1",
                                                 payload="{}"))
        assert len(got) == 1
    finally:
        win.Destroy()


# --- Google registration not yet verified by Google (testing mode, ≤ 100 users) ---

def make_unverified_core(status="testing"):
    core = make_core()
    core.query.return_value = json.dumps([
        {"provider": "google", "configured": True, "permissions": "Přístup k poště",
         "publishing_status": status},
        {"provider": "microsoft", "configured": False, "permissions": None},
    ])
    return core


def make_unverified_dialog(frame, core, router, answers):
    asked = []

    def confirm(_parent, message, _title):
        asked.append(message)
        return answers.pop(0)

    dlg = OAuthDialog(frame, core=core, provider="google", email_hint="jan@gmail.com",
                      router=router, open_browser=lambda url: True, confirm=confirm)
    dlg.ended = []
    dlg.EndModal = lambda code: dlg.ended.append(code)
    return dlg, asked


@pytest.mark.parametrize("status,needle", [
    ("testing", "mezi testery"),
    ("unverified", "nejvýše 100 účtů"),
])
def test_unverified_google_app_notice_is_shown(frame, status, needle):
    dlg, _ = make_unverified_dialog(frame, make_unverified_core(status), Router(), [])
    try:
        notice = dlg.txt_notice.GetValue()
        assert "Google aplikaci EasyMail zatím neověřil" in notice
        assert needle in notice
        assert "Zaškrtněte přístup ke Gmailu" in notice
        assert dlg.txt_notice.GetName().startswith("Upozornění před přihlášením")
        assert ("7 dnech" in notice) == (status == "testing")
    finally:
        dlg.Destroy()


def test_verified_google_app_and_old_core_show_no_notice(frame):
    for core in (make_unverified_core("verified"), make_core()):
        dlg, asked = make_unverified_dialog(frame, core, Router(), [])
        try:
            assert dlg.txt_notice is None
            dlg._on_open(None)
            assert asked == [] and core.execute.call_count == 1
        finally:
            dlg.Destroy()


def test_declining_unverified_question_does_not_start_sign_in(frame):
    core, router = make_unverified_core(), Router()
    dlg, asked = make_unverified_dialog(frame, core, router, [False, True])
    try:
        dlg._on_open(None)
        assert len(asked) == 1 and "Chcete pokračovat" in asked[0]
        assert core.execute.call_count == 0 and dlg.state == "ready"

        dlg._on_open(None)
        assert core.execute.call_count == 1 and dlg.state == "opening_browser"

        # A retry in the same dialog does not ask again.
        router.send("req-1", "oauth.failed", {"state": "denied"})
        dlg._on_open(None)
        assert len(asked) == 2 and core.execute.call_count == 2
    finally:
        dlg.Destroy()


def test_missing_gmail_permission_is_explained_and_retryable(frame):
    core, router = make_unverified_core(), Router()
    dlg, _ = make_unverified_dialog(frame, core, router, [True])
    try:
        dlg._on_open(None)
        router.send("req-1", "oauth.failed", {"state": "scope_not_granted"})
        label = dlg.lbl_status.GetLabel()
        assert "nepovolili jste přístup ke Gmailu" in label and "Účet nebyl přidán" in label
        assert dlg.btn_open.GetLabel() == "Zkusit znovu" and dlg.btn_open.IsEnabled()
        assert dlg.ended == []
    finally:
        dlg.Destroy()


def test_timeout_with_unverified_app_names_access_blocked(frame):
    core, router = make_unverified_core(), Router()
    dlg, _ = make_unverified_dialog(frame, core, router, [True])
    try:
        dlg._on_open(None)
        router.send("req-1", "oauth.failed", {"state": "timed_out"})
        assert "Časový limit" in dlg.lbl_status.GetLabel()
        assert "Přístup zablokován" in dlg.lbl_status.GetLabel()
    finally:
        dlg.Destroy()
