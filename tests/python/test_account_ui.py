"""Tests for Account Wizard and Account Manager UI per sections 27.1, 27.5 and 27.6."""

import pytest
import wx

from easymail.ui.account_wizard import AddAccountDialog, is_valid_email
from easymail.ui.account_manager_dialog import AccountManagerDialog


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


def test_email_validation_strict():
    assert is_valid_email("jan.novak@seznam.cz") is True
    assert is_valid_email("user@example.org") is True
    assert is_valid_email("invalid-email") is False
    assert is_valid_email("user@") is False
    assert is_valid_email("@example.com") is False
    assert is_valid_email("user@.com") is False


def test_add_account_dialog_accessibility_attributes(wx_app):
    frame = wx.Frame(None)
    dlg = AddAccountDialog(frame)
    try:
        assert dlg.GetName() == "Přidat poštovní účet"
        assert dlg.txt_name.GetName() == "Vaše zobrazované jméno"
        assert dlg.txt_email.GetName() == "E-mailová adresa"
        assert dlg.txt_pwd.GetName() == "Heslo nebo heslo aplikace"
        assert dlg.choice_provider.GetName() == "Výběr poskytovatele a způsobu přihlášení"
        assert dlg.btn_ok.GetName() == "Otestovat a připojit"
        assert dlg.btn_cancel.GetName() == "Zrušit nastavení účtu"
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_account_manager_dialog_accessibility_attributes(wx_app):
    frame = wx.Frame(None)
    dlg = AccountManagerDialog(frame)
    try:
        assert dlg.GetName() == "Dialog Správa poštovních účtů"
        assert dlg.list_accounts.GetName() == "Tabulka nakonfigurovaných účtů"
        assert dlg.btn_add.GetName() == "Přidat nový účet"
        assert dlg.btn_edit.GetName() == "Upravit vybraný účet"
        assert dlg.btn_test.GetName() == "Otestovat spojení vybraného účtu"
        assert dlg.btn_delete.GetName() == "Odstranit vybraný účet"
    finally:
        dlg.Destroy()
        frame.Destroy()
