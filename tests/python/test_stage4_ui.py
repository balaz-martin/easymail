"""Automated tests for Stage 4 UI dialogs, actions, keyboard shortcuts and accessibility."""

import json
import pytest
import wx

from easymail.actions.registry import get_default_registry
from easymail.ui.contacts_dialog import ContactsDialog
from easymail.ui.event_log_dialog import EventLogDialog
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.move_dialog import MoveMessageDialog
from easymail.ui.reader_window import MessageReaderWindow
from easymail.ui.rules_dialog import MessageRulesDialog
from easymail.ui.shortcut_manager_dialog import ShortcutManagerDialog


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


class MockCoreStage4:
    def __init__(self):
        self.commands = []
        self.contacts = [
            {"id": "c-1", "display_name": "Alena Novakova", "email_address": "alena@example.cz", "is_favorite": True, "source": "manual"}
        ]
        self.rules = [
            {"id": "r-1", "name": "Faktury", "account_id": "acc-1", "order": 1, "enabled": True,
             "conditions": [{"field": "subject", "op": "contains", "value": "Faktura"}],
             "action": {"type": "move", "folder": "Finance"}}
        ]
        self.events_to_emit = []

    def list_rules(self):
        return json.dumps(self.rules)

    def list_folders(self, _account_id):
        return json.dumps([{"remote_name": "Finance", "display_name": "Finance"}])

    def execute(self, cmd_type, params_json=None):
        params = json.loads(params_json) if params_json else {}
        self.commands.append((cmd_type, params))

        if cmd_type == "message.get_body":
            msg_id = params.get("message_id", "1")
            evt = type("Evt", (), {
                "event_type": "message.body_loaded",
                "payload": json.dumps({
                    "message_id": msg_id,
                    "text_body": "Dobrý den,\nposílám slíbené podklady k projektu EasyMail.\nS pozdravem,\nPetr",
                    "attachments": [{"filename": "podklady.pdf", "size": 102400}]
                })
            })()
            self.events_to_emit.append(evt)

        return "req-stage4"

    def query(self, q_type, params_json=None):
        if q_type == "contact.list":
            return json.dumps(self.contacts)
        if q_type == "rule.list":
            return json.dumps(self.rules)
        if q_type == "security.check_link":
            return json.dumps({"is_suspicious": False, "reasons": []})
        return json.dumps([])

    def poll_events(self, max_items=50, timeout_ms=0):
        evts = list(self.events_to_emit)
        self.events_to_emit.clear()
        return evts


def test_action_registry_stage4_actions():
    reg = get_default_registry()
    for act_id in [
        "tools.contacts",
        "tools.shortcuts",
        "tools.rules",
        "msg.move",
        "msg.copy",
        "msg.delete",
        "msg.delete_permanent",
        "edit.quick_filter",
        "edit.search_messages",
    ]:
        action = reg.get(act_id)
        assert action is not None, f"Action {act_id} must be registered"
        assert action.name_cs != ""
        assert action.description_cs != ""


def test_contacts_dialog_accessible_and_lists_contacts(wx_app):
    mock_core = MockCoreStage4()
    dlg = ContactsDialog(None, core=mock_core)

    assert dlg.GetName() == "Správce kontaktů"
    assert dlg.list_ctrl.GetItemCount() == 1
    assert "Alena Novakova" in dlg.list_ctrl.GetItemText(0)

    # Filter
    dlg.txt_filter.SetValue("neexistujici")
    assert dlg.list_ctrl.GetItemCount() == 0

    dlg.txt_filter.SetValue("")
    assert dlg.list_ctrl.GetItemCount() == 1

    dlg.Destroy()


def test_move_message_dialog_lists_real_server_folders(wx_app, monkeypatch):
    monkeypatch.setattr(MoveMessageDialog, "EndModal", lambda self, code: None)
    folders = [
        {"remote_name": "INBOX", "display_name": "INBOX", "special_use": "\\Inbox"},
        {"remote_name": "Ko&AWE-", "display_name": "Koš", "special_use": "\\Trash"},
        {"remote_name": "Archiv", "display_name": "Archiv", "special_use": None},
    ]
    dlg = MoveMessageDialog(None, is_copy=False, folders=folders, source_remote_name="INBOX")
    labels = [dlg.list_folders.GetString(i) for i in range(dlg.list_folders.GetCount())]
    assert labels == ["Koš", "Archiv"], "source folder excluded, special folders first"
    dlg.list_folders.SetSelection(0)
    dlg.on_ok(None)
    assert dlg.selected_folder == "Ko&AWE-", "the remote (encoded) name is what gets used"
    dlg.Destroy()

    empty = MoveMessageDialog(None, folders=[])
    assert not empty.btn_ok.IsEnabled()
    empty.Destroy()


def test_rules_dialog_accessible(wx_app):
    mock_core = MockCoreStage4()
    dlg = MessageRulesDialog(None, core=mock_core)
    assert dlg.GetName() == "Pravidla a filtry zpráv"
    assert dlg.list_rules.GetItemCount() == 1
    dlg.Destroy()


def test_event_log_dialog_accessible(wx_app):
    dlg = EventLogDialog(None)
    try:
        assert dlg.GetName() == "Záznam diagnostických událostí"
        # No invented entries: an empty session says so.
        assert dlg.txt_log.GetValue() == "Zatím nebyly zaznamenány žádné události."
        assert not dlg.btn_copy.IsEnabled()
    finally:
        dlg.Destroy()


def test_event_log_records_state_never_content():
    from easymail.ui.event_log_dialog import EventLog

    log = EventLog(limit=2)
    log.record("outbox.failed", {"status": "FAILED_PERMANENT", "code": "SMTP_REJECTED",
                                 "subject": "Tajná nabídka", "error": "550 jan.novak@firma.cz"}, "acc:jan.novak@firma.cz")
    line = log.lines[0]
    assert "[CHYBA] outbox.failed" in line and "SMTP_REJECTED" in line
    assert "Tajná" not in line and "550" not in line, "content and server text are not recorded"
    assert "jan.novak@" not in line and "j…@firma.cz" in line, "addresses are masked"
    log.record("a", {}); log.record("b", {})
    assert len(log.lines) == 2, "bounded"


def test_shortcut_manager_dialog(wx_app):
    dlg = ShortcutManagerDialog(None)
    try:
        assert dlg.GetName() == "Správce klávesových zkratek"
        assert dlg.list_table.GetItemCount() > 0
        assert dlg.chk_safe.GetValue() is True
    finally:
        dlg.Destroy()


def test_main_window_quick_filter(wx_app):
    frame = EasyMailMainWindow(core=MockCoreStage4())
    frame.all_messages = [
        {"id": "m1", "subject": "Ahoj", "sender": "jan@seznam.cz"},
        {"id": "m2", "subject": "Faktura", "sender": "ucetni@firma.cz"},
    ]
    frame.messages = list(frame.all_messages)
    frame._populate_message_list()

    assert frame.list_messages.GetItemCount() == 2

    frame.quick_filter_by_term("Faktura")
    assert frame.list_messages.GetItemCount() == 1
    assert "ucetni@firma.cz" in frame.list_messages.GetItem(0, 1).GetText()

    frame.Destroy()


def test_main_window_loads_message_body_from_loading_state(wx_app):
    """Test message selection transitions from loading state to actual email body."""
    core = MockCoreStage4()
    win = EasyMailMainWindow(core=core)
    win.Show()

    # Emulate incoming messages from account
    account_evt = type("Evt", (), {
        "event_type": "account.created",
        "payload": json.dumps({
            "id": "acct-1",
            "email_address": "uzivatel@seznam.cz",
            "messages": [{
                "uid": 101,
                "sender": "Petr Novak <petr@example.cz>",
                "subject": "Slíbené podklady",
                "date": "10.05.2026 14:00",
                "size": 512,
                "status": "Nová"
            }]
        })
    })()
    win.handle_backend_event(account_evt)

    assert len(win.messages) == 1
    # Trigger selection
    item_evt = type("ListEvt", (), {"GetIndex": lambda *_: 0})()
    win.on_message_selected(item_evt)

    # Core executes message.get_body
    assert any(cmd[0] == "message.get_body" for cmd in core.commands)

    # Poll and process event
    win.on_poll_events(None)

    # Verify that the text control is updated with the real body text
    body_val = win.txt_preview.GetValue()
    assert "Dobrý den" in body_val
    assert "posílám slíbené podklady k projektu EasyMail" in body_val
    assert "Načítám text" not in body_val

    win.Destroy()


def test_reader_window_displays_body_and_handles_body_failed(wx_app):
    """Test standalone reader window updates body or displays localized error upon failure."""
    core = MockCoreStage4()
    msg = {
        "id": "msg-555",
        "uid": 555,
        "sender": "Info <info@firma.cz>",
        "subject": "Pozvánka na schůzku",
        "date": "11.05.2026",
    }
    reader = MessageReaderWindow(parent=None, message=msg, core=core)
    reader.Show()

    # Initial state should show loading
    assert "Načítám" in reader.txt_body.GetValue()

    # Emulate failed body retrieval event
    reader.set_body_error("Nepodařilo se stáhnout tělo zprávy ze serveru.")
    assert "Nepodařilo se stáhnout" in reader.txt_body.GetValue()
    assert "Načítám" not in reader.txt_body.GetValue()

    # Now emulate successful update
    reader.update_body_content("Ahoj, schůzka platí zítra v 10:00.", attachments=[])
    assert "Ahoj, schůzka platí" in reader.txt_body.GetValue()

    reader.Destroy()
