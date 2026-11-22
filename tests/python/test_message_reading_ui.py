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
    # Destroy the app this module created, like the other modules: queued
    # CallAfter work of destroyed windows must not leak into later modules.
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def test_clean_header_text_decodes_rfc2047():
    # UTF-8 Base64: "Příliš žluťoučký kůň"
    utf8_b = "=?UTF-8?B?UMWZw61sacWhIMW+bHXFpW91xI1rw70ga8WvxYg=?="
    expected_b = "P\u0159\u00edli\u0161 \u017elu\u0165ou\u010dk\u00fd k\u016f\u0148"
    assert clean_header_text(utf8_b) == expected_b

    # UTF-8 Quoted-Printable: "Dobrý den, zkouška"
    utf8_q = "=?utf-8?Q?Dobr=C3=BD_den=2C_zkou=C5=A1ka?="
    expected_q = "Dobr\u00fd den, zkou\u0161ka"
    assert clean_header_text(utf8_q) == expected_q

    # Windows-1250 / ISO-8859-2: "Příliš"
    iso_q = "=?ISO-8859-2?Q?P=F8=EDli=B9?="
    expected_iso = "P\u0159\u00edli\u0161"
    assert clean_header_text(iso_q) == expected_iso

    # Normal text without encoding
    assert clean_header_text("Normalni text") == "Normalni text"


def test_reader_window_accessibility_attributes_and_clean_headers(wx_app):
    # "Jan Novák" in UTF-8 Base64 is SmFuIE5vdsOhaw==
    msg = {
        "id": "msg-123",
        "sender": "=?utf-8?B?SmFuIE5vdsOhaw==?= <kolega@firma.cz>",
        "subject": "=?UTF-8?B?RMWvbGXFvml0w6kgb3puw6FtZW7DrQ==?=",
        "date": "10:00",
        "status": "Nov\u00e1",
        "body": "Ahoj,\n\npos\u00edl\u00e1m sl\u00edben\u00e9 informace.\nOdkaz: https://firma.cz/info",
        "attachments": [{"filename": "info.pdf", "size": 10240}],
    }
    reader = MessageReaderWindow(None, msg)
    try:
        title = reader.GetTitle()
        assert "D\u016fle\u017eit\u00e9 ozn\u00e1men\u00ed" in title
        assert "=?" not in title
        assert reader.GetName() == "Okno \u010dten\u00ed e-mailov\u00e9 zpr\u00e1vy"
        assert reader.txt_sender.GetName() == "Odes\u00edlatel zpr\u00e1vy"

        sender_val = reader.txt_sender.GetValue()
        assert "Jan" in sender_val
        assert "Nov\u00e1k" in sender_val
        assert "=?" not in sender_val

        assert reader.txt_subject.GetName() == "P\u0159edm\u011bt zpr\u00e1vy"
        assert "D\u016fle\u017eit\u00e9 ozn\u00e1men\u00ed" in reader.txt_subject.GetValue()
        assert reader.txt_date.GetName() == "Datum doru\u010den\u00ed zpr\u00e1vy"
        assert reader.txt_body.GetName() == "Text t\u011bla zpr\u00e1vy"
        assert reader.list_attachments.GetName() == "P\u0159\u00edlohy zpr\u00e1vy"
        assert reader.txt_body.GetValue() == msg["body"]
    finally:
        reader.Destroy()


def test_main_window_message_body_loaded_event_updates_preview(wx_app):
    mock_core = MagicMock()
    mock_core.poll_events.return_value = []

    frame = EasyMailMainWindow(core=mock_core)
    try:
        # "Jan Novák" in UTF-8 Base64 is SmFuIE5vdsOhaw==
        frame.messages = [
            {
                "id": "m-1",
                "uid": 1,
                "sender": "=?UTF-8?B?SmFuIE5vdsOhaw==?= <a@seznam.cz>",
                "subject": "=?UTF-8?B?VGVzdG92YWPDrSB6cHLDoXZh?=",
                "date": "dnes",
                "size": "1 KB",
                "status": "Nov\u00e1",
            }
        ]
        frame._populate_message_list()

        # Check list control contains decoded text
        rendered_sender = frame.list_messages.GetItem(0, 1).GetText()
        assert "Jan" in rendered_sender
        assert "Nov\u00e1k" in rendered_sender
        assert "<a@seznam.cz>" in rendered_sender

        rendered_subject = frame.list_messages.GetItem(0, 2).GetText()
        assert "Testovac\u00ed zpr\u00e1va" in rendered_subject

        class Evt:
            schema_version = 1
            event_type = "message.body_loaded"
            payload = json.dumps({
                "message_id": "m-1",
                "account_id": "acc-1",
                "text_body": "T\u011blo zpr\u00e1vy \u00fasp\u011b\u0161n\u011b na\u010dteno.",
                "attachments": [],
            })

        frame.handle_backend_event(Evt())
        assert frame.messages[0]["body"] == "T\u011blo zpr\u00e1vy \u00fasp\u011b\u0161n\u011b na\u010dteno."
        assert frame.txt_preview.GetValue() == "T\u011blo zpr\u00e1vy \u00fasp\u011b\u0161n\u011b na\u010dteno."
    finally:
        frame.Destroy()


def run_inline(work, done):
    """Stand-in for the window's background runner: no thread, no event loop."""
    try:
        result, error = work(), None
    except Exception as e:
        result, error = None, e
    done(result, error)


def test_main_window_toggle_read_state(wx_app):
    mock_core = MagicMock()
    mock_core.poll_events.return_value = []
    mock_core.change_message_flag.return_value = "done"

    frame = EasyMailMainWindow(core=mock_core)
    frame.settings.values["display.mark_read_on_view"] = False
    frame._in_background = run_inline
    try:
        frame.messages = [
            {"id": "m-1", "uid": 1, "sender": "s@seznam.cz", "subject": "Test", "date": "dnes", "size": "1 KB", "status": "Nov\u00e1"}
        ]
        frame._populate_message_list()
        frame.list_messages.Select(0)

        # Toggle read: shown at once, sent to the server in the background
        frame.toggle_current_read_state()
        mock_core.change_message_flag.assert_called_with("m-1", "seen", True)
        assert frame.messages[0]["status"] == "P\u0159e\u010dteno"
        assert frame.list_messages.GetItemText(0, 0) == "P\u0159e\u010dteno"

        # Toggle unread
        frame.toggle_current_read_state()
        assert frame.messages[0]["status"] == "Nep\u0159e\u010dteno"
        assert frame.list_messages.GetItemText(0, 0) == "Nep\u0159e\u010dteno"

        # Server refuses: the old state is put back and the refusal is announced.
        mock_core.change_message_flag.side_effect = RuntimeError("IMAP_CONFLICT")
        frame.toggle_current_read_state()
        assert frame.messages[0]["status"] == "Nep\u0159e\u010dteno"
        assert "nepoda\u0159ilo" in frame.GetStatusBar().GetStatusText(0)

        # Offline: shown, and said to be waiting for a connection.
        mock_core.change_message_flag.side_effect = None
        mock_core.change_message_flag.return_value = "pending"
        frame.toggle_current_flagged_state()
        assert frame.messages[0]["is_flagged"] is True
        assert frame.list_messages.GetItemText(0, 0).endswith("s hv\u011bzdi\u010dkou, \u010dek\u00e1 na p\u0159ipojen\u00ed")
    finally:
        frame.Destroy()
