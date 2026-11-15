# -*- coding: utf-8 -*-
"""Tests for Message Reading UI, standalone reader window, RFC 2047 header decoding and accessibility (§10, §11)."""

import json
from unittest.mock import MagicMock
import pytest
import wx

from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.reader_window import MessageReaderWindow, clean_header_text


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    if app is None:
        app = wx.App()
    yield app


def test_clean_header_text_decodes_rfc2047():
    # UTF-8 Base64
    utf8_b = "=?UTF-8?B?UMWZw61sacWhIMW+bHXFpW91xI1rw70ga8WvxYg=?="
    assert clean_header_text(utf8_b) == "Příliš žluťoučký kůň"

    # UTF-8 Quoted-Printable
    utf8_q = "=?utf-8?Q?Dobr=C3=BD_den=2C_zkou=C5=A1ka?="
    assert clean_header_text(utf8_q) == "Dobrý den, zkouška"

    # Windows-1250 / ISO-8859-2
    iso_q = "=?ISO-8859-2?Q?P=F8=EDli=B9?="
    assert clean_header_text(iso_q) == "Příliš"

    # Normal text without encoding
    assert clean_header_text("Normální text") == "Normální text"


def test_reader_window_accessibility_attributes_and_clean_headers(wx_app):
    msg = {
        "id": "msg-123",
        "sender": "=?utf-8?B?SmFuIE5vdsOraw==?= <kolega@firma.cz>",
        "subject": "=?UTF-8?B?RMWvbGXFvml0w6kgb3puw6FtZW7DrQ==?=",
        "date": "10:00",
        "status": "Nová",
        "body": "Ahoj,\n\nposílám slíbené informace.\nOdkaz: https://firma.cz/info",
        "attachments": [{"filename": "info.pdf", "size": 10240}],
    }
    reader = MessageReaderWindow(None, msg)
    try:
        assert "Důležité oznámení" in reader.GetTitle()
        assert "=?" not in reader.GetTitle()
        assert reader.GetName() == "Okno čtení e-mailové zprávy"
        assert reader.txt_sender.GetName() == "Odesílatel zprávy"
        assert "Novák" in reader.txt_sender.GetValue()
        assert "=?" not in reader.txt_sender.GetValue()
        assert reader.txt_subject.GetName() == "Předmět zprávy"
        assert "Důležité oznámení" in reader.txt_subject.GetValue()
        assert reader.txt_date.GetName() == "Datum doručení zprávy"
        assert reader.txt_body.GetName() == "Text těla zprávy"
        assert reader.list_attachments.GetName() == "Přílohy zprávy"
        assert reader.txt_body.GetValue() == msg["body"]
    finally:
        reader.Destroy()


def test_main_window_message_body_loaded_event_updates_preview(wx_app):
    mock_core = MagicMock()
    mock_core.poll_events.return_value = []

    frame = EasyMailMainWindow(core=mock_core)
    try:
        frame.messages = [
            {
                "id": "m-1",
                "uid": 1,
                "sender": "=?UTF-8?B?SmFuIE5vdsOraw==?= <a@seznam.cz>",
                "subject": "=?UTF-8?B?VGVzdG92YWPDrSB6cHLDoXZh?=",
                "date": "dnes",
                "size": "1 KB",
                "status": "Nová",
            }
        ]
        frame._populate_message_list()

        # Check list control contains decoded text
        rendered_sender = frame.list_messages.GetItem(0, 1).GetText()
        assert "Jan" in rendered_sender
        assert "Novák" in rendered_sender
        assert "<a@seznam.cz>" in rendered_sender

        rendered_subject = frame.list_messages.GetItem(0, 2).GetText()
        assert "Testovací zpráva" in rendered_subject

        class Evt:
            schema_version = 1
            event_type = "message.body_loaded"
            payload = json.dumps({
                "message_id": "m-1",
                "account_id": "acc-1",
                "text_body": "Tělo zprávy úspěšně načteno.",
                "attachments": [],
            })

        frame.handle_backend_event(Evt())
        assert frame.messages[0]["body"] == "Tělo zprávy úspěšně načteno."
        assert frame.txt_preview.GetValue() == "Tělo zprávy úspěšně načteno."
    finally:
        frame.Destroy()


def test_main_window_toggle_read_state(wx_app):
    mock_core = MagicMock()
    mock_core.poll_events.return_value = []

    frame = EasyMailMainWindow(core=mock_core)
    try:
        frame.messages = [
            {"id": "m-1", "uid": 1, "sender": "s@seznam.cz", "subject": "Test", "date": "dnes", "size": "1 KB", "status": "Nová"}
        ]
        frame._populate_message_list()
        frame.list_messages.Select(0)

        # Toggle read
        frame.toggle_current_read_state()
        assert frame.messages[0]["status"] == "Přečteno"
        assert frame.list_messages.GetItemText(0, 0) == "Přečteno"

        # Toggle unread
        frame.toggle_current_read_state()
        assert frame.messages[0]["status"] == "Nepřečteno"
        assert frame.list_messages.GetItemText(0, 0) == "Nepřečteno"
    finally:
        frame.Destroy()
