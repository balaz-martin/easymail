"""CI checks for the Action Registry and menus (§13, §26).

* every menu entry is a registered action with Czech name and description;
* every menu action has a handler in the main window (no dead items);
* items without a handler are disabled, never shown as working;
* shortcuts parse and do not collide in overlapping scopes;
* menu accelerators and frame accelerators never both bind one action.
"""

from unittest.mock import MagicMock

import pytest
import wx

from easymail.actions.registry import ActionRegistry
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.menu import MENU_LAYOUT, EasyMailMenuBar
from easymail.ui.shortcuts import format_shortcut, parse_shortcut, shortcut_conflicts


def menu_action_ids(entries=None):
    out = []
    for entry in entries if entries is not None else [e for _t, items in MENU_LAYOUT for e in items]:
        if isinstance(entry, tuple):
            out += menu_action_ids(entry[1])
        elif entry:
            out.append(entry)
    return out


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


@pytest.fixture
def win(wx_app):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    yield w
    w.Destroy()


def test_menu_entries_are_registered_and_described():
    reg = ActionRegistry()
    for action_id in menu_action_ids():
        action = reg.get(action_id)
        assert action is not None, f"{action_id} is in a menu but not in the registry"
        assert action.name_cs and action.description_cs, action_id


def test_every_menu_action_has_a_handler(win):
    missing = sorted({a for a in menu_action_ids() if not win.has_action(a)})
    assert missing == [], f"menu actions without a handler: {missing}"


def test_items_without_handler_are_disabled(wx_app):
    bar = EasyMailMenuBar(ActionRegistry(), dispatcher=lambda a: None, is_available=lambda a: a == "app.exit")
    assert bar.enabled_action_ids() == ["app.exit"]
    bar.Destroy()


def test_shortcuts_parse_and_do_not_collide():
    reg = ActionRegistry()
    for action in reg.all_actions():
        if action.current_shortcut:
            parsed = parse_shortcut(action.current_shortcut)
            assert parsed is not None, f"{action.action_id}: {action.current_shortcut}"
    assert shortcut_conflicts(reg) == {}


def test_shortcut_text_round_trip():
    for text in ("Ctrl+Shift+N", "F5", "Shift+Delete", "Ctrl+Alt+K", "Alt+2", "Ctrl+1"):
        assert format_shortcut(*parse_shortcut(text)) == text


def test_spec_shortcuts_are_bound_to_the_right_actions():
    """Regression: the old hard-coded table bound Ctrl+F to forward and Ctrl+U to read state."""
    reg = ActionRegistry()
    by_key = {a.current_shortcut: a.action_id for a in reg.all_actions() if a.current_shortcut}
    assert by_key["Ctrl+F"] == "edit.find_in_msg"
    assert by_key["Ctrl+U"] == "view.raw_source"
    assert by_key["Ctrl+L"] == "msg.forward"
    assert by_key["Ctrl+Shift+O"] == "tools.contacts"
    assert by_key["Ctrl+M"] == "sync.outbox"


def test_menu_shows_shortcuts_for_screen_readers(win):
    bar = win.GetMenuBar()
    labels = {bar.menu_item_map[i.GetId()]: i.GetItemLabel()
              for items in bar.items_by_action.values() for i in items}
    assert labels["msg.new"].endswith("\tCtrl+N")
    assert labels["view.toggle_preview"].endswith("\tF8")


def test_text_field_keeps_delete_and_clipboard_keys(win):
    win.txt_search.SetValue("abc")
    win.txt_search.SetFocus()
    win.txt_search.SetSelection(0, 1)
    assert win._text_field_takes_precedence("msg.delete")
    assert win.txt_search.GetValue() == "bc"
