"""Credentials never live in Python-side files or memory longer than needed (§5.2, §5.4, §16)."""

import json
import os
import pathlib
from unittest.mock import MagicMock

import pytest
import wx

from easymail.app import describe_startup_error
from easymail.ui import account_wizard
from easymail.ui.account_wizard import AddAccountDialog, get_gui_session_path, strip_secrets
from easymail.ui import main_window
from easymail.ui.main_window import EasyMailMainWindow


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App()
    yield app
    app.Destroy()


@pytest.fixture(autouse=True)
def clean_session_file():
    path = get_gui_session_path()
    if path.exists():
        path.unlink()
    yield
    if path.exists():
        path.unlink()


def _read_session() -> dict:
    with open(get_gui_session_path(), "r", encoding="utf-8") as f:
        return json.load(f)


def test_session_file_lives_in_isolated_data_dir():
    assert pathlib.Path(os.environ["EASYMAIL_DATA_DIR"]) in get_gui_session_path().parents


def test_strip_secrets_removes_all_secret_keys():
    data = {"email": "a@b.cz", "password": "x", "credential": "y", "refresh_token": "z"}
    assert strip_secrets(data) == {"email": "a@b.cz"}


@pytest.mark.parametrize(
    "save", [account_wizard.save_gui_session, main_window.save_gui_session]
)
def test_save_gui_session_never_writes_password(save):
    save({"id": "acc:a@b.cz", "email_address": "a@b.cz", "password": "Tajne123"})
    raw = get_gui_session_path().read_text(encoding="utf-8")
    assert "Tajne123" not in raw
    assert "password" not in _read_session()


def test_main_save_gui_session_drops_password_left_by_older_revision():
    get_gui_session_path().write_text(
        json.dumps({"email": "a@b.cz", "password": "Stare"}), encoding="utf-8"
    )
    main_window.save_gui_session({"email_address": "a@b.cz"})
    assert "Stare" not in get_gui_session_path().read_text(encoding="utf-8")


def test_legacy_session_password_is_handed_to_core_and_removed(wx_app):
    get_gui_session_path().write_text(
        json.dumps(
            {"account_id": "acc:jan@seznam.cz", "email": "jan@seznam.cz", "password": "Stare-heslo"}
        ),
        encoding="utf-8",
    )
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    frame = EasyMailMainWindow(core=core)
    try:
        frame._migrate_legacy_session_secret()
    finally:
        frame.Destroy()

    create_calls = [c for c in core.execute.call_args_list if c.args[0] == "account.create"]
    assert create_calls, "legacy password must be handed to the core once"
    payload = json.loads(create_calls[0].args[1])
    assert payload["password"] == "Stare-heslo"
    assert payload["id"] == "acc:jan@seznam.cz"

    raw = get_gui_session_path().read_text(encoding="utf-8")
    assert "Stare-heslo" not in raw
    assert _read_session()["email"] == "jan@seznam.cz"


def test_has_account_credential_uses_core_flag_only(wx_app):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.has_account_credential.return_value = False
    frame = EasyMailMainWindow(core=core)
    try:
        assert frame._has_account_credential({"id": "x", "has_credential": True}) is True
        assert frame._has_account_credential({"id": "x", "email_address": "x@y.cz"}) is False
        assert not hasattr(core, "get_account_password") or not core.get_account_password.called
    finally:
        frame.Destroy()


def _submit(dlg: AddAccountDialog):
    ended = {}
    dlg.EndModal = lambda code: ended.setdefault("code", code)
    dlg._on_submit(None)
    return ended.get("code")


def test_edit_with_empty_password_keeps_stored_credential(wx_app):
    frame = wx.Frame(None)
    core = MagicMock()
    core.has_account_credential.return_value = True
    acct = {"id": "acc:jan@seznam.cz", "email_address": "jan@seznam.cz", "provider": "seznam"}
    dlg = AddAccountDialog(frame, core=core, account_to_edit=acct)
    try:
        assert dlg.txt_pwd.GetValue() == "", "stored password must never be shown"
        assert _submit(dlg) == wx.ID_OK
        assert "password" not in dlg.account_data
        assert "password" not in _read_session()
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_new_account_requires_password_and_hands_it_over_once(wx_app):
    frame = wx.Frame(None)
    dlg = AddAccountDialog(frame, core=MagicMock())
    try:
        dlg.txt_email.SetValue("nova@seznam.cz")
        assert _submit(dlg) is None, "missing password must block submission"
        dlg.txt_pwd.SetValue("Nove-heslo")
        assert _submit(dlg) == wx.ID_OK
        assert dlg.account_data["password"] == "Nove-heslo"
        assert dlg.txt_pwd.GetValue() == ""
        assert "Nove-heslo" not in get_gui_session_path().read_text(encoding="utf-8")
    finally:
        dlg.Destroy()
        frame.Destroy()


def test_startup_error_is_explained_in_czech():
    err = RuntimeError("STORAGE_LOCKED: crypto.os_store_unavailable")
    err.code = "STORAGE_LOCKED"
    err.message_key = "crypto.os_store_unavailable"
    text = describe_startup_error(err)
    assert "Úložiště přihlašovacích údajů systému není dostupné" in text
    assert "crypto.os_store_unavailable" in text
