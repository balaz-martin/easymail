"""Diagnostic information (§2.2 item 13, §16): logs, report preview, export."""

import os
import time
from unittest.mock import MagicMock

import pytest
import wx

import easymail
import easymail.easymail_python as em
from easymail.ui import diagnostics_dialog
from easymail.ui.diagnostics_dialog import DiagnosticsDialog
from easymail.ui.main_window import EasyMailMainWindow


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def test_started_core_writes_logs_and_the_report_shows_them(tmp_path):
    core = em.EasyMailCorePy()  # file database in the test data directory (conftest)
    core.start()
    try:
        rid = core.execute("test.ping")
        deadline = time.time() + 5
        while time.time() < deadline and not any(e.request_id == rid for e in core.poll_events(50, 100)):
            pass
        log_file = os.path.join(os.environ["EASYMAIL_DATA_DIR"], "logs", "easymail.log")
        assert os.path.isfile(log_file), "log file written in the data directory"
        report = core.diagnostic_report("1.0")
        assert "Verze aplikace: 1.0" in report
        assert "Verze schématu databáze:" in report
        assert "app.started" in report, "latest log records are part of the report"
        assert "neobsahuje hesla" in report

        target = tmp_path / "diag.txt"
        core.save_text_file(str(target), report)
        assert target.read_text(encoding="utf-8") == report, "exactly the shown text is saved"
    finally:
        core.shutdown(2000)


def test_dialog_shows_the_whole_report_and_saves_exactly_that(wx_app, monkeypatch):
    saved = {}
    report = "EasyMail – diagnostické informace\nÚčty: 1\n"
    dlg = DiagnosticsDialog(None, report=report, save=lambda path, text: saved.update(path=path, text=text))
    try:
        assert dlg.GetName() == "Diagnostické informace"
        assert dlg.txt_report.GetValue() == report
        assert dlg.txt_report.GetName() == "Obsah diagnostických informací"
        assert dlg.btn_save.GetName() and dlg.btn_copy.GetName()
        boxes = []
        monkeypatch.setattr(diagnostics_dialog.wx, "MessageBox", lambda *a, **k: boxes.append(a[0]) or wx.OK)

        monkeypatch.setattr(dlg, "choose_path", lambda: None)
        dlg.on_save(None)
        assert saved == {}, "cancelled file dialog saves nothing"

        monkeypatch.setattr(dlg, "choose_path", lambda: "C:/tmp/diag.txt")
        dlg.on_save(None)
        assert saved == {"path": "C:/tmp/diag.txt", "text": report}
        assert dlg.saved_path == "C:/tmp/diag.txt" and "uloženy" in boxes[-1]
    finally:
        dlg.Destroy()


def test_save_failure_is_explained_not_reported_as_saved(wx_app, monkeypatch):
    def fail(_path, _text):
        raise RuntimeError("STORAGE_CORRUPT: transfer.write_failed")

    dlg = DiagnosticsDialog(None, report="x", save=fail)
    try:
        boxes = []
        monkeypatch.setattr(diagnostics_dialog.wx, "MessageBox", lambda *a, **k: boxes.append(a[0]) or wx.OK)
        monkeypatch.setattr(dlg, "choose_path", lambda: "Z:/nelze/diag.txt")
        dlg.on_save(None)
        assert dlg.saved_path is None
        assert "nepodařilo uložit" in boxes[-1]
    finally:
        dlg.Destroy()


def test_help_menu_opens_the_report_from_the_core(wx_app, monkeypatch):
    core = MagicMock()
    core.list_accounts.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.diagnostic_report.return_value = "ZPRÁVA"
    w = EasyMailMainWindow(core=core)
    shown = []
    monkeypatch.setattr(DiagnosticsDialog, "ShowModal", lambda self: shown.append(self.txt_report.GetValue()) or wx.ID_CANCEL)
    try:
        w.show_diagnostics_dialog()
        assert shown == ["ZPRÁVA"]
        core.diagnostic_report.assert_called_once_with(easymail.__version__)
    finally:
        w.Destroy()
