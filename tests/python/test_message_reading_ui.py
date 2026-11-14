"""Tests for Message Reading UI, standalone reader window and accessibility (§10, §11)."""

import json
from unittest.mock import MagicMock
import pytest
import wx

from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.reader_window import MessageReaderWindow


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


def test_reader_window_accessibility_attributes(wx_app):
    msg = {
        "id": "msg-123",
        "sender": "kolega@firma.cz",
        "subject": "Důležité oznámení",
        "date": "10:00",
        "status": "Nová",
        "body": "Ahoj,\n\nposílám slíbené informace.\nOdkaz: https://firma.cz/info",
        "attachments": [{"filename": "info.pdf", "size": 10240}],
    }
    reader = MessageReaderWindow(None, msg)
    try:
        assert "Důležité oznámení" in reader.GetTitle()
        assert reader.GetName() == "Okno čtení e-mailové zprávy"
        assert reader.txt_sender.GetName() == "Odesílatel zprávy"
        assert reader.txt_subject.GetName() == "Předmět zprávy"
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
                "sender": "a@seznam.cz",
                "subject": "Test",
                "date": "dnes",
                "size": "1 KB",
                "status": "Nová",
            }
        ]
        frame._populate_message_list()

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
