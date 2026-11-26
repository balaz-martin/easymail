"""What a screen reader really reads (MSAA accName on Windows), not SetName().

Windows names an edit, spin, list or combo box after the text label created
just before it. These tests guard the order of creation.
"""

import json
from unittest.mock import MagicMock

import pytest
import wx

from msaa import AVAILABLE, accessible_name

pytestmark = pytest.mark.skipif(not AVAILABLE, reason="MSAA exists only on Windows")


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def test_every_account_field_is_read_with_its_own_label(wx_app):
    from easymail.ui.account_wizard import AddAccountDialog

    dlg = AddAccountDialog(None, core=None)
    try:
        dlg.choice_provider.SetSelection(3)
        dlg._on_provider_chosen(None)
        dlg.Show()
        expected = {
            dlg.txt_email: "E-mailová adresa (*):",
            dlg.txt_pwd: "Heslo aplikace (*):",
            dlg.choice_protocol: "Typ příchozího serveru:",
            dlg.txt_imap_host: "Adresa příchozího serveru (IMAP):",
            dlg.spin_imap_port: "Port příchozího serveru (IMAP):",
            dlg.choice_imap_tls: "Zabezpečení příchozího serveru (IMAP):",
            dlg.txt_smtp_host: "Adresa odchozího serveru (SMTP):",
            dlg.spin_smtp_port: "Port odchozího serveru (SMTP):",
            dlg.choice_smtp_tls: "Zabezpečení odchozího serveru (SMTP):",
            dlg.txt_username: "Uživatelské jméno (volitelné):",
        }
        assert {accessible_name(c): n for c, n in expected.items()} == {n: n for n in expected.values()}

        dlg.choice_protocol.SetSelection(1)
        dlg._on_protocol_changed()
        assert accessible_name(dlg.txt_imap_host) == "Adresa příchozího serveru (POP3):"
        assert accessible_name(dlg.spin_imap_port) == "Port příchozího serveru (POP3):"
    finally:
        dlg.Destroy()


def test_message_list_is_named_after_the_chosen_folder(wx_app):
    from easymail.ui.main_window import EasyMailMainWindow

    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.list_folders.return_value = json.dumps([])
    core.list_accounts.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    try:
        w.Show()
        assert accessible_name(w.list_messages) != "Hledat ve zprávách:"
        assert accessible_name(w.txt_search) == "Hledat ve zprávách:"
        w.set_message_list_name("Odeslaná pošta")
        assert accessible_name(w.list_messages) == "Odeslaná pošta"
        w.set_message_list_name("Projekty & smlouvy")
        assert accessible_name(w.list_messages) == "Projekty & smlouvy"
    finally:
        w.Destroy()
