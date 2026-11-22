"""`EasyMail.exe --remove-local-data` (uninstaller, §19): removes the local data."""

import pytest

from easymail import app


def test_remove_local_data_command_deletes_the_known_files(tmp_path, monkeypatch):
    data = tmp_path / "EasyMail"
    (data / "logs").mkdir(parents=True)
    (data / "logs" / "easymail.log").write_text("x", encoding="utf-8")
    (data / "gui_session.json").write_text("{}", encoding="utf-8")
    # Own directory: the shared test data directory of conftest stays untouched.
    monkeypatch.setenv("EASYMAIL_DATA_DIR", str(data))
    monkeypatch.setenv("EASYMAIL_SECRET_STORE", "memory")

    assert app.remove_local_data_command() == 0
    assert not data.exists(), "empty data directory removed as well"


def test_main_runs_the_cleanup_without_opening_a_window(tmp_path, monkeypatch):
    monkeypatch.setenv("EASYMAIL_DATA_DIR", str(tmp_path / "EasyMail"))
    monkeypatch.setenv("EASYMAIL_SECRET_STORE", "memory")
    monkeypatch.setattr(app, "EasyMailApp", lambda *a, **k: pytest.fail("no window for the cleanup"))
    with pytest.raises(SystemExit) as exit_info:
        app.main(["--remove-local-data"])
    assert exit_info.value.code == 0
