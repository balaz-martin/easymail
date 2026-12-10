"""Manual IMAP/SMTP setup with connection test (§8, §27.1)."""

import json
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
    dlg._select_provider("custom")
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
    dlg._select_provider("custom")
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
    assert labels[:2] == ["SSL/TLS", "STARTTLS"] and len(labels) == 3
    assert "nedoporučujeme" in labels[2], "the unencrypted option is last and marked"
    assert dlg.choice_imap_tls.GetSelection() == 0 and dlg.choice_smtp_tls.GetSelection() == 0


def test_plaintext_needs_confirmation_and_no_keeps_encryption(wizard, monkeypatch):
    import easymail.ui.account_wizard as aw

    dlg, core = wizard
    _fill_manual(dlg)
    asked = []
    monkeypatch.setattr(aw.wx, "MessageBox", lambda text, *a, **k: asked.append(text) or wx.NO)
    dlg.choice_imap_tls.SetSelection(2)
    dlg._on_security_changed("imap")
    assert asked and "nedoporučujeme" in asked[0].lower() and "čitelný text" in asked[0]
    assert dlg.choice_imap_tls.GetSelection() == 0, "No restores the encrypted choice"
    assert dlg.spin_imap_port.GetValue() == 993
    dlg._on_submit(None)
    params = json.loads(core.execute.call_args.args[1])
    assert params["imap_tls"] == "ssl_tls" and "allow_plaintext" not in params


def test_confirmed_plaintext_is_sent_with_the_confirmation(wizard, monkeypatch):
    import easymail.ui.account_wizard as aw

    dlg, core = wizard
    _fill_manual(dlg, imap="192.168.1.10", smtp="192.168.1.10")
    monkeypatch.setattr(aw.wx, "MessageBox", lambda *a, **k: wx.YES)
    for kind, choice in (("imap", dlg.choice_imap_tls), ("smtp", dlg.choice_smtp_tls)):
        choice.SetSelection(2)
        dlg._on_security_changed(kind)
    assert dlg.spin_imap_port.GetValue() == 143 and dlg.spin_smtp_port.GetValue() == 25
    assert "bez šifrování" in dlg.lbl_status.GetLabel()
    dlg._on_submit(None)
    cmd, raw = core.execute.call_args.args
    params = json.loads(raw)
    assert cmd == "account.test" and params["imap_tls"] == "plaintext" and params["smtp_tls"] == "plaintext"
    assert params["allow_plaintext"] is True
    dlg.router.listeners["test-1"]("account.test_ok", {"status": "ok"})
    assert dlg.account_data["allow_plaintext"] is True and dlg.account_data["imap_tls"] == "plaintext"


def test_editing_a_plaintext_account_does_not_ask_again(wx_app, monkeypatch):
    import easymail.ui.account_wizard as aw

    asked = []
    monkeypatch.setattr(aw.wx, "MessageBox", lambda *a, **k: asked.append(a) or wx.NO)
    core = MagicMock()
    core.has_account_credential.return_value = True
    dlg = AddAccountDialog(None, core=core, account_to_edit={
        "id": "acc:eva@firma.cz", "email_address": "eva@firma.cz", "provider": "custom",
        "imap_host": "10.0.0.5", "imap_port": 143, "imap_tls": "plaintext",
        "smtp_host": "10.0.0.5", "smtp_port": 25, "smtp_tls": "plaintext"})
    try:
        assert dlg.choice_imap_tls.GetSelection() == 2 and dlg.choice_smtp_tls.GetSelection() == 2
        assert "bez šifrování" in dlg.lbl_status.GetLabel(), "the warning is visible when editing"
        dlg.choice_imap_tls.SetSelection(2)
        dlg._on_security_changed("imap")
        assert asked == []
    finally:
        dlg.Destroy()


def test_pop3_account_is_tested_and_saved_as_pop3(wizard):
    dlg, core = wizard
    _fill_manual(dlg, imap="pop3.firma.cz")
    assert dlg.choice_protocol.GetSelection() == 0, "IMAP is the default"
    assert dlg.choice_protocol.GetName() == "Typ příchozího serveru"
    dlg.choice_protocol.SetSelection(1)
    dlg._on_protocol_changed()
    assert dlg.spin_imap_port.GetValue() == 995, "POP3S default port"
    assert dlg.txt_imap_host.GetName() == "Adresa příchozího serveru POP3"
    assert "zůstávají na serveru" in dlg.lbl_status.GetLabel()
    dlg.choice_imap_tls.SetSelection(1)
    dlg._on_security_changed("imap")
    assert dlg.spin_imap_port.GetValue() == 110
    dlg._on_submit(None)
    cmd, raw = core.execute.call_args.args
    params = json.loads(raw)
    assert cmd == "account.test" and params["incoming_protocol"] == "pop3"
    assert params["imap_host"] == "pop3.firma.cz" and params["imap_port"] == 110 and params["imap_tls"] == "starttls"
    dlg.router.listeners["test-1"]("account.test_ok", {"status": "ok"})
    assert dlg.account_data["incoming_protocol"] == "pop3"

    dlg.choice_protocol.SetSelection(0)
    dlg._on_protocol_changed()
    assert dlg.spin_imap_port.GetValue() == 143 and dlg.txt_imap_host.GetName() == "Adresa příchozího serveru IMAP"


def test_edit_prefills_pop3(wx_app):
    core = MagicMock()
    core.has_account_credential.return_value = True
    dlg = AddAccountDialog(None, core=core, account_to_edit={
        "id": "acc:eva@firma.cz", "email_address": "eva@firma.cz", "provider": "custom", "incoming_protocol": "pop3",
        "imap_host": "pop3.firma.cz", "imap_port": 995, "imap_tls": "ssl_tls",
        "smtp_host": "smtp.firma.cz", "smtp_port": 465, "smtp_tls": "ssl_tls"})
    try:
        assert dlg.incoming_protocol() == "pop3" and dlg.spin_imap_port.GetValue() == 995
        assert dlg.choice_imap_tls.GetName() == "Zabezpečení příchozího serveru POP3"
    finally:
        dlg.Destroy()


def test_pop3_failures_are_explained():
    assert "UIDL" in describe_test_failure({"message_key": "pop3.uidl_unsupported"})
    assert "POP3" in describe_test_failure({"stage": "pop3", "message_key": "x"})


def test_plaintext_refusal_is_explained():
    assert "nebylo potvrzeno" in describe_test_failure({"message_key": "account.plaintext_not_confirmed"})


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


def test_failed_test_explains_stage_and_keeps_dialog_open(wizard, monkeypatch):
    import easymail.ui.account_wizard as aw

    dlg, core = wizard
    boxes = []
    monkeypatch.setattr(aw.wx, "MessageBox", lambda text, *a, **k: boxes.append(text))
    _fill_manual(dlg)
    dlg._on_submit(None)
    dlg.router.listeners["test-1"]("account.test_failed",
                                   {"stage": "imap", "message_key": "imap.starttls_unsupported"})
    assert dlg.ended == [] and dlg.account_data is None
    assert "nepodporuje STARTTLS" in dlg.lbl_status.GetLabel()
    assert len(boxes) == 1 and "nepodporuje STARTTLS" in boxes[0], "a screen reader hears the failure"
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


def test_czech_presets_are_suggested_from_the_address():
    from easymail.ui.account_wizard import suggest_provider

    assert suggest_provider("jan@centrum.cz") == "centrum"
    assert suggest_provider("jan@Atlas.cz") == "atlas"
    assert suggest_provider("jan@volny.cz") == "volny"
    assert suggest_provider("jan@email.cz") == "seznam" and suggest_provider("jan@post.cz") == "seznam"
    assert suggest_provider("jan@tiscali.cz") is None, "no automatic unencrypted setup"


@pytest.mark.parametrize("address,provider,imap,smtp", [
    ("jan@centrum.cz", "centrum", "imap.centrum.cz", "smtp.centrum.cz"),
    ("jan@atlas.cz", "atlas", "imap.atlas.cz", "smtp.centrum.cz"),
    ("jan@volny.cz", "volny", "imap.volny.cz", "smtp.volny.cz"),
])
def test_czech_preset_fills_servers_and_saves_only_after_test(wizard, address, provider, imap, smtp):
    dlg, core = wizard
    dlg.txt_email.SetValue(address)
    assert dlg.selected_provider() == provider
    assert not dlg.txt_imap_host.IsShown(), "servers are set automatically"
    assert dlg.txt_pwd.IsShown()
    dlg.txt_pwd.SetValue("Tajne-Heslo")
    dlg._on_submit(None)

    cmd, raw = core.execute.call_args.args
    params = json.loads(raw)
    assert cmd == "account.test"
    assert (params["imap_host"], params["imap_port"], params["imap_tls"]) == (imap, 993, "ssl_tls")
    assert (params["smtp_host"], params["smtp_port"], params["smtp_tls"]) == (smtp, 465, "ssl_tls")
    assert "allow_plaintext" not in params
    assert dlg.ended == [] and dlg.account_data is None, "nothing saved before the test passes"

    dlg.router.listeners["test-1"]("account.test_ok", {"status": "ok"})
    assert dlg.ended == [wx.ID_OK]
    data = dlg.account_data
    assert data["provider"] == provider and data["auth_method"] == "password"
    assert data["incoming_protocol"] == "imap" and data["imap_host"] == imap


def test_editing_preset_account_keeps_its_provider(wx_app):
    frame = wx.Frame(None)
    dlg = AddAccountDialog(frame, core=None, account_to_edit={
        "id": "acc:jan@volny.cz", "email_address": "jan@volny.cz", "provider": "volny",
        "imap_host": "imap.volny.cz", "smtp_host": "smtp.volny.cz"})
    try:
        assert dlg.selected_provider() == "volny"
        assert not dlg.txt_imap_host.IsShown()
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_account_manager_names_czech_presets():
    from easymail.ui.account_manager_dialog import PROVIDER_LABELS
    from easymail.ui.account_wizard import PROVIDER_PRESETS

    assert all(k in PROVIDER_LABELS for k in PROVIDER_PRESETS)
