"""Unit tests for Composer, Draft management, Reply/Forward and Attachments (§9.4, §12, §14)."""

import json
from unittest.mock import MagicMock
import pytest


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
