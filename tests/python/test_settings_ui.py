"""Persistent settings, shortcut manager and signatures (§12, §16, §27.3, §27.4, §28)."""

import json
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.main_window as main_window
from easymail.actions.registry import ActionRegistry, ActionScope
from easymail.settings import SETTINGS, Settings, apply_keybindings, keybinding_rows
from easymail.ui.composer_window import MessageComposerWindow
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.settings_dialog import SettingsDialog
from easymail.ui.shortcut_manager_dialog import KeyCaptureDialog, ShortcutManagerDialog

ACCT_A = {"id": "acc:a@x.cz", "email_address": "a@x.cz", "display_name": "A"}
ACCT_B = {"id": "acc:b@x.cz", "email_address": "b@x.cz", "display_name": "B"}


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


class StoreCore:
    """Settings/keybindings storage like the core's (JSON in, JSON out)."""

    def __init__(self, settings="{}", keys="[]"):
        self.settings_json, self.keys_json = settings, keys
        self.poll_events = MagicMock(return_value=[])
        self.list_messages = MagicMock(return_value="[]")

    def query(self, *_a, **_k):
        return "[]"

    def execute(self, *_a, **_k):
        return "req"

    def get_settings(self):
        return self.settings_json

    def save_settings(self, text):
        assert json.loads(text)["schema_version"] == 1
        self.settings_json = text

    def get_keybindings(self):
        return self.keys_json

    def save_keybindings(self, text):
        self.keys_json = text

    def list_folders(self, _a):
        return "[]"

    def is_offline(self):
        return False


# --- schema ----------------------------------------------------------------------

def test_every_setting_has_description_default_and_category():
    from easymail.settings import CATEGORIES

    cats = {c for c, _label in CATEGORIES}
    assert {"general", "display", "appearance", "accessibility", "sync", "security", "composer", "storage"} <= cats
    for s in SETTINGS:
        assert s.label and s.description and s.category in cats, s.key


def test_locked_settings_cannot_be_changed_and_unknown_keys_survive():
    st = Settings({"security.block_remote_content": False, "general.confirm_permanent_delete": False,
                   "composer.send_delay": 99, "future.option": "x"})
    assert st.get("security.block_remote_content") is True
    assert st.get("general.confirm_permanent_delete") is True
    assert st.get("composer.send_delay") == 30, "clamped to 0–30 s (§7.2)"
    assert json.loads(st.to_json())["future.option"] == "x"


def test_defaults_follow_section_28():
    st = Settings()
    assert st.get("composer.send_delay") == 5
    assert st.get("composer.autosave_seconds") == 30
    assert st.get("sync.prefetch_bodies") is False
    assert st.get("accessibility.safe_single_letter") is True


# --- settings dialog and main window -----------------------------------------------

def test_settings_dialog_collects_and_confirms_sensitive_changes(wx_app, monkeypatch):
    dlg = SettingsDialog(None, settings=Settings(), accounts=[ACCT_A])
    try:
        dlg.controls["composer.send_delay"].SetValue(12)
        dlg.controls["security.confirm_suspicious_links"].SetValue(False)
        assert not dlg.controls["security.block_remote_content"].IsEnabled()
        monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.NO)
        monkeypatch.setattr(dlg, "EndModal", lambda code: None)
        dlg.on_save(None)
        assert dlg.result is None, "declined confirmation: nothing saved"
        monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.YES)
        dlg.on_save(None)
        assert dlg.result.get("composer.send_delay") == 12
        assert dlg.result.get("security.confirm_suspicious_links") is False
    finally:
        dlg.Destroy()


def test_main_window_loads_saves_and_applies_settings(wx_app, monkeypatch):
    core = StoreCore(settings=json.dumps({"schema_version": 1, "display.compact_braille": True,
                                          "sync.interval_minutes": 0}))
    w = EasyMailMainWindow(core=core)
    try:
        assert w._compact_braille and w.list_messages.compact
        assert not w._sync_timer.IsRunning()

        class Dlg:
            def __init__(self, parent, settings=None, accounts=None, core=None):
                self.result = Settings(dict(settings.values, **{"sync.interval_minutes": 30,
                                                                 "display.compact_braille": False}))

            def ShowModal(self):
                return wx.ID_OK

            def Destroy(self):
                pass

        monkeypatch.setattr(main_window, "SettingsDialog", Dlg)
        w.show_settings_dialog()
        assert json.loads(core.settings_json)["sync.interval_minutes"] == 30
        assert w._sync_timer.IsRunning() and w._sync_timer.GetInterval() == 30 * 60_000
        assert not w._compact_braille
        assert "Nastavení uloženo." in w.GetStatusBar().GetStatusText(0)
    finally:
        w.Destroy()


def test_composer_uses_send_delay_autosave_and_default_account(wx_app):
    st = Settings({"composer.send_delay": 0, "composer.autosave_seconds": 45,
                   "composer.default_account": ACCT_B["id"], "composer.attachment_reminder": False})
    c = MessageComposerWindow(None, accounts=[ACCT_A, ACCT_B], settings=st)
    try:
        assert c.send_delay_seconds == 0
        assert c.get_selected_account()["id"] == ACCT_B["id"]
        c.txt_subject.SetValue("x")
        assert c.autosave_timer.GetInterval() == 45_000
        assert c.attachment_reminder is False
    finally:
        c.Destroy()


def test_signature_is_inserted_swapped_and_never_duplicated(wx_app):
    st = Settings({"composer.signatures": {ACCT_A["id"]: "Jan A", ACCT_B["id"]: "Jan B"}})
    c = MessageComposerWindow(None, accounts=[ACCT_A, ACCT_B], settings=st)
    try:
        assert c.txt_body.GetValue().endswith("-- \nJan A")
        for index in (1, 0, 1):
            c.choice_account.SetSelection(index)
            c._on_account_changed(wx.CommandEvent())
        body = c.txt_body.GetValue()
        assert body.count("-- \n") == 1 and body.endswith("-- \nJan B")
    finally:
        c.Destroy()

    reply = MessageComposerWindow(None, accounts=[ACCT_A], settings=st,
                                  initial_draft={"to": ["e@x.cz"], "body": "\n\n> původní text"})
    try:
        body = reply.txt_body.GetValue()
        assert body.index("-- \nJan A") < body.index("> původní text"), "above the quote"
        assert not reply.is_dirty
    finally:
        reply.Destroy()

    reopened = MessageComposerWindow(None, accounts=[ACCT_A], settings=st,
                                     initial_draft={"id": "d-1", "body": "text\n\n-- \nJan A"})
    try:
        assert reopened.txt_body.GetValue().count("-- \n") == 1
    finally:
        reopened.Destroy()


# --- shortcut manager ---------------------------------------------------------------

def test_shortcut_manager_edits_a_working_copy(wx_app):
    reg = ActionRegistry()
    dlg = ShortcutManagerDialog(None, registry=reg)
    try:
        assert dlg.assign("msg.new", "Ctrl+Shift+J")
        assert reg.get("msg.new").current_shortcut == "Ctrl+N", "nothing changes before Save"
    finally:
        dlg.Destroy()
    assert reg.get("msg.new").current_shortcut == "Ctrl+N", "Cancel discards"


def test_shortcut_conflicts_need_confirmation_and_reserved_keys_are_refused(wx_app):
    reg = ActionRegistry()
    dlg = ShortcutManagerDialog(None, registry=reg)
    try:
        assert not dlg.assign("msg.new", "Ctrl+M", confirm=lambda text: False)
        assert dlg.work["sync.outbox"].shortcut == "Ctrl+M"
        assert dlg.assign("msg.new", "Ctrl+M", confirm=lambda text: "Odeslat zprávy" in text)
        assert dlg.work["sync.outbox"].shortcut is None and dlg.work["msg.new"].shortcut == "Ctrl+M"
        for key in ("Tab", "Shift+Tab", "Escape", "Alt+F4"):
            assert not dlg.assign("msg.new", key)
        # Different, non-global scopes do not conflict: Ctrl+R in READER vs a MESSAGE_LIST action.
        assert dlg.conflicts_for("msg.mark_read", "Ctrl+R") == []
        dlg.chk_safe.SetValue(False)
        dlg.work["msg.toggle_star"].letter_enabled = True
        dlg.apply_to_registry()
        assert reg.get("msg.new").current_shortcut == "Ctrl+M"
        assert reg.single_letter_action("S", ActionScope.MESSAGE_LIST) == "msg.toggle_star"
    finally:
        dlg.Destroy()


def test_key_capture_rejects_reserved_and_names_the_capture(wx_app):
    dlg = KeyCaptureDialog(None, "Nová zpráva")
    try:
        dlg.accept("Tab")
        assert dlg.captured is None and "vyhrazená" in dlg.lbl.GetLabel()
        dlg.accept("Ctrl+Shift+J")
        assert dlg.captured == "Ctrl+Shift+J" and dlg.btn_use.GetLabel() == "Použít Ctrl+Shift+J"
    finally:
        dlg.Destroy()


def test_keybindings_persist_and_menus_rebuild(wx_app, monkeypatch):
    core = StoreCore()
    reg = ActionRegistry()
    w = EasyMailMainWindow(core=core, registry=reg)
    try:
        class Mgr:
            def __init__(self, parent, registry=None, safe_single_letter=True):
                self.saved = True
                registry.get("msg.new").current_shortcut = "Ctrl+Shift+J"

            def ShowModal(self):
                return wx.ID_OK

            def Destroy(self):
                pass

        monkeypatch.setattr(main_window, "ShortcutManagerDialog", Mgr)
        w.show_shortcuts_manager()
        rows = json.loads(core.keys_json)
        assert {"action_id": "msg.new", "key_combination": "Ctrl+Shift+J"}.items() <= next(
            r for r in rows if r["action_id"] == "msg.new").items()
        label = w.GetMenuBar().items_by_action["msg.new"][0].GetItemLabel()
        assert label.endswith("\tCtrl+Shift+J"), "menus rebuilt without restart"
    finally:
        w.registry.get("msg.new").current_shortcut = "Ctrl+N"
        w.Destroy()

    fresh = ActionRegistry()
    apply_keybindings(fresh, json.loads(core.keys_json))
    assert fresh.get("msg.new").current_shortcut == "Ctrl+Shift+J"
    assert keybinding_rows(ActionRegistry()) == [], "defaults store nothing"
