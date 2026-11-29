"""Export and import of account settings (ADR 0012): the real core with an
encrypted file database, and the preview / confirmation UI."""

import json
import time

import pytest
import wx

import easymail.easymail_python as em
import easymail.ui.account_transfer as at
from easymail.ui.account_manager_dialog import AccountManagerDialog
from easymail.ui.import_export_dialog import ImportExportDialog


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def account(email, **kw):
    a = {
        "display_name": "Jan Novák", "email_address": email, "provider": "custom", "auth_method": "password",
        "incoming_protocol": "imap", "imap_host": "imap.example.test", "imap_port": 993, "imap_tls": "ssl_tls",
        "smtp_host": "smtp.example.test", "smtp_port": 465, "smtp_tls": "ssl_tls", "username": "",
    }
    a.update(kw)
    return a


def entry(status, acct=None, **kw):
    e = {"index": 1, "status": status, "label": (acct or {}).get("email_address", "x"), "account": acct,
         "reason": None, "changes": [], "existing_id": None, "plaintext": False, "ignored_secret": False}
    e.update(kw)
    return e


def wait_until(predicate, core, timeout=5.0):
    """Poll events (which also persists them) until the predicate holds."""
    seen = []
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        seen += [e.event_type for e in core.poll_events(50, 20)]
        if predicate():
            return seen
    raise AssertionError(f"condition not reached; events: {seen}")


def list_accounts(core):
    return {a["email_address"]: a for a in json.loads(core.query("account.list", None))}


def exported_count(core, path):
    """Accounts the database holds (export reads it); 0 while it holds none."""
    try:
        return core.export_accounts(str(path), [])
    except Exception:  # account_export.nothing: not persisted yet
        return 0


# --- the real core -------------------------------------------------------------------


def test_export_analyse_and_import_through_the_core(tmp_path):
    core = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    core.start()
    try:
        # Accounts without a password are registered without contacting a server.
        core.execute("account.create", json.dumps(account("jan@example.test", username="jan")))
        core.execute("account.create", json.dumps(account(
            "eva@example.test", display_name="Eva", incoming_protocol="pop3", imap_host="pop.example.test",
            imap_port=995, smtp_port=587, smtp_tls="starttls")))
        # Events reach the database on a background thread, and account.list
        # answers from the core's memory while the database is still empty:
        # wait until the export (which reads the database) sees both accounts.
        out = tmp_path / "ucty.json"
        wait_until(lambda: exported_count(core, out) == 2, core)
        ids = {a["email_address"]: a["id"] for a in list_accounts(core).values()}

        # Export: the documented format, only the chosen account, nothing secret.
        assert core.export_accounts(str(out), [ids["eva@example.test"]]) == 1
        doc = json.loads(out.read_text(encoding="utf-8"))
        assert (doc["format"], doc["version"]) == ("easymail-accounts", 1)
        assert [a["email_address"] for a in doc["accounts"]] == ["eva@example.test"]
        assert doc["accounts"][0]["incoming_protocol"] == "pop3"
        assert doc["accounts"][0]["smtp_tls"] == "starttls"
        for key in doc["accounts"][0]:
            assert not any(word in key.lower() for word in ("password", "token", "secret")), key
        assert set(doc["accounts"][0]) == set(account("x"))
        assert core.export_accounts(str(out), []) == 2, "an empty list exports every account"

        # The same file again: nothing to do.
        same = json.loads(core.analyze_accounts_file(str(out)))
        assert [e["status"] for e in same["entries"]] == ["unchanged", "unchanged"]

        # A changed file: another port, a new account (with a password, which is ignored), an invalid entry.
        doc = json.loads(out.read_text(encoding="utf-8"))
        jan = next(a for a in doc["accounts"] if a["email_address"] == "jan@example.test")
        jan["imap_port"] = 143
        jan["imap_tls"] = "starttls"
        doc["accounts"].append(dict(account("nova@example.test", display_name="Nová"), password="tajne"))
        doc["accounts"].append({"email_address": "rozbity"})
        out.write_text(json.dumps(doc), encoding="utf-8")
        analysis = json.loads(core.analyze_accounts_file(str(out)))
        by_label = {e["label"]: e for e in analysis["entries"]}
        assert by_label["jan@example.test"]["status"] == "changed"
        assert by_label["jan@example.test"]["changes"] == ["imap_port", "imap_tls"]
        assert by_label["jan@example.test"]["existing_id"] == ids["jan@example.test"]
        assert by_label["eva@example.test"]["status"] == "unchanged"
        assert by_label["nova@example.test"]["status"] == "new"
        assert by_label["nova@example.test"]["ignored_secret"] is True
        assert "tajne" not in json.dumps(analysis)
        assert by_label["rozbity"]["status"] == "invalid"
        assert (analysis["new"], analysis["changed"], analysis["unchanged"], analysis["invalid"]) == (1, 1, 1, 1)

        # Apply the new and the changed entry, the way the import dialog does.
        chosen = [by_label["jan@example.test"], by_label["nova@example.test"]]
        result = at.apply_import(core, chosen)
        assert result["created"] == ["nova@example.test"] and result["updated"] == ["jan@example.test"]
        wait_until(lambda: len(list_accounts(core)) == 3
                   and list_accounts(core)["jan@example.test"]["imap_port"] == 143, core)
        accounts = list_accounts(core)
        assert accounts["jan@example.test"]["imap_tls"] == "starttls"
        assert accounts["nova@example.test"]["display_name"] == "Nová"
        assert accounts["nova@example.test"]["has_credential"] is False, "the password in the file is never used"
    finally:
        core.shutdown(1000)


@pytest.mark.parametrize("content, key", [
    ("není json", "account_import.not_json"),
    ('{"format": "jiny", "version": 1, "accounts": []}', "account_import.wrong_format"),
    ('{"format": "easymail-accounts", "version": 9, "accounts": []}', "account_import.newer_version"),
])
def test_whole_file_errors_have_czech_texts(tmp_path, content, key):
    core = em.EasyMailCorePy(str(tmp_path / "easymail.db"))
    core.start()
    try:
        path = tmp_path / "soubor.json"
        path.write_text(content, encoding="utf-8")
        with pytest.raises(Exception) as info:
            core.analyze_accounts_file(str(path))
        assert info.value.message_key == key
        assert at.error_text(info.value) == at.FILE_ERROR_TEXT[key]
        with pytest.raises(Exception) as missing:
            core.analyze_accounts_file(str(tmp_path / "neni.json"))
        assert missing.value.message_key == "import.not_found"
        with pytest.raises(Exception) as nothing:
            core.export_accounts(str(tmp_path / "x.json"), [])
        assert nothing.value.message_key == "account_export.nothing"
    finally:
        core.shutdown(1000)


# --- parameters handed to the core ---------------------------------------------------------


class RecordingCore:
    def __init__(self):
        self.calls = []

    def execute(self, command, params):
        self.calls.append((command, json.loads(params)))
        return "req"


def test_apply_import_sends_password_and_plaintext_only_when_given():
    core = RecordingCore()
    plain = entry("new", account("p@example.test", smtp_tls="plaintext", smtp_port=25), plaintext=True)
    refused = entry("new", account("r@example.test", imap_tls="plaintext", imap_port=143), plaintext=True)
    oauth = entry("changed", account("g@gmail.com", provider="google", auth_method="oauth2"),
                  existing_id="acc-g", changes=["display_name"])
    result = at.apply_import(
        core,
        [entry("new", account("a@example.test")), entry("new", account("b@example.test")), plain, refused, oauth,
         entry("invalid", None, label="spatny")],
        passwords={"b@example.test": "heslo-b", "p@example.test": "heslo-p"},
        plaintext_confirmed={"p@example.test"},
    )
    sent = {p.get("email_address") or p.get("id"): (cmd, p) for cmd, p in core.calls}
    assert "password" not in sent["a@example.test"][1]
    assert sent["b@example.test"][1]["password"] == "heslo-b"
    assert "allow_plaintext" not in sent["b@example.test"][1]
    assert sent["p@example.test"][1]["allow_plaintext"] is True
    assert "r@example.test" not in sent, "unencrypted server without confirmation is not imported"
    cmd, upd = sent["acc-g"]
    assert cmd == "account.update" and upd == {"id": "acc-g", "display_name": "Jan Novák"}, \
        "OAuth accounts keep the provider's servers"
    assert result["skipped"] == ["r@example.test", "spatny"]
    assert sorted(result["created"]) == ["a@example.test", "b@example.test", "p@example.test"]


def test_update_params_carry_server_settings_but_not_the_sign_in_method():
    e = entry("changed", account("j@example.test", imap_port=143, imap_tls="starttls", username="jan"),
              existing_id="acc-j")
    p = at.update_params(e)
    assert p["id"] == "acc-j" and p["imap_port"] == 143 and p["username"] == "jan"
    assert "auth_method" not in p and "email_address" not in p and "provider" not in p


# --- labels ---------------------------------------------------------------------------------


def test_entry_labels_are_complete_sentences_for_screen_readers():
    label = at.entry_label(entry("changed", account("j@example.test"), changes=["imap_port", "smtp_tls"]))
    assert label == ("Existující účet s jiným nastavením: Jan Novák <j@example.test>; "
                     "liší se port příchozí pošty, zabezpečení odchozí pošty")
    conflict = at.entry_label(entry("conflict", account("j@example.test"),
                                    reason="account_import.auth_method_differs"))
    assert conflict.startswith("Nelze importovat: ") and "nejdříve ho odstraňte" in conflict
    invalid = at.entry_label(entry("invalid", None, label="rozbity", reason="account_import.invalid_email"))
    assert invalid == "Neplatný záznam: rozbity; neplatná e-mailová adresa"
    flagged = at.entry_label(entry("new", account("p@example.test"), plaintext=True, ignored_secret=True))
    assert "POZOR, bez šifrování" in flagged and "heslo ze souboru nebylo načteno" in flagged
    assert set(at.REASON_TEXT) >= {
        "account_import.invalid_host", "account_import.invalid_port", "account_import.duplicate_in_file"}


def test_default_file_name_and_summary():
    import datetime

    assert at.default_export_name(datetime.date(2026, 11, 28)) == "easymail-ucty-2026-11-28.json"
    text = at.summary_text({"entries": [1, 2, 3, 4], "new": 2, "changed": 1, "unchanged": 0, "invalid": 1})
    assert text == "Soubor obsahuje 4 účtů: nové 2, změněné 1, beze změny 0, nelze importovat 1."


# --- dialogs ---------------------------------------------------------------------------------


def preview(wx_app):
    analysis = {"entries": [
        entry("new", account("n@example.test")),
        entry("changed", account("c@example.test"), existing_id="acc-c", changes=["imap_host"]),
        entry("invalid", None, label="spatny", reason="account_import.invalid_email"),
    ], "new": 1, "changed": 1, "invalid": 1}
    return at.AccountImportDialog(None, analysis, "C:/tmp/ucty.json")


def test_import_preview_defaults_and_refuses_invalid_entries(wx_app):
    dlg = preview(wx_app)
    try:
        assert dlg.GetName() == "Náhled importu účtů"
        assert dlg.list.GetName() == "Účty v souboru"
        assert dlg.details.GetName() == "Podrobnosti vybraného účtu"
        assert [dlg.list.IsChecked(i) for i in range(3)] == [False, False, False], "nothing is ticked by default"
        assert "Servery: IMAP imap.example.test:993 SSL/TLS" in dlg.details.GetValue()
        assert "nové 1, změněné 1" in dlg.lbl_summary.GetLabel()

        # Nothing ticked: the entry under the cursor is the choice.
        dlg.list.SetSelection(1)
        dlg._show_details()
        assert [e["label"] for e in dlg.chosen()] == ["c@example.test"]
        assert dlg.lbl_choice.GetLabel() == "Importuje se 1 účtů: c@example.test."
        dlg.list.SetSelection(2)  # an invalid entry cannot be the choice
        assert dlg.chosen() == []

        dlg.list.Check(2, True)
        evt = wx.CommandEvent(wx.wxEVT_CHECKLISTBOX, dlg.list.GetId())
        evt.SetInt(2)
        dlg._on_check(evt)
        assert not dlg.list.IsChecked(2)
        assert "nelze importovat" in dlg.lbl_status.GetLabel()

        # Ticked entries win over the cursor.
        dlg.list.Check(1, True)
        dlg.list.SetSelection(0)
        assert [e["label"] for e in dlg.chosen()] == ["c@example.test"]
        dlg._check_new()
        assert [e["label"] for e in dlg.chosen()] == ["n@example.test"]
        dlg._uncheck_all()
        assert [dlg.list.IsChecked(i) for i in range(3)] == [False, False, False]
    finally:
        dlg.Destroy()


def test_confirm_and_collect(wx_app, monkeypatch):
    new = entry("new", account("n@example.test"))
    oauth = entry("new", account("g@gmail.com", provider="google", auth_method="oauth2"))
    plain = entry("new", account("p@example.test", imap_tls="plaintext", imap_port=143), plaintext=True)
    changed = entry("changed", account("c@example.test"), existing_id="acc-c")
    asked = []

    def ask(_parent, acct):
        asked.append(acct["email_address"])
        return {"n@example.test": "heslo"}.get(acct["email_address"], "")

    answers = {"box": wx.YES}
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: answers["box"])
    got = at.confirm_and_collect(None, [new, oauth, plain, changed], ask_password=ask,
                                 confirm_plaintext=lambda _p, _what: False)
    passwords, plaintext_ok, without = got
    assert passwords == {"n@example.test": "heslo"}
    assert plaintext_ok == set() and without == []
    assert asked == ["n@example.test"], "no password for OAuth, refused unencrypted or changed accounts"

    asked.clear()
    _p, plaintext_ok, without = at.confirm_and_collect(None, [plain], ask_password=ask,
                                                       confirm_plaintext=lambda _p, _what: True)
    assert plaintext_ok == {"p@example.test"} and without == ["p@example.test"]

    answers["box"] = wx.NO
    assert at.confirm_and_collect(None, [changed], ask_password=ask, confirm_plaintext=lambda *_: True) is None, \
        "existing accounts are not overwritten without confirmation"
    assert at.confirm_and_collect(None, [new], ask_password=lambda *_: None,
                                  confirm_plaintext=lambda *_: True) is None, "cancel in the password dialog"


class ModalStub:
    """Replaces a dialog class: records the instance and returns a fixed answer."""

    def __init__(self, answer, configure=None):
        self.answer, self.configure, self.instances = answer, configure, []

    def __call__(self, *args, **kw):
        stub = self

        class Dlg:
            def __init__(self):
                self.args = args
                if stub.configure:
                    stub.configure(self)

            def ShowModal(self):
                return stub.answer

            def Destroy(self):
                pass

        d = Dlg()
        self.instances.append(d)
        return d


def test_export_flow_writes_the_chosen_accounts(wx_app, monkeypatch):
    class Core:
        exported = None

        def query(self, kind, _params):
            assert kind == "account.list"
            return json.dumps([dict(account("a@example.test"), id="acc-a"), dict(account("b@example.test"), id="acc-b")])

        def export_accounts(self, path, ids):
            Core.exported = (path, ids)
            return len(ids)

    def choose(d):
        d.selected_ids = lambda: ["acc-b"]

    monkeypatch.setattr(at, "AccountExportDialog", ModalStub(wx.ID_OK, choose))
    monkeypatch.setattr(wx, "FileDialog", ModalStub(wx.ID_OK, lambda d: setattr(d, "GetPath", lambda: "C:/tmp/u.json")))
    reports = []
    at.run_account_export(None, Core(), reports.append, run_async=lambda work, done: done(work(), None))
    assert Core.exported == ("C:/tmp/u.json", ["acc-b"])
    assert "exportováno nastavení 1 účtů (b@example.test), bez hesel" in reports[-1]


THREE = [dict(account("likvid@example.test"), id="acc-l"),
         dict(account("b@example.test", display_name="b@example.test"), id="acc-b"),
         dict(account("c@example.test"), id="acc-c")]


def test_export_exports_the_account_under_the_cursor_when_nothing_is_ticked(wx_app):
    """Regression: the export took the first account instead of the one chosen in the list."""
    dlg = at.AccountExportDialog(None, THREE)
    try:
        assert dlg.list.GetName() == "Účty k exportu"
        assert dlg.list.GetString(0).startswith("Jan Novák <likvid@example.test>; IMAP imap.example.test:993")
        assert dlg.list.GetString(1).startswith("b@example.test; ")
        assert not any(dlg.list.IsChecked(i) for i in range(3)), "nothing ticked by default"
        dlg.list.SetSelection(2)  # the user moves to the third account
        dlg._update()
        assert dlg.selected_ids() == ["acc-c"]
        assert dlg.lbl_choice.GetLabel() == "Exportuje se účet Jan Novák <c@example.test>."
        assert dlg.btn_ok.GetName().endswith("Exportuje se účet Jan Novák <c@example.test>.")

        dlg.list.Check(1, True)  # ticking wins over the cursor
        dlg._update()
        assert dlg.selected_ids() == ["acc-b"]
        dlg._check_all(True)
        assert dlg.selected_ids() == ["acc-l", "acc-b", "acc-c"]
        assert dlg.lbl_choice.GetLabel().startswith("Exportuje se 3 účtů: likvid@example.test, b@example.test")
        dlg._check_all(False)
        assert dlg.selected_ids() == ["acc-c"]
    finally:
        dlg.Destroy()


def test_export_from_account_manager_preselects_its_selected_account(wx_app):
    dlg = at.AccountExportDialog(None, THREE, preselected_id="acc-b")
    try:
        assert dlg.list.GetSelection() == 1 and dlg.list.IsChecked(1)
        assert [dlg.list.IsChecked(i) for i in (0, 2)] == [False, False]
        assert dlg.selected_ids() == ["acc-b"]
    finally:
        dlg.Destroy()


def test_account_manager_passes_its_selection_and_keeps_it_on_refresh(wx_app, monkeypatch):
    class Core:
        def query(self, kind, _params):
            return json.dumps(THREE)

    mgr = AccountManagerDialog(None, core=Core())
    try:
        mgr.list_accounts.Select(2)
        mgr.list_accounts.Focus(2)
        mgr._load_accounts()  # e.g. after an import or a change
        assert mgr.list_accounts.GetFirstSelected() == 2, "a refresh keeps the selected account"
        seen = {}
        monkeypatch.setattr(at, "run_account_export",
                            lambda parent, core, report, **kw: seen.update(kw))
        mgr._on_export(None)
        assert seen == {"preselected_id": "acc-c"}
    finally:
        mgr.Destroy()


def test_chosen_indices():
    assert at.chosen_indices([], 2, 3) == [2]
    assert at.chosen_indices([0, 2], 1, 3) == [0, 2]
    assert at.chosen_indices([], -1, 3) == []
    assert at.chosen_indices([5], 0, 3) == [0]


def test_import_flow_with_nothing_to_import_only_informs(wx_app, monkeypatch):
    class Core:
        def analyze_accounts_file(self, _path):
            return json.dumps({"entries": [entry("unchanged", account("a@example.test"))], "unchanged": 1})

        def execute(self, *_a):
            raise AssertionError("nothing may be sent")

    monkeypatch.setattr(wx, "FileDialog", ModalStub(wx.ID_OK, lambda d: setattr(d, "GetPath", lambda: "C:/u.json")))
    boxes = []
    monkeypatch.setattr(wx, "MessageBox", lambda text, *a, **k: boxes.append(text) or wx.OK)
    reports = []
    at.run_account_import(None, Core(), reports.append, run_async=lambda work, done: done(work(), None))
    assert "Žádný účet není k importu" in reports[-1] and boxes


def test_entry_points_in_import_export_dialog_and_account_manager(wx_app):
    dlg = ImportExportDialog(None, core=None)
    try:
        keys = [k for k, _ in dlg.OPERATIONS]
        assert keys[-2:] == ["accounts_export", "accounts_import"]
        assert "bez hesel" in dlg.radio_box.GetString(5)
        assert "nastavení účtů" in dlg.lbl_warning.GetLabel()
    finally:
        dlg.Destroy()
    mgr = AccountManagerDialog(None, core=None)
    try:
        assert mgr.btn_export.GetName() == "Exportovat nastavení účtů do souboru, bez hesel"
        assert mgr.btn_import.GetName() == "Importovat účty ze souboru s nastavením účtů"
        mgr._on_import(None)
        assert "není možný" in mgr.lbl_status.GetLabel()
    finally:
        mgr.Destroy()
