"""Nastavení, Úložiště: backups and restore through the core (§27.4)."""

import json
from unittest.mock import MagicMock

import pytest
import wx

from easymail.settings import Settings
from easymail.ui import storage_panel
from easymail.ui.settings_dialog import SettingsDialog
from easymail.ui.storage_panel import StoragePanel, backup_label, human_size


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def inline(work, done):
    try:
        result, error = work(), None
    except Exception as e:  # noqa: BLE001
        result, error = None, e
    done(result, error)


def fake_core(backups):
    core = MagicMock()
    state = {"backups": list(backups), "pending": None}
    core.storage_info.side_effect = lambda: json.dumps({
        "data_dir": "C:/data/EasyMail", "database_bytes": 3 * 1024 * 1024,
        "backups": state["backups"], "restore_pending": state["pending"]})

    def backup(keep):
        state["backups"].insert(0, {"name": "easymail-20261122-120000.db", "bytes": 1000,
                                    "modified": "2026-11-22T12:00:00+00:00"})
        return json.dumps({"backup": "easymail-20261122-120000.db", "removed": ["easymail-old.db"]})

    core.backup_database.side_effect = backup
    core.schedule_restore.side_effect = lambda name: state.__setitem__("pending", name)
    core.delete_backup.side_effect = lambda name: state.__setitem__(
        "backups", [b for b in state["backups"] if b["name"] != name])
    return core, state


OLD = {"name": "easymail-20261101-080000.db", "bytes": 2 * 1024 * 1024, "modified": "2026-11-01T08:00:00+00:00"}


def test_labels_are_readable():
    assert human_size(3 * 1024 * 1024) == "3,0 MB"
    label = backup_label(OLD)
    assert "2026" in label and "2,0 MB" in label
    assert "stav před obnovou" in backup_label(dict(OLD, name="pre-restore-1.db"))


def test_backup_restore_and_delete(wx_app, monkeypatch):
    core, state = fake_core([OLD])
    frame = wx.Frame(None)
    panel = StoragePanel(frame, core, Settings(), run=inline)
    try:
        assert panel.txt_location.GetValue() == "C:/data/EasyMail"
        assert panel.lbl_size.GetLabel() == "Velikost databáze: 3,0 MB"
        assert panel.list.GetCount() == 1

        panel.backup_now()
        core.backup_database.assert_called_with(5)  # the retention setting
        assert panel.list.GetCount() == 2 and "Odebráno starších záloh: 1" in panel.lbl_status.GetLabel()

        answers = iter([wx.NO, wx.YES, wx.NO])  # restore? no; restore? yes; restart now? no
        monkeypatch.setattr(storage_panel.wx, "MessageBox", lambda *a, **k: next(answers))
        panel.list.SetSelection(1)
        panel.restore_selected()
        assert state["pending"] is None and "zrušena" in panel.lbl_status.GetLabel()
        assert not panel.btn_cancel_restore.IsEnabled()
        panel.list.SetSelection(1)
        panel.restore_selected()
        assert state["pending"] == OLD["name"]
        assert "příštím spuštění" in panel.lbl_status.GetLabel() and not panel.restart_requested
        assert panel.btn_cancel_restore.IsEnabled()

        # A scheduled restore can be cancelled.
        core.cancel_restore.side_effect = lambda: state.__setitem__("pending", None)
        panel.cancel_restore()
        assert state["pending"] is None and not panel.btn_cancel_restore.IsEnabled()
        assert "zrušena" in panel.lbl_status.GetLabel()

        core.schedule_restore.side_effect = RuntimeError("STORAGE_CORRUPT")
        monkeypatch.setattr(storage_panel.wx, "MessageBox", lambda *a, **k: wx.YES)
        panel.restore_selected()
        assert "poškozená" in panel.lbl_status.GetLabel()

        panel.list.SetSelection(0)
        panel.delete_selected()
        assert [b["name"] for b in state["backups"]] == [OLD["name"]]
        assert panel.lbl_status.GetLabel() == "Záloha smazána."
    finally:
        frame.Destroy()


def test_restart_now_closes_the_settings_dialog(wx_app, monkeypatch):
    core, state = fake_core([OLD])
    dlg = SettingsDialog(None, settings=Settings(), accounts=[], core=core)
    panel = dlg.storage_panel
    panel._run = inline
    ended = []
    monkeypatch.setattr(dlg, "IsModal", lambda: True)
    monkeypatch.setattr(dlg, "EndModal", lambda code: ended.append(code))
    monkeypatch.setattr(storage_panel.wx, "MessageBox", lambda *a, **k: wx.YES)
    try:
        panel.restore_selected()
        assert state["pending"] == OLD["name"]
        assert panel.restart_requested and ended == [wx.ID_CANCEL]
    finally:
        dlg.Destroy()


def test_restore_errors_are_explained():
    from easymail.ui.storage_panel import restore_error_text

    err = RuntimeError("x")
    err.message_key, err.code = "restore.keep_failed", "STORAGE_CORRUPT"
    assert "jiný program" in restore_error_text(err, "Nelze")
    assert restore_error_text({"code": "STORAGE_CORRUPT", "message_key": "x.y"}, "Nelze") == "Nelze (STORAGE_CORRUPT)."


def test_settings_dialog_has_the_storage_page(wx_app):
    core, _ = fake_core([])
    dlg = SettingsDialog(None, settings=Settings(), accounts=[], core=core)
    try:
        assert hasattr(dlg, "storage_panel") and dlg.storage_panel.list.GetString(0) == "Zatím žádná záloha."
        assert not dlg.storage_panel.btn_restore.IsEnabled()
        assert {"storage.backup_interval_days", "storage.backup_keep"} <= set(dlg.controls)
    finally:
        dlg.Destroy()


def test_backup_password_dialog_checks_length_and_match(wx_app):
    from easymail.ui.storage_panel import BackupPasswordDialog

    dlg = BackupPasswordDialog(None, confirm=True)
    try:
        dlg.txt_password.SetValue("kratke")
        assert "aspoň 8" in dlg.check()
        dlg.txt_password.SetValue("dlouhe heslo")
        dlg.txt_again.SetValue("jine heslo!")
        assert dlg.check() == "Hesla se neshodují."
        dlg.txt_again.SetValue("dlouhe heslo")
        assert dlg.check() is None
    finally:
        dlg.Destroy()


class _FileDlg:
    path = ""

    def __init__(self, *a, **k):
        pass

    def ShowModal(self):
        return wx.ID_OK

    def GetPath(self):
        return self.path

    def Destroy(self):
        pass


def test_portable_backup_save_and_restore_from_a_file(wx_app, monkeypatch, tmp_path):
    core, state = fake_core([OLD])
    core.export_backup_file.return_value = json.dumps({"path": "x"})
    core.import_backup_file.return_value = "imported-1.db"
    frame = wx.Frame(None)
    panel = StoragePanel(frame, core, Settings(), run=inline)
    try:
        target = str(tmp_path / "zaloha.emback")
        monkeypatch.setattr(storage_panel.wx, "FileDialog", type("D", (_FileDlg,), {"path": target}))
        monkeypatch.setattr(panel, "_ask_password", lambda confirm: "tajne heslo")
        panel.export_to_file()
        core.export_backup_file.assert_called_with(target, "tajne heslo")
        assert "uložena a ověřena" in panel.lbl_status.GetLabel() and "Bez hesla" in panel.lbl_status.GetLabel()

        monkeypatch.setattr(storage_panel.wx, "MessageBox", lambda *a, **k: wx.YES)
        panel.import_from_file()
        core.import_backup_file.assert_called_with(target, "tajne heslo")
        assert panel.restart_requested and "Restartuji" in panel.lbl_status.GetLabel()  # restart now? yes

        wrong = RuntimeError("x")
        wrong.message_key = "backup.wrong_password"
        core.import_backup_file.side_effect = wrong
        panel.import_from_file()
        assert "Heslo nesouhlasí" in panel.lbl_status.GetLabel()

        monkeypatch.setattr(panel, "_ask_password", lambda confirm: None)  # cancelled
        core.export_backup_file.reset_mock()
        panel.export_to_file()
        assert not core.export_backup_file.called and "zrušeno" in panel.lbl_status.GetLabel()
    finally:
        frame.Destroy()
