"""Automated tests for Stage 4 UI dialogs, actions, keyboard shortcuts and accessibility."""

import json
from unittest.mock import MagicMock
import pytest
import wx

from easymail.actions.registry import get_default_registry, ActionScope
from easymail.ui.contacts_dialog import ContactsDialog
from easymail.ui.event_log_dialog import EventLogDialog
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.move_dialog import MoveMessageDialog
from easymail.ui.rules_dialog import MessageRulesDialog
from easymail.ui.shortcut_manager_dialog import ShortcutManagerDialog


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    if app is None:
        app = wx.App()
    yield app


class MockCoreStage4:
    def __init__(self):
        self.commands = []
        self.contacts = [
            {"id": "c-1", "display_name": "Alena Novakova", "email_address": "alena@example.cz", "is_favorite": True, "source": "manual"}
        ]
        self.rules = [
            {"id": "r-1", "conditions": "subject contains Faktura", "actions": "move to Finance", "execution_order": 1, "is_enabled": True}
        ]

    def execute(self, cmd_type, params_json=None):
        params = json.loads(params_json) if params_json else {}
        self.commands.append((cmd_type, params))
        return "req-stage4"

    def query(self, q_type, params_json=None):
        if q_type == "contact.list":
            return json.dumps(self.contacts)
        if q_type == "rule.list":
            return json.dumps(self.rules)
        return json.dumps([])

    def poll_events(self, max_items=50, timeout_ms=0):
        return []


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


def test_move_message_dialog_selection(wx_app):
    dlg = MoveMessageDialog(None, is_copy=False)
    assert dlg.list_folders.GetCount() > 0
    dlg.list_folders.SetSelection(1)
    dlg.on_ok(None)
    assert dlg.selected_folder is not None
    dlg.Destroy()


def test_rules_dialog_accessible(wx_app):
    mock_core = MockCoreStage4()
    dlg = MessageRulesDialog(None, core=mock_core)
    assert dlg.GetName() == "Pravidla a filtry zpráv"
    assert dlg.list_rules.GetItemCount() == 1
    dlg.Destroy()


def test_event_log_dialog_accessible(wx_app):
    dlg = EventLogDialog(None)
    assert dlg.GetName() == "Záznam diagnostických událostí"
    assert "SQLCipher" in dlg.txt_log.GetValue()
    dlg.Destroy()


def test_shortcut_manager_dialog(wx_app):
    dlg = ShortcutManagerDialog(None)
    assert dlg.GetName() == "Správce klávesových zkratek"
    assert dlg.list_table.GetItemCount() > 0
    assert dlg.chk_safe_mode.GetValue() is True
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
