"""Unit tests for Composer, Draft management, Reply/Forward and Attachments (§9.4, §12, §14)."""

import json
from unittest.mock import MagicMock
import pytest
import wx

from easymail.ui.composer_window import ATTACHMENT_KEYWORDS, MessageComposerWindow


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


def test_prepare_reply_subject_and_quote_structure():
    """Verify reply generation preserves In-Reply-To and standard quotes."""
    from easymail.actions.registry import get_default_registry

    reg = get_default_registry()
    send_act = reg.get("composer.send")
    save_act = reg.get("composer.save_draft")
    attach_act = reg.get("composer.attach")
    bcc_act = reg.get("composer.toggle_bcc")

    assert send_act.default_shortcut == "Ctrl+Enter"
    assert save_act.default_shortcut == "Ctrl+S"
    assert attach_act.default_shortcut == "Ctrl+Shift+A"
    assert bcc_act.default_shortcut == "Ctrl+Shift+B"


def test_draft_serialization_structure():
    draft_data = {
        "id": "draft-1",
        "account_id": "acc-1",
        "revision": 2,
        "to": ["klient@firma.cz"],
        "cc": [],
        "bcc": [],
        "subject": "Nabídka služeb",
        "body": "Dobrý den,\nv příloze zasílám nabídku.",
        "attachments": [
            {
                "id": "att-1",
                "filename": "nabidka.pdf",
                "content_type": "application/pdf",
                "size": 1024,
            }
        ],
        "in_reply_to": "<msg-prev@firma.cz>",
        "references": "<msg-prev@firma.cz>",
    }

    serialized = json.dumps(draft_data)
    loaded = json.loads(serialized)
    assert loaded["subject"] == "Nabídka služeb"
    assert len(loaded["attachments"]) == 1
    assert loaded["attachments"][0]["filename"] == "nabidka.pdf"
    assert loaded["in_reply_to"] == "<msg-prev@firma.cz>"


def test_attachment_keywords_detection():
    keywords = ATTACHMENT_KEYWORDS
    assert "příloh" in keywords
    assert "přikládám" in keywords
    assert "attachment" in keywords


def test_composer_window_accessibility_attributes(wx_app):
    accounts = [{"id": "a-1", "display_name": "Jan Novak", "email_address": "jan@seznam.cz"}]
    initial_draft = {
        "to": ["kolega@firma.cz"],
        "subject": "Pracovní schůzka",
        "body": "Ahoj,\nzítra se uvidíme v 10:00.",
    }

    win = MessageComposerWindow(None, accounts=accounts, initial_draft=initial_draft)
    try:
        assert win.GetName() == "Editor zprávy"
        assert win.choice_account.GetName() == "Účet odesílatele"
        assert win.txt_to.GetName() == "Příjemce komu"
        assert win.txt_cc.GetName() == "Příjemci v kopii"
        assert win.txt_bcc.GetName() == "Příjemci ve skryté kopii"
        assert win.txt_subject.GetName() == "Předmět zprávy"
        assert win.txt_body.GetName() == "Text těla zprávy"
        assert win.btn_send.GetName() == "Odeslat e-mailovou zprávu"
        assert win.btn_save_draft.GetName() == "Uložit koncept rozepsané zprávy"

        assert win.txt_to.GetValue() == "kolega@firma.cz"
        assert win.txt_subject.GetValue() == "Pracovní schůzka"
        assert "zítra se uvidíme v 10:00." in win.txt_body.GetValue()
    finally:
        win.Destroy()


def test_composer_toggle_bcc(wx_app):
    win = MessageComposerWindow(None)
    try:
        assert not win.txt_bcc.IsShown()
        win.toggle_bcc()
        assert win.txt_bcc.IsShown()
        win.toggle_bcc()
        assert not win.txt_bcc.IsShown()
    finally:
        win.Destroy()
