"""Re-authentication of OAuth accounts from the account manager (§27.5, §27.6)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui.account_manager_dialog import AccountManagerDialog
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.oauth_dialog import OAuthDialog

ACCOUNTS = [
    {"id": "acc:jan@seznam.cz", "display_name": "Jan", "email_address": "jan@seznam.cz",
     "provider": "seznam", "auth_method": "password", "status": "active", "has_credential": True},
    {"id": "acc:eva@firma.cz", "display_name": "Eva", "email_address": "eva@firma.cz",
     "provider": "microsoft", "auth_method": "oauth2", "status": "active", "has_credential": True},
]


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


class Parent(wx.Frame):
    def __init__(self):
        super().__init__(None)
        self.accounts_needing_reauth = {"acc:eva@firma.cz"}

    def refresh_accounts_and_state(self):
        pass


@pytest.fixture
def manager(wx_app):
    parent = Parent()
    core = MagicMock()
    del core.list_accounts  # use the generic query path like the real facade
    core.query.return_value = json.dumps(ACCOUNTS)
    dlg = AccountManagerDialog(parent, core=core)
    yield dlg, core, parent
    dlg.Destroy()
    parent.Destroy()
    wx.SafeYield()


def _select(dlg, idx):
    dlg.list_accounts.Select(idx)
    dlg._update_action_state()


def test_reauth_button_is_accessible_and_only_for_oauth_accounts(manager):
    dlg, _core, _parent = manager
    assert dlg.btn_reauth.GetName() == "Přihlásit se znovu k vybranému účtu přes prohlížeč"
    _select(dlg, 0)
    assert not dlg.btn_reauth.IsEnabled(), "password account: no browser sign-in"
    _select(dlg, 1)
    assert dlg.btn_reauth.IsEnabled()


def test_status_column_shows_reauth_needed_in_czech(manager):
    dlg, _core, _parent = manager
    assert dlg.list_accounts.GetItemText(0, 3) == "Aktivní"
    assert dlg.list_accounts.GetItemText(1, 3) == "Vyžaduje nové přihlášení"
    assert dlg.list_accounts.GetItemText(1, 2) == "Outlook.com / Microsoft 365"


def test_successful_reauth_clears_flag_and_syncs_only_that_account(manager):
    dlg, core, parent = manager
    _select(dlg, 1)
    dlg._after_reauth(ACCOUNTS[1], True)
    assert "acc:eva@firma.cz" not in parent.accounts_needing_reauth
    core.execute.assert_any_call("sync.account", json.dumps({"account_id": "acc:eva@firma.cz"}))
    assert "obnoveno" in dlg.lbl_status.GetLabel()


def test_failed_reauth_keeps_account_unchanged_and_offers_no_password(manager):
    dlg, core, parent = manager
    dlg._after_reauth(ACCOUNTS[1], False)
    assert "acc:eva@firma.cz" in parent.accounts_needing_reauth
    assert not any(c.args[0] in ("account.update", "account.create") for c in core.execute.call_args_list)
    assert "heslo" not in dlg.lbl_status.GetLabel().lower()


def test_reauth_dialog_passes_account_id_and_explains_wrong_account(wx_app):
    frame = wx.Frame(None)
    core = MagicMock()
    core.query.return_value = json.dumps([{"provider": "microsoft", "configured": True, "permissions": "IMAP"}])
    core.execute.return_value = "req-1"
    listeners = {}
    router = SimpleNamespace(add_request_listener=lambda r, cb: listeners.__setitem__(r, cb),
                             remove_request_listener=lambda r: listeners.pop(r, None))
    dlg = OAuthDialog(frame, core=core, provider="microsoft", email_hint="eva@firma.cz",
                      account_id="acc:eva@firma.cz", router=router, open_browser=lambda u: True)
    try:
        dlg._on_open(None)
        assert json.loads(core.execute.call_args.args[1]) == {
            "provider": "microsoft", "email_hint": "eva@firma.cz", "account_id": "acc:eva@firma.cz"}
        listeners["req-1"]("oauth.failed", {"state": "wrong_account", "expected_email": "eva@firma.cz",
                                            "authorized_email": "jiny@outlook.com"})
        text = dlg.lbl_status.GetLabel()
        assert "eva@firma.cz" in text and "jiny@outlook.com" in text
        assert "beze změny" in text
        assert dlg.btn_open.GetLabel() == "Zkusit znovu" and dlg.btn_open.IsEnabled()
        assert not dlg.btn_accept_identity.IsShown(), "another account can never be accepted on re-auth"
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_main_window_tracks_accounts_needing_reauth(wx_app):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    win = EasyMailMainWindow(core=core)
    try:
        evt = SimpleNamespace(event_type="account.reauth_required", request_id="sync-1",
                              payload=json.dumps({"id": "acc:eva@firma.cz", "email_address": "eva@firma.cz"}))
        win.handle_backend_event(evt)
        assert win.accounts_needing_reauth == {"acc:eva@firma.cz"}
        assert "Přihlásit znovu" in win.GetStatusBar().GetStatusText(0)
    finally:
        win.Destroy()
