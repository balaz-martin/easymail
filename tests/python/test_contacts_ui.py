"""Address book dialog against the real core and encrypted database (§4.1, §15, §26.5)."""

import json
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.main_window as main_window
from easymail.ui.contacts_dialog import ContactEditDialog, ContactsDialog

em = pytest.importorskip("easymail.easymail_python", reason="Rust extension not built")


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


@pytest.fixture
def core(tmp_path):
    c = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    c.start()
    yield c
    c.shutdown(1000)


@pytest.fixture
def boxes(monkeypatch):
    shown = []
    monkeypatch.setattr(wx, "MessageBox", lambda text, *a, **k: shown.append(text) or wx.YES)
    return shown


def stored(core):
    return sorted(
        (c["display_name"], c["email_address"], c["user_notes"], c["is_favorite"])
        for c in json.loads(core.query("contact.list", "{}"))
    )


def answer_form(monkeypatch, *answers):
    """The edit form returns these values in turn (None = cancelled)."""
    queue = list(answers)
    monkeypatch.setattr(ContactsDialog, "_edit", lambda self, contact: queue.pop(0))


def select(dlg, email):
    row = next(i for i, c in enumerate(dlg.visible) if c["email_address"] == email)
    dlg.list_ctrl.Select(row)
    dlg.list_ctrl.Focus(row)


def test_add_edit_favorite_and_delete_persist_in_the_database(wx_app, core, boxes, monkeypatch):
    dlg = ContactsDialog(None, core=core)
    try:
        assert dlg.GetName() == "Správce kontaktů"
        assert dlg.list_ctrl.GetName() == "Seznam kontaktů"

        answer_form(monkeypatch, {"display_name": "Eva", "email_address": "eva@firma.cz", "user_notes": "účetní"})
        dlg.on_add_contact(None)
        assert stored(core) == [("Eva", "eva@firma.cz", "účetní", False)]
        assert dlg.list_ctrl.GetItemText(0, 2) == "účetní", "the note is shown in its column"

        select(dlg, "eva@firma.cz")
        answer_form(monkeypatch, {"display_name": "Eva Nová", "email_address": "eva@firma.cz", "user_notes": ""})
        dlg.on_edit_contact(None)
        assert stored(core) == [("Eva Nová", "eva@firma.cz", "", False)]

        dlg.on_toggle_favorite(None)
        assert stored(core) == [("Eva Nová", "eva@firma.cz", "", True)]
        assert dlg.list_ctrl.GetItemText(0, 3) == "Ano"

        # A new address replaces the contact instead of failing on its id.
        answer_form(monkeypatch, {"display_name": "Eva Nová", "email_address": "eva@nova.cz", "user_notes": "x"})
        dlg.on_edit_contact(None)
        assert stored(core) == [("Eva Nová", "eva@nova.cz", "x", True)]

        select(dlg, "eva@nova.cz")
        dlg.on_delete_contact(None)
        assert stored(core) == []
        assert dlg.list_ctrl.GetItemCount() == 0
        assert not boxes[:-1], "only the delete confirmation was shown"
    finally:
        dlg.Destroy()

    reopened = ContactsDialog(None, core=core)
    try:
        assert reopened.list_ctrl.GetItemCount() == 0
    finally:
        reopened.Destroy()


def test_duplicate_address_is_refused(wx_app, core, boxes, monkeypatch):
    for email in ("a@x.cz", "b@x.cz"):
        core.execute("contact.create", json.dumps({"id": email, "email_address": email, "display_name": email}))
    dlg = ContactsDialog(None, core=core)
    try:
        answer_form(monkeypatch, {"display_name": "Jiný", "email_address": "A@x.cz", "user_notes": ""})
        dlg.on_add_contact(None)
        select(dlg, "a@x.cz")
        answer_form(monkeypatch, {"display_name": "a", "email_address": "b@x.cz", "user_notes": ""})
        dlg.on_edit_contact(None)
        assert stored(core) == [("a@x.cz", "a@x.cz", "", False), ("b@x.cz", "b@x.cz", "", False)]
        assert len(boxes) == 2 and all("už" in b for b in boxes)
    finally:
        dlg.Destroy()


def test_actions_use_the_filtered_row_not_the_unfiltered_index(wx_app, core, boxes):
    for email, name in (("ada@x.cz", "Ada"), ("bob@x.cz", "Bob"), ("cyril@x.cz", "Cyril")):
        core.execute("contact.create", json.dumps({"id": email, "email_address": email, "display_name": name}))
    dlg = ContactsDialog(None, core=core)
    try:
        dlg.txt_filter.SetValue("cyril")
        assert dlg.list_ctrl.GetItemCount() == 1
        dlg.list_ctrl.Select(0)
        dlg.on_delete_contact(None)
        assert [c[1] for c in stored(core)] == ["ada@x.cz", "bob@x.cz"]
    finally:
        dlg.Destroy()


def test_failed_write_is_reported_and_the_list_is_unchanged(wx_app, boxes):
    contacts = [{"id": "c1", "display_name": "Eva", "email_address": "eva@x.cz", "user_notes": ""}]
    core = MagicMock()
    core.query.side_effect = lambda *a: json.dumps(contacts)
    core.execute.side_effect = RuntimeError("STORAGE_CORRUPT")
    dlg = ContactsDialog(None, core=core)
    try:
        dlg.list_ctrl.Select(0)
        dlg.on_delete_contact(None)
        assert dlg.list_ctrl.GetItemCount() == 1
        assert any("nepodařilo smazat" in b for b in boxes)
    finally:
        dlg.Destroy()


def test_nothing_selected_is_announced(wx_app, core, boxes):
    dlg = ContactsDialog(None, core=core)
    try:
        for handler in (dlg.on_edit_contact, dlg.on_delete_contact, dlg.on_toggle_favorite, dlg.on_compose_message):
            handler(None)
        assert boxes == ["Nejprve vyberte kontakt v seznamu."] * 4
    finally:
        dlg.Destroy()


def test_compose_and_insert_into_open_message(wx_app, core, monkeypatch):
    core.execute("contact.create", json.dumps({"id": "e", "email_address": "eva@x.cz", "display_name": "Eva"}))
    monkeypatch.setattr(ContactsDialog, "EndModal", lambda self, code: None)
    composed, composer = [], MagicMock()
    dlg = ContactsDialog(None, core=core, on_compose_to=composed.append, open_composers=lambda: [composer])
    try:
        assert dlg.btn_insert.IsShown()
        dlg.list_ctrl.Select(0)
        dlg.on_compose_message(None)
        dlg.on_insert_into_composer(None)
        assert composed == ["eva@x.cz"]
        composer.add_recipient.assert_called_once_with("eva@x.cz")
    finally:
        dlg.Destroy()
    alone = ContactsDialog(None, core=core)
    try:
        assert not alone.btn_insert.IsShown(), "no open message, nothing to insert into"
    finally:
        alone.Destroy()


def test_edit_form_requires_a_valid_address(wx_app, boxes, monkeypatch):
    monkeypatch.setattr(ContactEditDialog, "EndModal", lambda self, code: None)
    dlg = ContactEditDialog(None)
    try:
        assert [c.GetName() for c in (dlg.txt_name, dlg.txt_email, dlg.txt_note)] == [
            "Jméno", "E-mailová adresa", "Poznámka"]
        dlg.txt_email.SetValue("neplatna")
        dlg.on_ok(None)
        assert dlg.result is None and boxes == ["Zadejte platnou e-mailovou adresu."]
        dlg.txt_email.SetValue("Eva <eva@x.cz>")
        dlg.on_ok(None)
        assert dlg.result == {"display_name": "eva@x.cz", "email_address": "eva@x.cz", "user_notes": ""}
    finally:
        dlg.Destroy()


def test_main_window_opens_the_address_book_backed_by_the_core(wx_app, monkeypatch):
    opened = {}

    class Dlg:
        def __init__(self, parent, core=None, on_compose_to=None, open_composers=None):
            opened.update(core=core, compose=on_compose_to, composers=open_composers)

        def ShowModal(self):
            return wx.ID_CANCEL

        def Destroy(self):
            pass

    monkeypatch.setattr(main_window, "ContactsDialog", Dlg)
    win = SimpleWindow()
    main_window.EasyMailMainWindow.show_contacts_dialog(win)
    assert opened["core"] is win.core and opened["composers"]() == []
    opened["compose"]("eva@x.cz")
    assert win.drafts == [{"to": ["eva@x.cz"]}]


class SimpleWindow:
    def __init__(self):
        self.core = object()
        self.open_composers = []
        self.drafts = []

    def open_new_composer(self, initial_draft=None, title=""):
        self.drafts.append(initial_draft)
