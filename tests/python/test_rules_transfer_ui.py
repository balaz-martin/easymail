"""Rules, import/export and contacts in the UI (§14, §15, §26.5)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.import_export_dialog as ie
from easymail.ui.contacts_dialog import ContactsDialog
from easymail.ui.import_export_dialog import ImportExportDialog
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.rules_dialog import MessageRulesDialog, RuleEditDialog, describe_action, describe_conditions

ACCT = {"id": "acc:jan@seznam.cz", "email_address": "jan@seznam.cz", "display_name": "Jan"}
FOLDERS = [{"remote_name": "INBOX", "special_use": "\\Inbox"}, {"remote_name": "Finance", "display_name": "Finance"}]


class InlineThread:
    def __init__(self, target=None, args=(), daemon=None, **_):
        self._target, self._args = target, args

    def start(self):
        self._target(*self._args)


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
def inline(monkeypatch):
    monkeypatch.setattr(ie.threading, "Thread", InlineThread)
    monkeypatch.setattr(wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))


class RuleCore:
    def __init__(self):
        self.rules = []
        self.applied = []

    def list_rules(self):
        return json.dumps(self.rules)

    def save_rule(self, text):
        rule = json.loads(text)
        if not rule["id"]:
            rule["id"] = f"r{len(self.rules) + 1}"
        self.rules = [r for r in self.rules if r["id"] != rule["id"]] + [rule]
        return rule["id"]

    def delete_rule(self, rid):
        self.rules = [r for r in self.rules if r["id"] != rid]
        return True

    def list_folders(self, _a):
        return json.dumps(FOLDERS)

    def apply_rules_now(self, account_id):
        self.applied.append(account_id)
        return 3


# --- rules -----------------------------------------------------------------------

class FakePanic(BaseException):
    """Stands for pyo3's PanicException (a BaseException, not an Exception)."""


def test_rules_dialog_survives_a_core_panic_and_rules_of_unknown_shape(wx_app):
    class Broken(RuleCore):
        def list_rules(self):
            raise FakePanic("called `Option::unwrap()` on a `None` value")

    dlg = MessageRulesDialog(None, core=Broken(), accounts=[ACCT])
    try:
        assert dlg.list_rules.GetItemCount() == 0
        assert "Pravidla se nepodařilo načíst (FakePanic)" in dlg.lbl_status.GetLabel()
    finally:
        dlg.Destroy()

    odd = RuleCore()
    odd.rules = [{"id": "r1", "name": "Ze starší verze", "account_id": "acc:jiny", "enabled": True, "order": 1,
                  "conditions": [{"field": "sender", "op": "regex", "value": "x"}, "nesmysl"],
                  "action": {"type": "forward", "to": "x@y.cz"}}]
    dlg = MessageRulesDialog(None, core=odd, accounts=[ACCT])
    try:
        assert dlg.list_rules.GetItemCount() == 1
        editor = RuleEditDialog(dlg, [ACCT], dlg.folders_of, rule=odd.rules[0])
        try:
            assert editor.choice_field.GetSelection() == 0 and editor.choice_action.GetSelection() == 0
        finally:
            editor.Destroy()
        empty = RuleEditDialog(dlg, [], dlg.folders_of)
        try:
            assert empty.collect() is None
        finally:
            empty.Destroy()
    finally:
        dlg.Destroy()


def test_rule_editor_builds_structured_rules_and_validates(wx_app):
    dlg = RuleEditDialog(None, [ACCT], lambda a: FOLDERS)
    try:
        assert [dlg.choice_folder.GetString(i) for i in range(dlg.choice_folder.GetCount())] == ["Finance"], "INBOX is not a target"
        assert dlg.collect() is None and "hodnotu" in dlg.lbl_error.GetLabel()
        dlg.txt_value.SetValue("faktura")
        dlg.choice_field.SetSelection(2)
        dlg.choice_action.SetSelection(2)
        rule = dlg.collect()
        assert rule["conditions"] == [{"field": "subject", "op": "contains", "value": "faktura"}]
        assert rule["action"] == {"type": "move", "folder": "Finance"}
        assert rule["account_id"] == ACCT["id"]
        assert describe_conditions(rule) == "Předmět obsahuje „faktura“"
        assert describe_action(rule, {"Finance": "Finance"}) == "Přesunout do složky Finance"
    finally:
        dlg.Destroy()


def test_rules_dialog_saves_orders_toggles_and_deletes(wx_app, monkeypatch):
    core = RuleCore()
    dlg = MessageRulesDialog(None, core=core, accounts=[ACCT])
    try:
        for value in ("banka", "faktura"):
            class Edit:
                def __init__(self, *a, rule=None, **k):
                    self.result = {"id": "", "name": value, "account_id": ACCT["id"], "enabled": True, "order": 0,
                                   "conditions": [{"field": "from", "op": "contains", "value": value}],
                                   "action": {"type": "star"}}

                def ShowModal(self):
                    return wx.ID_OK

                def Destroy(self):
                    pass

            monkeypatch.setattr("easymail.ui.rules_dialog.RuleEditDialog", Edit)
            dlg.on_add_rule(None)
        assert [r["name"] for r in dlg.rules] == ["banka", "faktura"]
        dlg.list_rules.Select(1)
        dlg.move_rule(-1)
        assert [(r["name"], r["order"]) for r in sorted(core.rules, key=lambda r: r["order"])] == [("faktura", 1), ("banka", 2)]
        dlg.list_rules.Select(0)
        dlg.on_toggle_rule(None)
        assert next(r for r in core.rules if r["name"] == "faktura")["enabled"] is False
        assert dlg.list_rules.GetItemText(0, 4) == "Zakázáno"
        monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.YES)
        dlg.on_delete_rule(None)
        assert [r["name"] for r in core.rules] == ["banka"]
        started = []

        def run_inline(work, done):
            started.append(dlg.lbl_status.GetLabel())
            done(work(), None)

        dlg._in_background = run_inline
        dlg.on_apply_now(None)
        assert started and "Porovnávám" in started[0], "progress is announced while it runs"
        assert core.applied == [ACCT["id"]] and "3 zpráv" in dlg.lbl_status.GetLabel()
        assert dlg.btn_apply.IsEnabled()
    finally:
        dlg.Destroy()


def test_rule_results_update_the_list_only_on_success(wx_app, monkeypatch):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.list_folders.return_value = "[]"
    w = EasyMailMainWindow(core=core)
    try:
        w._trigger_background_list_messages = lambda force=False: None
        w.show_folder_view("inbox")
        w._merge_incoming_messages([{"id": "acc:j:INBOX:1", "uid": 1, "subject": "Faktura", "sender": "b", "date": ""},
                                    {"id": "acc:j:INBOX:2", "uid": 2, "subject": "Jiná", "sender": "c", "date": ""}])
        ev = lambda **p: w.handle_backend_event(SimpleNamespace(event_type="rule.applied", request_id=None,
                                                                account_id=None, payload=json.dumps(p)))
        ev(message_id="acc:j:INBOX:1", action="move", ok=False, code="IMAP_CONFLICT")
        assert len(w.messages) == 2 and "nepodařilo" in w.GetStatusBar().GetStatusText(0)
        ev(message_id="acc:j:INBOX:2", action="mark_read", ok=True)
        assert next(m for m in w.messages if m["uid"] == 2)["status"] == "Přečteno"
        ev(message_id="acc:j:INBOX:1", action="move", ok=True)
        assert [m["uid"] for m in w.messages] == [2]
    finally:
        w.Destroy()


# --- import / export ---------------------------------------------------------------

class FileDlg:
    path = "C:/tmp/x"

    def __init__(self, *a, **k):
        pass

    def ShowModal(self):
        return wx.ID_OK

    def GetPath(self):
        return FileDlg.path

    def Destroy(self):
        pass


def dialog(core, **kw):
    return ImportExportDialog(None, core=core, accounts=[ACCT], **kw)


def test_export_warns_and_shows_default_folder(wx_app):
    d = dialog(MagicMock())
    try:
        assert "nejsou šifrované" in d.lbl_warning.GetLabel()
        assert d.lbl_dir.GetLabel().startswith("Výchozí složka pro export: ")
        assert d.radio_box.GetCount() == 7
    finally:
        d.Destroy()


def test_eml_and_mbox_export_use_server_copies(wx_app, inline, monkeypatch):
    core = MagicMock()
    core.export_mbox.return_value = json.dumps({"exported": 1, "failed_ids": ["b"]})
    monkeypatch.setattr(wx, "FileDialog", FileDlg)
    msg = {"id": "a", "subject": "Faktura"}
    d = dialog(core, current_message=msg, current_messages=[msg, {"id": "b"}, {"id": "draft:1", "draft": {}}])
    try:
        d._eml_export()
        core.save_message_source.assert_called_once_with("a", "C:/tmp/x")
        d._mbox_export()
        core.export_mbox.assert_called_once_with(["a", "b"], "C:/tmp/x"), "drafts are not exported"
        assert "exportováno 1 zpráv" in d.lbl_status.GetLabel() and "Přeskočeno 1" in d.lbl_status.GetLabel()
    finally:
        d.Destroy()


def test_mbox_import_analyses_first_and_needs_confirmation(wx_app, inline, monkeypatch):
    core = MagicMock()
    core.list_folders.return_value = json.dumps(FOLDERS)
    core.analyze_mbox.return_value = json.dumps({"messages": 4, "malformed": 1, "oversized": 0, "total_bytes": 9})
    core.import_mbox.return_value = json.dumps({"imported": 4, "failed": 0, "aborted": None, "malformed": 1, "oversized": 0})
    monkeypatch.setattr(wx, "FileDialog", FileDlg)

    class Choice:
        def __init__(self, *a, **k):
            pass

        def ShowModal(self):
            return wx.ID_OK

        def GetSelection(self):
            return 0

        def Destroy(self):
            pass

    class Target:
        def __init__(self, *a, **k):
            self.selected_folder, self.selected_label = "Finance", "Finance"

        def SetTitle(self, _t):
            pass

        ShowModal = Choice.ShowModal
        Destroy = Choice.Destroy

    monkeypatch.setattr(wx, "SingleChoiceDialog", Choice)
    monkeypatch.setattr(ie, "MoveMessageDialog", Target)
    asked = []
    monkeypatch.setattr(wx, "MessageBox", lambda text, *a, **k: asked.append(text) or wx.NO)
    d = dialog(core)
    try:
        d._mbox_import()
        core.analyze_mbox.assert_called_once_with("C:/tmp/x", "mboxrd")
        assert "4 zpráv" in asked[-1] and "1 chybných" in asked[-1] and "Finance" in asked[-1]
        core.import_mbox.assert_not_called()
        monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.YES)
        d._mbox_import()
        core.import_mbox.assert_called_once_with("C:/tmp/x", "mboxrd", ACCT["id"], "Finance")
        assert "Importováno 4 zpráv" in d.lbl_status.GetLabel()
    finally:
        d.Destroy()


def test_vcf_import_previews_and_never_overwrites_without_consent(wx_app, inline, monkeypatch):
    core = MagicMock()
    core.analyze_vcf.return_value = json.dumps({"invalid": 1, "contacts": [
        {"name": "Nová", "email": "n@x.cz", "status": "new"},
        {"name": "Jiné jméno", "email": "e@x.cz", "status": "changed"},
        {"name": "Stejná", "email": "s@x.cz", "status": "duplicate"}]})
    core.import_vcf.return_value = json.dumps({"added": 1, "updated": 0, "skipped": 2})
    monkeypatch.setattr(wx, "FileDialog", FileDlg)
    answers = iter([wx.YES, wx.NO])  # import new ones; keep existing data
    texts = []
    monkeypatch.setattr(wx, "MessageBox", lambda text, *a, **k: texts.append(text) or next(answers))
    d = dialog(core)
    try:
        d._vcf_import()
        assert "Nové kontakty: 1" in texts[0] and "Změněné existující: 1" in texts[0] and "Neplatné záznamy: 1" in texts[0]
        core.import_vcf.assert_called_once_with("C:/tmp/x", False)
        assert "Přidáno 1" in d.lbl_status.GetLabel()
    finally:
        d.Destroy()


# --- contacts ---------------------------------------------------------------------------

def test_contacts_change_only_after_the_store_succeeded(wx_app, monkeypatch):
    core = MagicMock()
    stored = [{"id": "c1", "display_name": "Eva", "email_address": "eva@x.cz", "is_favorite": False}]
    core.query.side_effect = lambda *a: json.dumps(stored)
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.OK)
    dlg = ContactsDialog(None, core=core)
    try:
        core.execute.side_effect = RuntimeError("STORAGE_CORRUPT")
        dlg.list_ctrl.Select(0)
        dlg.on_toggle_favorite(None)
        assert dlg.list_ctrl.GetItemText(0, 2) == "Ne", "failed save leaves the list as it was"
        core.execute.side_effect = None
        stored[0]["is_favorite"] = True
        dlg.on_toggle_favorite(None)
        sent = json.loads(core.execute.call_args[0][1])
        assert sent["is_favorite"] is True
        assert dlg.list_ctrl.GetItemText(0, 2) == "Ano"
    finally:
        dlg.Destroy()


def test_rules_with_a_missing_target_are_marked_and_can_be_retargeted(wx_app, monkeypatch):
    core = RuleCore()
    core.rules = [{"id": "r1", "name": "Do archivu", "account_id": ACCT["id"], "order": 1, "enabled": True,
                   "conditions": [{"field": "from", "op": "contains", "value": "x"}],
                   "action": {"type": "move", "folder": "Smazaná"}},
                  {"id": "r2", "name": "Hvězda", "account_id": ACCT["id"], "order": 2, "enabled": True,
                   "conditions": [{"field": "from", "op": "contains", "value": "y"}], "action": {"type": "star"}}]
    dlg = MessageRulesDialog(None, core=core, accounts=[ACCT])
    try:
        assert dlg.list_rules.GetItemText(0, 4) == "Povoleno, cílová složka neexistuje"
        assert dlg.list_rules.GetItemText(1, 4) == "Povoleno"
        assert "„Do archivu“" in dlg.lbl_status.GetLabel() and "Neprovádějí se" in dlg.lbl_status.GetLabel()
        dlg.list_rules.Select(1)
        dlg._update_buttons()
        assert not dlg.btn_retarget.IsEnabled(), "only move rules have a target"
        dlg.list_rules.Select(0)
        dlg._update_buttons()
        assert dlg.btn_retarget.IsEnabled()

        class Pick:
            def __init__(self, parent, is_copy=False, folders=None, **k):
                Pick.offered = [f["remote_name"] for f in folders]
                self.selected_folder, self.selected_label = "Finance", "Finance"

            def SetTitle(self, _t):
                pass

            def ShowModal(self):
                return wx.ID_OK

            def Destroy(self):
                pass

        monkeypatch.setattr("easymail.ui.rules_dialog.MoveMessageDialog", Pick)
        dlg.on_retarget_rule(None)
        assert Pick.offered == ["Finance"], "INBOX is not offered"
        assert next(r for r in core.rules if r["id"] == "r1")["action"] == {"type": "move", "folder": "Finance"}
        assert dlg.list_rules.GetItemText(0, 4) == "Povoleno"
    finally:
        dlg.Destroy()
