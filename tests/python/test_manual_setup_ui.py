"""Manual IMAP/SMTP setup with connection test (§8, §27.1)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

from easymail.ui.account_wizard import AddAccountDialog, describe_test_failure, is_valid_hostname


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
def wizard(wx_app):
    frame = wx.Frame(None)
    core = MagicMock()
    core.execute.return_value = "test-1"
    core.has_account_credential.return_value = False
    dlg = AddAccountDialog(frame, core=core)
    dlg.router = Router()
    dlg.ended = []
    dlg.EndModal = lambda code: dlg.ended.append(code)
    yield dlg, core
    dlg.Destroy()
    frame.Destroy()


def _fill_manual(dlg, imap="mail.firma.cz", smtp="smtp.firma.cz"):
    dlg.txt_email.SetValue("eva@firma.cz")
    dlg.choice_provider.SetSelection(3)
    dlg._on_provider_chosen(None)
    dlg.txt_imap_host.SetValue(imap)
    dlg.txt_smtp_host.SetValue(smtp)
    dlg.txt_pwd.SetValue("Tajne-Heslo")


def test_hostname_validation():
    assert is_valid_hostname("mail.firma.cz") and is_valid_hostname("10.0.0.5")
    for bad in ("https://mail.cz", "mail.cz:993", "mail cz", "", "-x.cz"):
        assert not is_valid_hostname(bad)


def test_server_fields_only_for_custom_provider_and_accessible(wizard):
    dlg, _core = wizard
    assert not dlg.txt_imap_host.IsShown()
    dlg.choice_provider.SetSelection(3)
    dlg._on_provider_chosen(None)
    for ctrl, name in [
        (dlg.txt_imap_host, "Adresa příchozího serveru IMAP"),
        (dlg.spin_imap_port, "Port příchozího serveru IMAP"),
        (dlg.choice_imap_tls, "Zabezpečení příchozího serveru IMAP"),
        (dlg.txt_smtp_host, "Adresa odchozího serveru SMTP"),
        (dlg.spin_smtp_port, "Port odchozího serveru SMTP"),
        (dlg.choice_smtp_tls, "Zabezpečení odchozího serveru SMTP"),
    ]:
        assert ctrl.IsShown() and ctrl.GetName() == name
    assert dlg.txt_pwd.IsShown()
    labels = [dlg.choice_imap_tls.GetString(i) for i in range(dlg.choice_imap_tls.GetCount())]
    assert labels == ["SSL/TLS", "STARTTLS"], "no unencrypted option"


def test_security_choice_moves_default_port_only(wizard):
    dlg, _core = wizard
    dlg.choice_smtp_tls.SetSelection(1)
    dlg._on_security_changed("smtp")
    assert dlg.spin_smtp_port.GetValue() == 587
    dlg.spin_imap_port.SetValue(1993)  # custom port is kept
    dlg.choice_imap_tls.SetSelection(1)
    dlg._on_security_changed("imap")
    assert dlg.spin_imap_port.GetValue() == 1993


def test_invalid_host_blocks_submit(wizard):
    dlg, core = wizard
    _fill_manual(dlg, imap="https://mail.firma.cz")
    dlg._on_submit(None)
    assert not core.execute.called
    assert "příchozího serveru IMAP" in dlg.lbl_status.GetLabel()


def test_account_saved_only_after_successful_test(wizard):
    dlg, core = wizard
    _fill_manual(dlg)
    dlg.choice_smtp_tls.SetSelection(1)
    dlg._on_security_changed("smtp")
    dlg._on_submit(None)

    cmd, raw = core.execute.call_args.args
    params = json.loads(raw)
    assert cmd == "account.test"
    assert params["imap_host"] == "mail.firma.cz" and params["imap_tls"] == "ssl_tls"
    assert params["smtp_port"] == 587 and params["smtp_tls"] == "starttls"
    assert params["password"] == "Tajne-Heslo"
    assert dlg.ended == [] and dlg.account_data is None, "nothing saved before the test passes"
    assert not dlg.btn_ok.IsEnabled(), "no duplicate submission while testing"

    dlg._on_submit(None)
    assert core.execute.call_count == 1

    dlg.router.listeners["test-1"]("account.test_ok", {"status": "ok"})
    assert dlg.ended == [wx.ID_OK]
    data = dlg.account_data
    assert data["provider"] == "custom" and data["auth_method"] == "password"
    assert data["smtp_host"] == "smtp.firma.cz" and data["smtp_tls"] == "starttls"
    assert data["password"] == "Tajne-Heslo", "handed to the core once by the caller"
    assert dlg.txt_pwd.GetValue() == ""


def test_failed_test_explains_stage_and_keeps_dialog_open(wizard):
    dlg, core = wizard
    _fill_manual(dlg)
    dlg._on_submit(None)
    dlg.router.listeners["test-1"]("account.test_failed",
                                   {"stage": "imap", "message_key": "imap.starttls_unsupported"})
    assert dlg.ended == [] and dlg.account_data is None
    assert "nepodporuje STARTTLS" in dlg.lbl_status.GetLabel()
    assert dlg.btn_ok.IsEnabled()
    assert "test-1" not in dlg.router.listeners


def test_escape_cancels_running_test_without_closing(wizard):
    dlg, core = wizard
    _fill_manual(dlg)
    dlg._on_submit(None)
    dlg._on_cancel(None)
    core.cancel.assert_called_once_with("test-1")
    assert dlg.ended == []
    assert "zrušen" in dlg.lbl_status.GetLabel()
    dlg._on_cancel(None)
    assert dlg.ended == [wx.ID_CANCEL]


def test_edit_prefills_servers_and_tests_with_stored_password(wx_app):
    frame = wx.Frame(None)
    core = MagicMock()
    core.execute.return_value = "test-9"
    core.has_account_credential.return_value = True
    acct = {"id": "acc:eva@firma.cz", "email_address": "eva@firma.cz", "provider": "custom",
            "auth_method": "password", "imap_host": "mail.firma.cz", "imap_port": 143,
            "imap_tls": "starttls", "smtp_host": "smtp.firma.cz", "smtp_port": 587, "smtp_tls": "starttls"}
    dlg = AddAccountDialog(frame, core=core, account_to_edit=acct)
    dlg.router = Router()
    dlg.EndModal = lambda code: None
    try:
        assert dlg.txt_imap_host.GetValue() == "mail.firma.cz"
        assert dlg.spin_imap_port.GetValue() == 143
        assert dlg.choice_imap_tls.GetStringSelection() == "STARTTLS"
        dlg.txt_imap_host.SetValue("imap2.firma.cz")
        dlg._on_submit(None)
        params = json.loads(core.execute.call_args.args[1])
        assert params["id"] == "acc:eva@firma.cz" and "password" not in params
        assert params["imap_host"] == "imap2.firma.cz"
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_username_field_is_optional_accessible_and_passed_to_test(wizard):
    dlg, core = wizard
    _fill_manual(dlg)
    assert dlg.txt_username.IsShown()
    assert dlg.txt_username.GetName() == "Uživatelské jméno pro příchozí i odchozí server"
    dlg._on_submit(None)
    assert json.loads(core.execute.call_args.args[1])["username"] == "", "empty = e-mail address"

    dlg._finish_test()
    dlg.txt_username.SetValue("  FIRMA\\eva  ")
    dlg._on_submit(None)
    params = json.loads(core.execute.call_args.args[1])
    assert params["username"] == "FIRMA\\eva"
    dlg.router.listeners["test-1"]("account.test_ok", {})
    assert dlg.account_data["username"] == "FIRMA\\eva"


def test_username_with_control_characters_is_rejected(wizard):
    dlg, core = wizard
    _fill_manual(dlg)
    dlg.txt_username.SetValue("eva\x07")
    dlg._on_submit(None)
    assert not core.execute.called
    assert "Uživatelské jméno" in dlg.lbl_status.GetLabel()


def test_edit_prefills_username(wx_app):
    frame = wx.Frame(None)
    core = MagicMock()
    core.has_account_credential.return_value = True
    acct = {"id": "acc:eva@firma.cz", "email_address": "eva@firma.cz", "provider": "custom",
            "auth_method": "password", "username": "eva.novakova", "imap_host": "mail.firma.cz",
            "imap_port": 993, "smtp_host": "mail.firma.cz", "smtp_port": 465}
    dlg = AddAccountDialog(frame, core=core, account_to_edit=acct)
    try:
        assert dlg.txt_username.GetValue() == "eva.novakova"
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_failure_messages_are_czech_and_stage_specific():
    assert "příchozí" in describe_test_failure({"stage": "imap", "message_key": "imap.auth_rejected"}).lower()
    assert "odchozí" in describe_test_failure({"stage": "smtp", "message_key": "smtp.auth_rejected"}).lower()
    assert "SMTP" in describe_test_failure({"stage": "smtp", "message_key": "neznamy"})
