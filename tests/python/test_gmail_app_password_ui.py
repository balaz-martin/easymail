"""Gmail with a Google app password next to OAuth (owner decision 2026-12-14, ADR 0017)."""

import json
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.account_wizard as aw
from easymail.ui.account_manager_dialog import AccountManagerDialog
from easymail.ui.account_wizard import AddAccountDialog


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


@pytest.fixture
def frame(wx_app):
    f = wx.Frame(None)
    yield f
    f.Destroy()


def make_wizard(frame, account_to_edit=None):
    core = MagicMock()
    core.execute.return_value = "test-1"
    core.has_account_credential.return_value = bool(account_to_edit)
    dlg = AddAccountDialog(frame, core=core, account_to_edit=account_to_edit)
    dlg.router = Router()
    dlg.ended = []
    dlg.EndModal = lambda code: dlg.ended.append(code)
    return dlg, core


def choose_gmail_app(dlg, address="jan@gmail.com"):
    dlg.txt_email.SetValue(address)
    assert dlg.selected_provider() == "google", "browser sign-in stays the suggestion"
    dlg._select_provider("google_app")
    dlg._on_provider_chosen(None)


def test_both_gmail_methods_are_offered(frame):
    dlg, _ = make_wizard(frame)
    try:
        keys = [k for k, _ in aw.PROVIDER_CHOICES]
        assert keys.index("google") < keys.index("google_app")
        label = dict(aw.PROVIDER_CHOICES)["google_app"]
        assert "heslem pro aplikace" in label
    finally:
        dlg.Destroy()


def test_app_password_choice_shows_password_and_steps(frame):
    dlg, _ = make_wizard(frame)
    try:
        assert not dlg.txt_gmail_steps.IsShown()
        choose_gmail_app(dlg)
        assert dlg.txt_pwd.IsShown() and not dlg.txt_imap_host.IsShown()
        assert dlg.txt_gmail_steps.IsShown()
        steps = dlg.txt_gmail_steps.GetValue()
        assert "myaccount.google.com/apppasswords" in steps and "dvoufázové ověření" in steps
        assert dlg.txt_gmail_steps.GetName() == "Jak získat heslo pro aplikace Gmail"
        assert dlg.btn_ok.GetLabel() == "Otestovat a připojit"

        dlg._select_provider("google")
        assert not dlg.txt_pwd.IsShown() and not dlg.txt_gmail_steps.IsShown()
    finally:
        dlg.Destroy()


def test_app_password_account_is_tested_then_saved_without_spaces(frame):
    dlg, core = make_wizard(frame)
    try:
        choose_gmail_app(dlg)
        dlg.txt_pwd.SetValue("abcd efgh ijkl mnop")
        dlg._on_submit(None)

        cmd, raw = core.execute.call_args.args
        params = json.loads(raw)
        assert cmd == "account.test"
        assert (params["imap_host"], params["imap_port"], params["imap_tls"]) == ("imap.gmail.com", 993, "ssl_tls")
        assert (params["smtp_host"], params["smtp_port"], params["smtp_tls"]) == ("smtp.gmail.com", 465, "ssl_tls")
        assert params["password"] == "abcdefghijklmnop"
        assert dlg.account_data is None, "nothing saved before the test passes"

        dlg.router.listeners["test-1"]("account.test_ok", {"status": "ok"})
        assert dlg.ended == [wx.ID_OK]
        data = dlg.account_data
        assert data["provider"] == "google" and data["auth_method"] == "password"
        assert data["email_address"] == "jan@gmail.com"
    finally:
        dlg.Destroy()


def test_rejected_gmail_password_explains_app_passwords(frame, monkeypatch):
    shown = []
    monkeypatch.setattr(aw.wx, "MessageBox", lambda text, *a, **k: shown.append(text) or wx.OK)
    dlg, _ = make_wizard(frame)
    try:
        choose_gmail_app(dlg)
        dlg.txt_pwd.SetValue("bezne-heslo")
        dlg._on_submit(None)
        dlg.router.listeners["test-1"]("command.failed", {"message_key": "imap.auth_rejected", "stage": "imap"})
        assert "jen heslo pro aplikace" in shown[0] and "Účet nebyl uložen" in shown[0]
        assert dlg.ended == []
    finally:
        dlg.Destroy()


def test_editing_app_password_account_keeps_the_method(frame):
    acct = {"id": "acc:jan@gmail.com", "email_address": "jan@gmail.com", "provider": "google",
            "auth_method": "password", "imap_host": "imap.gmail.com", "smtp_host": "smtp.gmail.com"}
    dlg, _ = make_wizard(frame, acct)
    try:
        assert dlg.selected_provider() == "google_app"
        assert dlg.txt_pwd.IsShown()
    finally:
        dlg.Destroy()


@pytest.mark.parametrize("stored,chosen", [("password", "google"), ("oauth2", "google_app")])
def test_sign_in_method_of_existing_account_cannot_be_switched(frame, stored, chosen):
    acct = {"id": "acc:jan@gmail.com", "email_address": "jan@gmail.com", "provider": "google",
            "auth_method": stored, "imap_host": "imap.gmail.com", "smtp_host": "smtp.gmail.com"}
    dlg, core = make_wizard(frame, acct)
    try:
        dlg._select_provider(chosen)
        dlg.txt_pwd.SetValue("abcdefghijklmnop")
        dlg._on_submit(None)
        assert "nelze změnit" in dlg.lbl_status.GetLabel()
        assert core.execute.call_count == 0 and dlg.ended == [] and dlg.account_data is None
    finally:
        dlg.Destroy()


def test_account_manager_distinguishes_gmail_methods(frame):
    core = MagicMock()
    core.list_accounts.return_value = json.dumps([
        {"id": "a1", "display_name": "Jan", "email_address": "jan@gmail.com", "provider": "google",
         "auth_method": "password"},
        {"id": "a2", "display_name": "Eva", "email_address": "eva@gmail.com", "provider": "google",
         "auth_method": "oauth2"},
    ])
    dlg = AccountManagerDialog(frame, core=core)
    try:
        assert dlg.list_accounts.GetItemCount() == 2
        assert dlg.list_accounts.GetItemText(0, 2) == "Gmail (heslo pro aplikace)"
        assert dlg.list_accounts.GetItemText(1, 2) == "Gmail / Google Workspace"
    finally:
        dlg.Destroy()
