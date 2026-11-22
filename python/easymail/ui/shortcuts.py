"""Keyboard shortcut parsing and accelerator tables from the Action Registry (§13).

Shortcuts are stored as text (``Ctrl+Shift+N``, ``F5``, ``Delete``, ``Ctrl+,``).
Menus show them after a tab so assistive technology announces them; actions
that are not in a menu get frame accelerators built here. Nothing is hard-coded
outside the registry.
"""

from typing import Callable, Dict, Iterable, List, Optional, Tuple

import wx

from easymail.actions.registry import ActionRegistry, ActionScope

_NAMED_KEYS = {
    "DELETE": wx.WXK_DELETE,
    "DEL": wx.WXK_DELETE,
    "ENTER": wx.WXK_RETURN,
    "RETURN": wx.WXK_RETURN,
    "ESC": wx.WXK_ESCAPE,
    "ESCAPE": wx.WXK_ESCAPE,
    "TAB": wx.WXK_TAB,
    "SPACE": wx.WXK_SPACE,
    "HOME": wx.WXK_HOME,
    "END": wx.WXK_END,
    "PAGEUP": wx.WXK_PAGEUP,
    "PAGEDOWN": wx.WXK_PAGEDOWN,
    "INSERT": wx.WXK_INSERT,
    "BACKSPACE": wx.WXK_BACK,
}
_MODIFIERS = {"CTRL": wx.ACCEL_CTRL, "ALT": wx.ACCEL_ALT, "SHIFT": wx.ACCEL_SHIFT}

# Never assignable (§27.3): focus movement, closing and keys used by screen readers.
RESERVED_SHORTCUTS = {"Tab", "Shift+Tab", "Escape", "Esc", "Alt+F4", "Insert", "Ctrl+Alt+Delete"}


def parse_shortcut(text: Optional[str]) -> Optional[Tuple[int, int]]:
    """``"Ctrl+Shift+N"`` → ``(wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("N"))``; None if invalid."""
    if not text or not text.strip():
        return None
    parts = [p.strip() for p in text.replace(" ", "").split("+")]
    # "Ctrl++" style: an empty last part means the key itself is "+".
    if text.endswith("++"):
        parts = parts[:-2] + ["+"]
    *mods, key = parts
    flags = 0
    for m in mods:
        flag = _MODIFIERS.get(m.upper())
        if flag is None:
            return None
        flags |= flag
    upper = key.upper()
    if upper in _NAMED_KEYS:
        return flags or wx.ACCEL_NORMAL, _NAMED_KEYS[upper]
    if len(upper) >= 2 and upper[0] == "F" and upper[1:].isdigit() and 1 <= int(upper[1:]) <= 24:
        return flags or wx.ACCEL_NORMAL, wx.WXK_F1 + int(upper[1:]) - 1
    if len(key) == 1:
        return flags or wx.ACCEL_NORMAL, ord(key.upper())
    return None


def format_shortcut(flags: int, keycode: int) -> Optional[str]:
    """Inverse of :func:`parse_shortcut` for captured key presses."""
    names = []
    if flags & wx.ACCEL_CTRL:
        names.append("Ctrl")
    if flags & wx.ACCEL_ALT:
        names.append("Alt")
    if flags & wx.ACCEL_SHIFT:
        names.append("Shift")
    if wx.WXK_F1 <= keycode <= wx.WXK_F24:
        key = f"F{keycode - wx.WXK_F1 + 1}"
    else:
        reverse = {v: k.capitalize() for k, v in _NAMED_KEYS.items() if k not in ("DEL", "RETURN", "ESC")}
        if keycode in reverse:
            key = {"Pageup": "PageUp", "Pagedown": "PageDown"}.get(reverse[keycode], reverse[keycode])
        elif 32 < keycode < 127:
            key = chr(keycode).upper()
        else:
            return None
    names.append(key)
    return "+".join(names)


def is_single_letter(shortcut: Optional[str]) -> bool:
    return bool(shortcut) and len(shortcut.strip()) == 1 and shortcut.strip().isalpha()


def accelerator_entries(
    registry: ActionRegistry,
    action_ids: Iterable[str],
    bind: Callable[[str], int],
) -> List[wx.AcceleratorEntry]:
    """Accelerators for the given actions; `bind(action_id)` returns a command id.

    Disabled actions, composer actions and single-letter shortcuts are skipped
    (single letters are handled only by their own control when enabled, §11.1).
    """
    entries: List[wx.AcceleratorEntry] = []
    for action_id in action_ids:
        action = registry.get(action_id)
        if not action or not action.is_enabled or action.scope == ActionScope.COMPOSER:
            continue
        if is_single_letter(action.current_shortcut):
            continue
        parsed = parse_shortcut(action.current_shortcut)
        if parsed:
            entries.append(wx.AcceleratorEntry(parsed[0], parsed[1], bind(action_id)))
    return entries


def shortcut_conflicts(registry: ActionRegistry) -> Dict[str, List[str]]:
    """Shortcut → action ids that share it in overlapping scopes (§13 CI check)."""
    by_key: Dict[str, List[str]] = {}
    for action in registry.all_actions():
        if action.is_enabled and action.current_shortcut:
            by_key.setdefault(action.current_shortcut.lower(), []).append(action.action_id)
    conflicts = {}
    for key, ids in by_key.items():
        scopes = {registry.get(i).scope for i in ids}
        # GLOBAL overlaps everything; two different non-global scopes do not.
        if len(ids) > 1 and (ActionScope.GLOBAL in scopes or len(scopes) < len(ids)):
            conflicts[key] = ids
    return conflicts
