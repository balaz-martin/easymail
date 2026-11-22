# -*- coding: utf-8 -*-
"""Tests for Stage 4 & 5 Import/Export (EML, MBOX, VCF) and Link Security Phishing Check (§9.3, §15, §17)."""

import pytest
import wx

from easymail.ui.import_export_dialog import ImportExportDialog
from easymail.ui.link_security_dialog import SuspiciousLinkDialog


@pytest.fixture(scope="module")
def wx_app():
    # Destroy the app this module created, like the other modules: queued
    # CallAfter work of destroyed windows must not leak into later modules.
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def test_suspicious_link_dialog_accessible(wx_app):
    dlg = SuspiciousLinkDialog(
        None,
        display_text="https://banka.cz",
        destination_url="http://192.168.1.1/phishing",
        warning_reasons=["Cílová adresa je číselná IP adresa", "Nesoulad textu a cíle"],
    )
    try:
        assert dlg.GetName() == "Bezpečnostní varování pro otevření odkazu"
        assert dlg.btn_cancel.GetName() == "Zrušit otevření odkazu"
        assert "IP adresa" in dlg.txt_reasons.GetValue()
    finally:
        dlg.Destroy()


def test_import_export_dialog_options_and_accessibility(wx_app):
    msg = {
        "id": "m-1",
        "sender": "kolega@firma.cz",
        "subject": "Faktura za konzultace",
        "date": "10:00",
        "body": "Dobrý den, posílám fakturu.",
    }
    dlg = ImportExportDialog(None, current_message=msg, current_messages=[msg])
    try:
        assert dlg.GetName() == "Průvodce importem a exportem"
        assert dlg.radio_box.GetCount() == 5
        assert "EML" in dlg.radio_box.GetString(0)
        assert "MBOX" in dlg.radio_box.GetString(1)
        assert "vCard" in dlg.radio_box.GetString(3)
    finally:
        dlg.Destroy()
