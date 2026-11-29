"""Unit tests for the Action Registry and shortcut validation (specification section 13)."""

import pytest
from easymail.actions.registry import (
    Action,
    ActionRegistry,
    ActionScope,
    create_default_actions,
    get_default_registry,
)


def test_default_registry_has_required_actions():
    registry = get_default_registry()
    required = [
        "msg.new",
        "folder.new",
        "sync.all",
        "sync.outbox",
        "file.open_eml",
        "file.save_as",
        "file.print",
        "edit.search_messages",
        "edit.find_in_msg",
        "edit.find_next",
        "edit.quick_filter",
        "view.focus_folders",
        "view.focus_messages",
        "view.focus_preview",
        "view.toggle_preview",
        "view.sort_date",
        "view.toggle_threads",
        "msg.mark_read",
        "msg.delete",
        "msg.delete_permanent",
        "msg.move",
        "msg.copy",
        "msg.reply",
        "msg.reply_all",
        "msg.forward",
        "composer.send",
        "composer.attach",
        "composer.toggle_bcc",
        "tools.contacts",
        "tools.shortcuts",
        "tools.settings",
        "help.shortcuts",
        "help.about",
        "app.exit",
    ]
    for action_id in required:
        act = registry.get(action_id)
        assert act is not None, f"Action '{action_id}' must be in the registry"
        assert act.name_cs, f"Action '{action_id}' must have a Czech name"


def test_single_letter_shortcuts_disabled_by_default():
    registry = get_default_registry()
    from easymail.actions.registry import ActionScope as Scope

    fresh = type(registry)()
    letters = {a.action_id: a.single_letter for a in fresh.all_actions() if a.single_letter}
    assert letters == {
        "view.toggle_threads": "G", "msg.mark_read": "M", "msg.toggle_star": "S", "msg.mark_spam": "J",
    }
    assert all(not fresh.get(a).single_letter_enabled for a in letters), "disabled by default (§13, §28)"
    assert fresh.get("view.toggle_threads").default_shortcut is None, "G is only a single-letter alternative"
    assert fresh.single_letter_action("G", Scope.MESSAGE_LIST) is None
    fresh.get("view.toggle_threads").single_letter_enabled = True
    assert fresh.single_letter_action("G", Scope.MESSAGE_LIST) is None, "safe mode still on"
    fresh.safe_single_letter = False
    assert fresh.single_letter_action("g", Scope.MESSAGE_LIST) == "view.toggle_threads"


def test_no_duplicate_action_ids():
    actions = create_default_actions()
    seen = set()
    for act in actions:
        assert act.action_id not in seen, f"Duplicate action ID: {act.action_id}"
        seen.add(act.action_id)


def test_registry_rejects_duplicate_action_id():
    a1 = Action("test.act", "A1", "", ActionScope.GLOBAL)
    a2 = Action("test.act", "A2", "", ActionScope.GLOBAL)
    with pytest.raises(ValueError, match="Duplicate action_id"):
        ActionRegistry([a1, a2])


def test_registry_rejects_shortcut_collision_in_same_scope():
    a1 = Action("test.1", "A1", "", ActionScope.GLOBAL, default_shortcut="Ctrl+X")
    a2 = Action("test.2", "A2", "", ActionScope.GLOBAL, default_shortcut="Ctrl+X")
    with pytest.raises(ValueError, match="Shortcut collision"):
        ActionRegistry([a1, a2])


def test_registry_rejects_shortcut_collision_with_global_scope():
    a1 = Action("test.1", "A1", "", ActionScope.GLOBAL, default_shortcut="Ctrl+X")
    a2 = Action("test.2", "A2", "", ActionScope.READER, default_shortcut="Ctrl+X")
    with pytest.raises(ValueError, match="Shortcut collision"):
        ActionRegistry([a1, a2])


def test_registry_allows_same_shortcut_in_non_overlapping_scopes():
    a1 = Action("test.1", "A1", "", ActionScope.READER, default_shortcut="Ctrl+X")
    a2 = Action("test.2", "A2", "", ActionScope.FOLDER, default_shortcut="Ctrl+X")
    # Must not raise because READER and FOLDER scopes do not overlap
    registry = ActionRegistry([a1, a2])
    assert registry.get("test.1") is not None
    assert registry.get("test.2") is not None


def test_core_shortcuts_match_specification_table():
    # The specification's table is the Windows one; Linux differs only where
    # ADR 0015 says so (test_linux_conventions.py).
    registry = ActionRegistry(platform="win32")
    mapping = {
        "msg.new": "Ctrl+N",
        "folder.new": "Ctrl+Shift+N",
        "sync.all": "F5",
        "sync.outbox": "Ctrl+M",
        "file.open_eml": "Ctrl+O",
        "file.save_as": "Ctrl+Shift+S",
        "file.print": "Ctrl+P",
        "edit.search_messages": "Ctrl+Shift+F",
        "edit.find_in_msg": "Ctrl+F",
        "edit.find_next": "F3",
        "edit.quick_filter": "Ctrl+K",
        "view.focus_folders": "Ctrl+1",
        "view.focus_messages": "Ctrl+2",
        "view.focus_preview": "Ctrl+3",
        "view.toggle_preview": "F8",
        "view.sort_date": "F12",
        "msg.mark_read": "Ctrl+Q",
        "msg.delete": "Delete",
        "msg.delete_permanent": "Shift+Delete",
        "msg.move": "Ctrl+Shift+V",
        "msg.copy": "Ctrl+Shift+Y",
        "msg.reply": "Ctrl+R",
        "msg.reply_all": "Ctrl+Shift+R",
        "msg.forward": "Ctrl+L",
        "composer.send": "Ctrl+Enter",
        "composer.save_draft": "Ctrl+S",
        "composer.attach": "Ctrl+Shift+A",
        "composer.toggle_bcc": "Ctrl+Shift+B",
        "tools.contacts": "Ctrl+Shift+O",
        "tools.shortcuts": "Ctrl+Alt+K",
        "tools.settings": "Ctrl+,",
        "help.shortcuts": "F1",
    }
    for action_id, expected_shortcut in mapping.items():
        act = registry.get(action_id)
        assert act is not None, f"Missing action {action_id}"
        assert act.default_shortcut == expected_shortcut, (
            f"Action {action_id} shortcut mismatch: got {act.default_shortcut}, expected {expected_shortcut}"
        )
