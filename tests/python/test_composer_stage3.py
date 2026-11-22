"""Integration and unit tests for Stage 3 Composer GUI and logic (sections 7.1, 7.2, 12, 13)."""

import json
import pytest
import wx

from easymail.ui.composer_window import MessageComposerWindow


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


class MockCore:
    def __init__(self):
        self.commands = []

    def execute(self, cmd_type, params_json=None):
        self.commands.append((cmd_type, json.loads(params_json) if params_json else {}))
        return "mock-req-id"

    def poll_events(self, max_items=50, timeout_ms=0):
        return []


def test_composer_initialization_fields(wx_app):
    accounts = [
        {"id": "acc-1", "display_name": "Jan Novak", "email_address": "jan@example.cz"}
    ]
    frame = MessageComposerWindow(
        None,
        core=MockCore(),
        accounts=accounts,
        title="Nová zpráva",
    )

    assert frame.choice_account.GetCount() == 1
    assert "Jan Novak" in frame.choice_account.GetString(0)
    assert frame.txt_to.GetValue() == ""
    assert frame.txt_subject.GetValue() == ""
    assert frame.txt_body.GetValue() == ""
    assert not frame.txt_bcc.IsShown()
    assert not frame.list_attachments.IsShown()

    frame.Destroy()


def test_composer_reply_mode_prefill(wx_app):
    initial_draft = {
        "to": ["kolega@firma.cz"],
        "cc": [],
        "bcc": [],
        "subject": "Re: Důležitá zpráva",
        "body": "\n\nDne 30.3.2026, kolega@firma.cz napsal(a):\n> Původní text",
        "in_reply_to": "<orig-1@firma.cz>",
        "references": "<orig-1@firma.cz>",
    }

    frame = MessageComposerWindow(
        None,
        core=MockCore(),
        initial_draft=initial_draft,
        title="Odpovědět na zprávu",
    )

    assert frame.txt_to.GetValue() == "kolega@firma.cz"
    assert frame.txt_subject.GetValue() == "Re: Důležitá zpráva"
    assert "> Původní text" in frame.txt_body.GetValue()
    assert frame.in_reply_to == "<orig-1@firma.cz>"

    frame.Destroy()


def test_composer_forward_mode_prefill(wx_app):
    initial_draft = {
        "to": [],
        "cc": [],
        "bcc": [],
        "subject": "Fwd: Nabídka",
        "body": "\n\n-------- Původní zpráva --------\nPředmět: Nabídka",
        "attachments": [
            {"id": "att-1", "filename": "nabidka.pdf", "size": 1024, "data_base64": "JVBERg=="}
        ],
    }

    frame = MessageComposerWindow(
        None,
        core=MockCore(),
        initial_draft=initial_draft,
        title="Přeposlat zprávu",
    )

    assert frame.txt_to.GetValue() == ""
    assert frame.txt_subject.GetValue() == "Fwd: Nabídka"
    assert len(frame.attachments) == 1
    assert frame.list_attachments.IsShown()
    assert "nabidka.pdf" in frame.list_attachments.GetString(0)

    frame.Destroy()


def test_composer_save_draft_dispatches_core_command(wx_app, monkeypatch):
    # A manual save confirms with a modal message box; never block the test run on it.
    shown = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: shown.append(a) or wx.OK)
    mock_core = MockCore()
    frame = MessageComposerWindow(
        None,
        core=mock_core,
        accounts=[{"id": "acc-1", "email_address": "ja@firma.cz"}],
    )

    frame.txt_to.SetValue("target@firma.cz")
    frame.txt_subject.SetValue("Rozepsaný koncept")
    frame.txt_body.SetValue("Ahoj, píšu...")

    frame.save_draft(manual=True)

    assert len(mock_core.commands) == 1
    cmd, params = mock_core.commands[0]
    assert cmd == "composer.save_draft"
    assert params["to"] == ["target@firma.cz"]
    assert params["subject"] == "Rozepsaný koncept"
    assert params["body"] == "Ahoj, píšu..."
    assert shown and shown[0][0] == "Koncept byl uložen."

    frame.Destroy()


def test_composer_toggle_bcc(wx_app):
    frame = MessageComposerWindow(None, core=MockCore())
    assert not frame.txt_bcc.IsShown()

    frame.toggle_bcc()
    assert frame.txt_bcc.IsShown()

    frame.toggle_bcc()
    assert not frame.txt_bcc.IsShown()

    frame.Destroy()
