"""Tests for synchronization event handling in UI per specification sections 6 and 10."""

import json
from unittest.mock import MagicMock
import pytest
import wx

from easymail.ui.main_window import EasyMailMainWindow


class MockEvent:
    def __init__(self, event_type: str, payload: dict):
        self.schema_version = 1
        self.event_id = "test-evt-id"
        self.request_id = "test-req-id"
        self.account_id = "test-acct-id"
        self.occurred_at = "2026-03-30T10:00:00Z"
        self.event_type = event_type
        self.payload = json.dumps(payload)


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


def test_ui_handles_folder_synced_event(wx_app):
    mock_core = MagicMock()
    mock_core.poll_events.return_value = []

    frame = EasyMailMainWindow(core=mock_core)
    try:
        sample_messages = [
            {
                "sender": "kolega@seznam.cz",
                "subject": "Schůzka zítra",
                "date": "10:30",
                "size": "2 KB",
                "status": "Nová",
                "body": "Ahoj, platí zítřejší schůzka?",
            }
        ]
        evt = MockEvent("folder.synced", {"messages": sample_messages})
        frame.handle_backend_event(evt)

        assert len(frame.messages) == 1
        assert frame.messages[0]["subject"] == "Schůzka zítra"
        assert frame.list_messages.GetItemCount() == 1
    finally:
        frame.Destroy()
