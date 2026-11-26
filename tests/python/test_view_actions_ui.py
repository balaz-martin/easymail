"""Reading, view, folder and maintenance actions (§9.3, §10.3, §14, §26)."""

import json
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.main_actions as main_actions
import easymail.ui.main_window as main_window
import easymail.ui.reader_window as reader_window
from easymail.actions.registry import ActionRegistry
from easymail.ui.main_actions import normalized_subject, thread_groups
from easymail.ui.main_window import EasyMailMainWindow
from easymail.ui.message_tools import TextFinder, extract_links, message_print_html, shortcut_help_text
from easymail.ui.reader_window import MessageReaderWindow

ACCT = "acc:jan@seznam.cz"


class InlineThread:
    def __init__(self, target=None, args=(), daemon=None, **_):
        self._target, self._args = target, args

    def start(self):
        self._target(*self._args)


class CoreError(RuntimeError):
    def __init__(self, code, key):
        super().__init__(f"{code}: {key}")
        self.code, self.message_key = code, key


class FakeDialog:
    """Stands in for modal dialogs; records what would have been shown."""
    shown = []

    def __init__(self, *args, **kwargs):
        FakeDialog.shown.append((args, kwargs))

    def ShowModal(self):
        return wx.ID_OK

    def Destroy(self):
        pass

    def GetPath(self):
        return "C:/tmp/zprava.eml"

    def GetValue(self):
        return "Projekty"

    def GetSelection(self):
        return 0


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


def msg(uid, **extra):
    base = {"id": f"{ACCT}:INBOX:{uid}", "uid": uid, "account_id": ACCT, "subject": f"S{uid}",
            "sender": f"Eva {uid} <eva{uid}@firma.cz>", "date": f"Thu, {10 + uid} Nov 2026 10:00:00 +0100",
            "size": uid * 100, "status": "Nová", "is_read": False}
    base.update(extra)
    return base


@pytest.fixture
def win(wx_app, monkeypatch):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.list_folders.return_value = json.dumps([])
    core.is_offline.return_value = False
    w = EasyMailMainWindow(core=core)
    w.settings.values["display.mark_read_on_view"] = False  # these tests select rows freely
    w._trigger_background_list_messages = lambda force=False: None
    monkeypatch.setattr(main_window.threading, "Thread", InlineThread)
    monkeypatch.setattr(main_actions.threading, "Thread", InlineThread)
    monkeypatch.setattr(wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    boxes = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: boxes.append(a[0]) or wx.YES)
    FakeDialog.shown = []
    w.show_folder_view("inbox")
    w._merge_incoming_messages([
        msg(1, is_flagged=True), msg(2, is_read=True, status="Přečteno", has_attachments=True), msg(3),
    ])
    w._add_account_to_tree({"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"})
    yield w, core, boxes
    w.Destroy()


def status(w):
    return w.GetStatusBar().GetStatusText(0)


def subjects(w):
    return [m["subject"] for m in w.messages]


# --- pure helpers ------------------------------------------------------------

def test_links_are_unique_and_without_trailing_punctuation():
    text = "Viz https://firma.cz/a. A znovu https://firma.cz/a, plus www.banka.cz a mailto:eva@firma.cz!"
    assert extract_links(text) == ["https://firma.cz/a", "https://www.banka.cz", "mailto:eva@firma.cz"]


def test_print_html_escapes_everything():
    out = message_print_html({"Předmět": "<script>x</script>"}, "<b>tělo</b>")
    assert "<script>" not in out and "&lt;script&gt;" in out and "&lt;b&gt;" in out


def test_threads_use_ids_with_safe_fallbacks():
    a = {"id": "1", "subject": "Plán", "message_id": "<a@x>", "date": "Thu, 1 Jan 2026 10:00:00 +0000"}
    b = {"id": "2", "subject": "Re: Plán", "in_reply_to": "<a@x>", "message_id": "<b@x>",
         "date": "Thu, 1 Jan 2026 11:00:00 +0000"}
    c = {"id": "3", "subject": "Odp: Plán", "references": "<a@x> <b@x>", "date": "Thu, 1 Jan 2026 12:00:00 +0000"}
    d = {"id": "4", "subject": "Jiné", "message_id": "<a@x>", "date": "Thu, 1 Jan 2026 13:00:00 +0000"}
    e = {"id": "5", "subject": "Bez hlaviček"}
    f = {"id": "6", "subject": "RE: bez hlaviček"}
    groups = [[m["id"] for m in g] for g in thread_groups([a, b, c, d, e, f])]
    assert ["1", "2", "3"] in groups
    assert ["4"] in groups, "a duplicated Message-ID never pulls in an unrelated subject"
    assert sorted(["5", "6"]) == sorted(next(g for g in groups if "5" in g))
    assert normalized_subject("Re: Fwd: RE[2]: Ahoj") == "ahoj"


def test_text_finder_finds_wraps_and_reports(wx_app):
    frame = wx.Frame(None)
    ctrl = wx.TextCtrl(frame, value="první řádek\ndruhý Řádek s textem\ntřetí", style=wx.TE_MULTILINE)
    said = []
    finder = TextFinder()
    finder.term = "řádek"
    assert finder.find_next(ctrl, said.append, from_start=True) and said[-1] == "Nalezeno na řádku 1."
    assert finder.find_next(ctrl, said.append) and said[-1] == "Nalezeno na řádku 2."
    assert finder.find_next(ctrl, said.append) and "od začátku" in said[-1]
    finder.term = "nic"
    assert not finder.find_next(ctrl, said.append) and "nebyl nalezen" in said[-1]
    frame.Destroy()


def test_shortcut_help_lists_active_shortcuts_only():
    reg = ActionRegistry()
    text = shortcut_help_text(reg)
    assert "Ctrl+N — Nová zpráva" in text and "F5" in text
    assert "G —" not in text, "single letters are off by default"
    reg.get("view.toggle_threads").single_letter_enabled = True
    reg.safe_single_letter = False
    assert "G — Seskupovat do konverzací" in shortcut_help_text(reg)


# --- main window ----------------------------------------------------------------

def test_sort_filter_and_direction(win):
    w, _core, _ = win
    assert subjects(w) == ["S3", "S2", "S1"], "newest first by default"
    w.on_action("view.sort_size")
    assert subjects(w) == ["S3", "S2", "S1"] and "velikosti, sestupně" in status(w)
    w.on_action("view.sort_descending")
    assert subjects(w) == ["S1", "S2", "S3"]
    w.on_action("view.filter_unread")
    assert subjects(w) == ["S1", "S3"] and "Zobrazeno 2 z 3" in status(w)
    w.on_action("view.filter_starred")
    assert subjects(w) == ["S1"]
    w.on_action("view.filter_attachments")
    assert subjects(w) == ["S2"] and "doplňuje postupně při synchronizaci" in status(w)
    w.on_action("view.filter_all")
    assert len(w.messages) == 3
    # New mail keeps the chosen order and filter.
    w.on_action("view.filter_unread")
    w._merge_incoming_messages([msg(4)])
    assert subjects(w) == ["S1", "S3", "S4"]


def test_threads_and_compact_rows_keep_meaning(win):
    w, _core, _ = win
    w.all_messages[0]["message_id"] = "<s3@x>"
    w.all_messages[1]["in_reply_to"] = "<s3@x>"
    w.on_action("view.toggle_threads")
    assert any("(konverzace 1 z 2)" in w.list_messages.OnGetItemText(i, 2) for i in range(len(w.messages)))
    w.on_action("view.compact_braille")
    row = w.messages.index(next(m for m in w.messages if m["subject"] == "S1"))
    assert w.list_messages.OnGetItemText(row, 1) == "Eva 1", "compact: name only"
    assert w.list_messages.OnGetItemText(row, 0) == "Nepřečteno, s hvězdičkou", "states are unchanged and spelled out"
    assert w.GetMenuBar().items_by_action["view.compact_braille"][0].IsChecked()


def test_status_bar_toggle(win):
    w, _core, _ = win
    w.on_action("view.toggle_statusbar")
    assert not w.GetStatusBar().IsShown()
    w.on_action("view.toggle_statusbar")
    assert w.GetStatusBar().IsShown()


def test_find_in_preview_and_links(win, monkeypatch):
    w, core, _ = win
    w.txt_preview.SetValue("Dobrý den, faktura je na https://firma.cz/f.")
    monkeypatch.setattr(main_actions.TextFinder, "find",
                        lambda self, parent, ctrl, announce: (setattr(self, "term", "faktura"), self.find_next(ctrl, announce, True)))
    w.on_action("edit.find_in_msg")
    assert status(w) == "Nalezeno na řádku 1."
    shown = []

    class Links(FakeDialog):
        copied = None

        def __init__(self, parent, links, core=None):
            shown.append(links)

    monkeypatch.setattr(main_actions, "LinkListDialog", Links)
    w.on_action("view.extract_links")
    assert shown == [["https://firma.cz/f"]]
    w.txt_preview.SetValue("bez odkazů")
    w.on_action("view.extract_links")
    assert "žádné odkazy" in status(w)


def test_source_and_save_as_use_the_server_copy(win, monkeypatch):
    w, core, _ = win
    w.list_messages.Select(0)
    core.get_message_source.return_value = "Subject: S3\r\n\r\ntext"
    monkeypatch.setattr(main_actions, "ReadOnlyTextDialog", FakeDialog)
    w.on_action("view.raw_source")
    core.get_message_source.assert_called_once_with(f"{ACCT}:INBOX:3")
    assert FakeDialog.shown[-1][0][2] == "Subject: S3\r\n\r\ntext"

    monkeypatch.setattr(wx, "FileDialog", FakeDialog)
    w.on_action("file.save_as")
    core.save_message_source.assert_called_once_with(f"{ACCT}:INBOX:3", "C:/tmp/zprava.eml")
    assert "uložena do souboru" in status(w)

    core.get_message_source.side_effect = CoreError("NETWORK_UNAVAILABLE", "app.offline")
    w.on_action("view.raw_source")
    assert "offline" in status(w)


def test_open_eml_opens_a_local_reader(win, monkeypatch):
    w, core, _ = win
    monkeypatch.setattr(wx, "FileDialog", FakeDialog)
    core.open_eml_file.return_value = json.dumps({"subject": "Ze souboru", "sender": "Eva", "body": "text",
                                                   "attachments": []})
    opened = []
    monkeypatch.setattr(w, "open_message_reader", lambda m: opened.append(m))
    w.on_action("file.open_eml")
    assert opened[0]["local_only"] is True and opened[0]["eml_path"] == "C:/tmp/zprava.eml"
    core.open_eml_file.side_effect = CoreError("ATTACHMENT_BLOCKED", "eml.too_large")
    boxes = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: boxes.append(a[0]))
    w.on_action("file.open_eml")
    assert "příliš velký" in boxes[-1]


def test_mark_all_read_reports_partial_failure(win):
    w, core, _ = win
    core.change_message_flag.side_effect = lambda mid, flag, value: (_ for _ in ()).throw(RuntimeError()) if mid.endswith(":3") else "done"
    w.on_action("msg.mark_all_read")
    assert "Označeno jako přečtené: 1" in status(w) and "Nepodařilo se: 1" in status(w)
    assert next(m for m in w.all_messages if m["uid"] == 1)["status"] == "Přečteno"
    assert next(m for m in w.all_messages if m["uid"] == 3)["is_read"] is False, "the refused one is put back"


def test_spam_needs_a_real_junk_folder(win):
    w, core, _ = win
    w.list_messages.Select(0)
    w.on_action("msg.mark_spam")
    assert "nebyla nalezena složka nevyžádané pošty" in status(w)
    core.move_message.assert_not_called()
    core.list_folders.return_value = json.dumps([{"remote_name": "Spam", "special_use": "\\Junk"}])
    core.move_message.return_value = json.dumps({"outcome": "done"})
    w.on_action("msg.mark_spam")
    core.move_message.assert_called_once_with(f"{ACCT}:INBOX:3", "Spam", False)
    w.on_action("msg.not_spam")
    assert "není ve složce nevyžádané pošty" in status(w)


def test_add_sender_to_contacts(win):
    w, core, _ = win
    w.list_messages.Select(0)
    w.on_action("msg.add_sender_contact")
    core.execute.assert_called_with("contact.create", json.dumps({"email_address": "eva3@firma.cz", "display_name": "Eva 3"}))


def test_new_folder_is_created_on_the_server_and_shown(win, monkeypatch):
    w, core, _ = win
    monkeypatch.setattr(wx, "TextEntryDialog", FakeDialog)
    core.create_folder.return_value = json.dumps({"remote_name": "Projekty", "display_name": "Projekty"})
    w.on_action("folder.new")
    core.create_folder.assert_called_once_with(ACCT, "Projekty", None)
    node = w._account_tree_node(ACCT)
    labels = []
    child, cookie = w.tree_folders.GetFirstChild(node)
    while child.IsOk():
        labels.append(w.tree_folders.GetItemText(child))
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    assert "Projekty" in labels


def test_empty_trash_confirms_with_count_and_account(win, monkeypatch):
    w, core, _ = win
    asked = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: asked.append(a[0]) or wx.NO)
    core.trash_status.return_value = json.dumps({"messages": 12, "remote_name": "Trash"})
    w.on_action("tools.empty_trash")
    assert "12 zpráv" in asked[-1] and "jan@seznam.cz" in asked[-1]
    core.empty_trash.assert_not_called()
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.YES)
    core.empty_trash.return_value = 12
    w.on_action("tools.empty_trash")
    core.empty_trash.assert_called_once_with(ACCT)
    assert "trvale smazáno 12 zpráv" in status(w)


def test_db_maintenance_reports_verified_backup(win):
    w, core, boxes = win
    core.maintain_database.return_value = json.dumps({"backup_path": "C:/data/backups/easymail-1.db", "counts": {}})
    w.on_action("tools.db_maintenance")
    assert "Ověřená šifrovaná záloha: C:/data/backups/easymail-1.db" in boxes[-1]
    core.maintain_database.side_effect = CoreError("STORAGE_CORRUPT", "backup.verification_failed")
    w.on_action("tools.db_maintenance")
    assert "nebyla změněna" in boxes[-1]


def test_offline_toggle(win):
    w, core, _ = win
    w.on_action("app.offline_toggle")
    core.set_offline.assert_called_with(True)
    assert w.GetStatusBar().GetStatusText(1) == "Offline"
    core.is_offline.return_value = True
    w.on_action("app.offline_toggle")
    core.set_offline.assert_called_with(False)
    core.execute.assert_called_with("sync.all")


def test_help_dialogs(win, monkeypatch):
    w, _core, _ = win
    monkeypatch.setattr(main_actions, "ReadOnlyTextDialog", FakeDialog)
    monkeypatch.setattr(main_actions, "AudioTestDialog", FakeDialog)
    w.on_action("help.shortcuts")
    assert "Ctrl+N" in FakeDialog.shown[-1][0][2]
    w.on_action("help.audio_test")
    assert len(FakeDialog.shown) == 2


# --- reader window ---------------------------------------------------------------

def test_reader_shortcuts_come_from_the_registry(wx_app):
    r = MessageReaderWindow(None, msg(1, body="Text https://firma.cz"), core=MagicMock())
    try:
        handlers = r.reader_action_handlers()
        assert {"edit.find_in_msg", "msg.forward", "view.raw_source", "file.save_as", "file.print"} <= set(handlers)
    finally:
        r.Destroy()


def test_eml_reader_never_contacts_the_server(wx_app, monkeypatch):
    core = MagicMock()
    m = {"id": "eml:C:/x.eml", "local_only": True, "eml_path": "C:/x.eml", "subject": "Ze souboru",
         "body": "Obsah", "attachments": [{"index": 0, "filename": "a.pdf", "size": 4}]}
    r = MessageReaderWindow(None, m, core=core)
    try:
        core.execute.assert_not_called()
        assert "ze souboru" in r.lbl_security.GetLabel()
        r.toggle_read_state()
        core.execute.assert_not_called()
        monkeypatch.setattr(reader_window.threading, "Thread", InlineThread)
        monkeypatch.setattr(reader_window.wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
        monkeypatch.setattr(reader_window.wx, "FileDialog", FakeDialog)
        core.save_eml_attachment.return_value = "C:/tmp/a.pdf"
        r.list_attachments.SetSelection(0)
        r.on_save_attachment(None)
        core.save_eml_attachment.assert_called_once_with("C:/x.eml", 0, "C:/tmp/zprava.eml")
        core.save_message_attachment.assert_not_called()
    finally:
        r.Destroy()


class _Sel:
    def __init__(self, index):
        self.index = index

    def GetIndex(self):
        return self.index


def _row(w, uid):
    return next(i for i, m in enumerate(w.messages) if m["uid"] == uid)


def test_viewing_a_message_marks_it_read_at_once_on_the_server_too(win):
    w, core, _ = win
    w.settings.values.update({"display.mark_read_on_view": True, "display.mark_read_delay": 0})
    w._user_selected_message = lambda: True
    core.change_message_flag.return_value = "done"
    core.get_message_body.return_value = None
    row = _row(w, 3)
    w.on_message_selected(_Sel(row))
    core.change_message_flag.assert_called_with(f"{ACCT}:INBOX:3", "seen", True)
    assert w.messages[row]["is_read"] is True
    assert w.list_messages.OnGetItemText(row, 0) == "Přečteno"


def test_with_a_delay_only_the_message_still_selected_is_marked(win):
    w, core, _ = win
    w.settings.values.update({"display.mark_read_on_view": True, "display.mark_read_delay": 2})
    w._user_selected_message = lambda: True
    core.change_message_flag.reset_mock()
    w.on_message_selected(_Sel(_row(w, 3)))
    assert w._mark_read_timer.IsRunning() and not core.change_message_flag.called
    w._mark_read_timer.Stop()
    w.list_messages.Select(_row(w, 1))  # moved on before the delay ran out
    w._mark_read_due()
    assert not any(c.args[0].endswith(":3") for c in core.change_message_flag.call_args_list)


def test_a_star_shows_at_once_and_a_refusal_puts_it_back(win):
    w, core, _ = win
    row = _row(w, 3)
    w.list_messages.Select(row)
    seen = {}

    def server(*_a):
        seen["shown_before_server"] = w.messages[row]["is_flagged"]
        raise RuntimeError("IMAP_CONFLICT")

    core.change_message_flag.side_effect = server
    w.toggle_current_flagged_state()
    assert seen["shown_before_server"] is True, "the list changes before the server answers"
    assert not w.messages[row].get("is_flagged") and "nepodařilo" in status(w)


def test_changes_from_another_device_reach_the_open_list(win):
    w, core, _ = win
    m3 = next(m for m in w.all_messages if m["uid"] == 3)
    m1 = next(m for m in w.all_messages if m["uid"] == 1)
    m1["flag_unconfirmed"] = True  # the user is changing this one right now
    w.on_server_flags_updated({"changed": [
        {"id": f"{ACCT}:INBOX:3", "is_read": True, "is_flagged": True},
        {"id": f"{ACCT}:INBOX:1", "is_read": True, "is_flagged": False}],
        "removed": [f"{ACCT}:INBOX:2"]})
    assert m3["is_read"] is True and m3["is_flagged"] is True and m3["status"] == "Přečteno"
    assert m1["is_read"] is False and m1["is_flagged"] is True, "a change in progress is not undone"
    assert [m["uid"] for m in w.messages if m["uid"] == 2] == [], "deleted elsewhere: gone from the list"


def test_synced_rows_bring_the_read_state_with_them(win):
    w, _core, _ = win
    m3 = next(m for m in w.all_messages if m["uid"] == 3)
    # A live header from the server carries IMAP flags only.
    w._merge_incoming_messages([{"uid": 3, "account_id": ACCT, "folder_role": "inbox", "subject": "S3",
                                 "sender": "Eva", "date": "", "flags": ["\\Seen", "\\Flagged"]}])
    assert m3["is_read"] is True and m3["is_flagged"] is True


def test_rows_the_application_selects_are_never_marked_read(win):
    w, core, _ = win
    w.settings.values.update({"display.mark_read_on_view": True, "display.mark_read_delay": 0})
    core.change_message_flag.reset_mock()
    # Folder opened / sync batch: the list selects its first row by itself.
    w._populate_message_list()
    w.on_message_selected(_Sel(_row(w, 3)))  # focus is not in the list either
    assert not core.change_message_flag.called
    assert all(m["is_read"] is False for m in w.all_messages if m["uid"] in (1, 3))
    assert next(m for m in w.all_messages if m["uid"] == 3)["status"] != "Přečteno"


def test_menu_ticks_show_offline_preview_sort_and_filter(win):
    w, core, _ = win
    bar = w.GetMenuBar()
    item = lambda aid: bar.items_by_action[aid][0]  # noqa: E731
    offline = item("app.offline_toggle")
    assert offline.IsCheckable() and item("view.toggle_preview").IsCheckable()
    assert item("view.sort_date").GetKind() == wx.ITEM_RADIO
    assert item("view.filter_all").GetKind() == wx.ITEM_RADIO

    core.is_offline.return_value = True  # switched by a shortcut or at start
    bar.refresh_checks()
    assert offline.IsChecked()
    w.on_action("view.sort_subject")
    w.on_action("view.filter_unread")
    bar.refresh_checks()
    assert item("view.sort_subject").IsChecked() and not item("view.sort_date").IsChecked()
    assert item("view.filter_unread").IsChecked() and not item("view.filter_all").IsChecked()
    w.on_action("view.toggle_preview")
    bar.refresh_checks()
    assert item("view.toggle_preview").IsChecked() == w.preview_visible

    # A failed switch never leaves a wrong tick.
    core.is_offline.return_value = False
    core.set_offline.side_effect = RuntimeError("x")
    offline.Check(True)  # what wx does on click
    bar._dispatch("app.offline_toggle")
    assert not offline.IsChecked()


def test_f8_hides_and_shows_the_preview_again_and_again(win):
    w, core, _ = win
    for _ in range(3):
        w.on_action("view.toggle_preview")
        assert not w.preview_visible and not w.splitter_vertical.IsSplit()
        assert status(w) == "Náhled zprávy skryt"
        w.on_action("view.toggle_preview")
        assert w.preview_visible and w.splitter_vertical.IsSplit()
        assert w.splitter_vertical.GetWindow2() is w.preview_panel
        assert w.GetMenuBar().items_by_action["view.toggle_preview"][0].IsChecked()


def test_attachments_are_spelled_out_in_the_row(win):
    w, _core, _ = win
    assert w.list_messages.OnGetItemText(_row(w, 2), 0) == "Přečteno, s přílohou"
    assert "příloh" not in w.list_messages.OnGetItemText(_row(w, 3), 0)


def test_new_synced_mail_shows_its_attachment_at_once(win):
    w, _core, _ = win
    w._merge_incoming_messages([{"uid": 9, "account_id": ACCT, "folder_role": "inbox", "subject": "Faktura",
                                 "sender": "Eva", "date": "", "flags": [],
                                 "content_type": "multipart/mixed; boundary=x"}])
    w._merge_incoming_messages([{"uid": 10, "account_id": ACCT, "folder_role": "inbox", "subject": "Text",
                                 "sender": "Eva", "date": "", "flags": [],
                                 "content_type": "multipart/alternative; boundary=y"}])
    assert w.list_messages.OnGetItemText(_row(w, 9), 0) == "Nepřečteno, s přílohou"
    assert w.list_messages.OnGetItemText(_row(w, 10), 0) == "Nepřečteno"


def test_reading_the_body_corrects_the_estimate(win):
    w, _core, _ = win
    m3 = next(m for m in w.all_messages if m["uid"] == 3)
    w._on_body_fetched_direct(m3["id"], "Text", [{"filename": "smlouva.pdf", "size": 10}])
    assert m3["has_attachments"] is True and w.list_messages.OnGetItemText(_row(w, 3), 0).endswith("s přílohou")
    m2 = next(m for m in w.all_messages if m["uid"] == 2)
    w._on_body_fetched_direct(m2["id"], "Text", [])
    assert m2["has_attachments"] is False


def test_columns_can_be_chosen_and_ordered_and_are_remembered(win):
    w, core, _ = win
    lst = w.list_messages
    assert [lst.GetColumn(i).GetText() for i in range(lst.GetColumnCount())] == \
        ["", "Od", "Předmět", "Datum", "Velikost"], "no \"Stav\" before the state on every row"
    row = _row(w, 3)
    w.set_list_columns(["subject", "sender", "status"])
    assert [lst.GetColumn(i).GetText() for i in range(lst.GetColumnCount())] == ["Předmět", "Od", ""]
    assert lst.OnGetItemText(row, 0) == "S3" and lst.OnGetItemText(row, 2) == "Nepřečteno"
    assert "Sloupce seznamu: Předmět, Od, Stav." in status(w)
    saved = json.loads(core.save_settings.call_args[0][0])
    assert saved["display.list_columns"] == ["subject", "sender", "status"]

    w.toggle_list_column("recipients")
    assert lst.columns[-1] == "recipients" and "Komu zobrazen na konci" in status(w)
    w.toggle_list_column("subject")
    assert "subject" not in lst.columns
    for key in list(lst.columns)[:-1]:
        w.toggle_list_column(key)
    w.toggle_list_column(lst.columns[0])
    assert len(lst.columns) == 1 and "Alespoň jeden sloupec" in status(w)
    w.set_list_columns(None)
    assert lst.columns == ["status", "sender", "subject", "date", "size"]


def test_sent_mail_shows_the_sender_when_recipients_have_their_own_column(win):
    w, _core, _ = win
    item = w._prepare_messages([{"uid": 5, "account_id": ACCT, "folder_role": "sent", "subject": "Nabídka",
                                 "sender": "Jan <jan@seznam.cz>", "recipients": "Eva <eva@firma.cz>",
                                 "date": "", "flags": ["\\Seen"]}], None, ("sent", ACCT, ""))
    assert item, "the sent row belongs to the Sent view"
    lst = w.list_messages
    lst.set_columns(["sender", "subject"])
    assert lst.cell_text(item[0], "sender").startswith("Komu: Eva")
    lst.set_columns(["sender", "recipients"])
    assert lst.cell_text(item[0], "sender") == "Jan <jan@seznam.cz>"
    assert lst.cell_text(item[0], "recipients") == "Eva <eva@firma.cz>"


def test_stored_columns_are_validated():
    from easymail.settings import Settings

    assert Settings({"display.list_columns": ["date", "x", "date", "subject"]}).get("display.list_columns") == \
        ["date", "subject"]
    assert Settings({"display.list_columns": []}).get("display.list_columns") == \
        ["status", "sender", "subject", "date", "size"]
    assert Settings().get("display.list_columns") is not Settings().get("display.list_columns")


def test_columns_dialog_moves_hides_and_resets(wx_app):
    from easymail.ui.columns_dialog import ColumnsDialog

    dlg = ColumnsDialog(None, ["status", "sender", "subject"])
    try:
        assert dlg.chosen() == ["status", "sender", "subject"]
        dlg.list.SetSelection(2)
        dlg.move(-1)
        assert dlg.chosen() == ["status", "subject", "sender"] and "pozice 2 z 7" in dlg.lbl_state.GetLabel()
        dlg.list.SetSelection(0)
        dlg.move(-1)
        assert "na kraji" in dlg.lbl_state.GetLabel()
        dlg.list.Check(dlg.order.index("date"), True)
        assert dlg.chosen() == ["status", "subject", "sender", "date"]
        dlg.reset()
        assert dlg.chosen() == ["status", "sender", "subject", "date", "size"]
    finally:
        dlg.Destroy()


def test_list_context_menu_offers_message_actions_and_columns(win, monkeypatch):
    w, _core, _ = win
    w.list_messages.Select(_row(w, 3))
    seen = {}

    def popup(menu, *_a):
        seen["items"] = [i.GetItemLabelText() for i in menu.GetMenuItems()]
        sub = next(i.GetSubMenu() for i in menu.GetMenuItems() if i.GetSubMenu())
        seen["columns"] = [(i.GetItemLabelText(), i.IsChecked() if i.IsCheckable() else None)
                           for i in sub.GetMenuItems() if not i.IsSeparator()]
        return True

    monkeypatch.setattr(w.list_messages, "PopupMenu", popup)
    w.on_message_list_context_menu(None)
    assert "Odpovědět" in seen["items"] and "Sloupce" in seen["items"]
    assert ("Komu", False) in seen["columns"] and ("Předmět", True) in seen["columns"]
    assert ("Uspořádat sloupce...", None) in seen["columns"]


def test_new_mail_plays_the_chosen_sound_once_per_sync(win, monkeypatch):
    w, _core, _ = win
    played = []
    monkeypatch.setattr(main_window.sounds, "play", lambda kind="mail": played.append(kind) or True)
    w._last_new_mail_sound = -1e9
    w.settings.values.update({"general.new_mail_sound": True, "general.new_mail_sound_kind": "notify"})
    w.handle_backend_event(type("E", (), {"event_type": "mail.new", "payload": {"count": 2}, "account_id": None})())
    w.on_new_mail({"count": 1})  # next batch of the same sync
    assert played == ["notify"]
    w._last_new_mail_sound = -1e9
    w.settings.values["general.new_mail_sound"] = False
    w.on_new_mail({"count": 3})
    assert played == ["notify"], "switched off: silent"
    w.settings.values["general.new_mail_sound"] = True
    w.on_new_mail({"count": 0})
    assert played == ["notify"], "nothing new: silent"


def test_sound_helper_never_raises(monkeypatch):
    from easymail.ui import sounds

    assert sounds.play("beep") is True
    monkeypatch.setattr(sounds.wx, "Bell", lambda: (_ for _ in ()).throw(RuntimeError("no audio")))
    assert sounds.play("beep") is False


def test_each_account_has_its_own_inbox_view(win):
    w, core, _ = win
    other = "acc:eva@gmail.com"
    w._add_account_to_tree({"id": other, "email_address": "eva@gmail.com", "display_name": "Eva"})
    w.show_folder_view("inbox", other)
    assert w._current_folder_id == f"{other}:INBOX"
    # Live headers of another account's inbox are not mixed in.
    w._merge_incoming_messages([
        {"uid": 50, "account_id": ACCT, "folder_role": "inbox", "subject": "Jan", "sender": "x", "date": "", "flags": []},
        {"uid": 60, "account_id": other, "folder_role": "inbox", "subject": "Eva", "sender": "y", "date": "", "flags": []},
    ])
    assert [m["subject"] for m in w.all_messages] == ["Eva"]
    assert "Doručená pošta (eva@gmail.com)" in w._view_label()


def test_f8_is_remembered_and_applied_at_start(win):
    w, core, _ = win
    w.on_action("view.toggle_preview")
    assert json.loads(core.save_settings.call_args[0][0])["display.show_preview"] is False
    w.on_action("view.toggle_preview")
    assert json.loads(core.save_settings.call_args[0][0])["display.show_preview"] is True
    # Start-up with the stored "hidden": applied without saving again.
    core.save_settings.reset_mock()
    w.settings.values["display.show_preview"] = False
    w.apply_settings(changed=["display.show_preview"])
    assert not w.preview_visible and not core.save_settings.called


def test_status_bar_choice_is_remembered_and_applied_at_start(win):
    w, core, _ = win
    w.on_action("view.toggle_statusbar")
    assert not w.GetStatusBar().IsShown()
    assert json.loads(core.save_settings.call_args[0][0])["display.show_status_bar"] is False
    w.on_action("view.toggle_statusbar")
    assert json.loads(core.save_settings.call_args[0][0])["display.show_status_bar"] is True
    core.save_settings.reset_mock()
    w.settings.values["display.show_status_bar"] = False
    w.apply_settings(changed=["display.show_status_bar"])
    assert not w.GetStatusBar().IsShown() and not core.save_settings.called
    w.toggle_status_bar(remember=False)  # back for the other tests


def test_compact_braille_choice_is_remembered_and_applied_at_start(win):
    w, core, _ = win
    w.on_action("view.compact_braille")
    assert w.list_messages.compact
    assert json.loads(core.save_settings.call_args[0][0])["display.compact_braille"] is True
    w.on_action("view.compact_braille")
    assert json.loads(core.save_settings.call_args[0][0])["display.compact_braille"] is False
    core.save_settings.reset_mock()
    w.settings.values["display.compact_braille"] = True
    w.apply_settings(changed=["display.compact_braille"])
    assert w.list_messages.compact and not core.save_settings.called


def test_sort_order_and_threads_are_remembered_but_not_the_filter(win):
    w, core, _ = win
    saved = lambda: json.loads(core.save_settings.call_args[0][0])  # noqa: E731
    w.on_action("view.sort_subject")
    assert saved()["display.sort_key"] == "subject"
    w.on_action("view.sort_descending")
    assert saved()["display.sort_descending"] is False
    w.on_action("view.toggle_threads")
    assert saved()["display.threads"] is True
    core.save_settings.reset_mock()
    w.on_action("view.filter_unread")
    assert not core.save_settings.called, "a filter is never remembered: it would hide mail after a restart"

    # Start-up with stored values: applied, ticks follow, nothing saved again.
    w.settings.values.update({"display.sort_key": "size", "display.sort_descending": True, "display.threads": False})
    w.apply_settings(changed=["display.sort_key", "display.sort_descending", "display.threads"])
    assert (w._sort_key, w._sort_descending, w._threads) == ("size", True, False)
    assert w.GetMenuBar().items_by_action["view.sort_size"][0].IsChecked()
    assert not core.save_settings.called


class _Act:
    def __init__(self, item):
        self.item = item

    def GetItem(self):
        return self.item


def test_enter_on_a_folder_opens_it_at_once_and_goes_to_the_messages(win, monkeypatch):
    w, _core, _ = win
    opened = []
    monkeypatch.setattr(w, "on_folder_selected", lambda ev: opened.append(w.tree_folders.GetItemText(ev.GetItem())))
    monkeypatch.setattr(w.list_messages, "SetFocus", lambda: opened.append("focus:list"))
    account = w._account_tree_node(ACCT)
    sent, _cookie = w.tree_folders.GetFirstChild(account)
    sent = w.tree_folders.GetNextSibling(sent)  # Odeslaná pošta
    w.tree_folders.SelectItem(sent)  # the selection delay starts
    w.on_tree_item_activated(_Act(sent))
    assert opened == ["Odeslaná pošta", "focus:list"], "opened without waiting, then the list"
    assert not w._folder_select_timer.IsRunning()
    assert status(w).startswith("Seznam zpráv:")
    # Enter on the folder already open: just the list.
    opened.clear()
    w.on_tree_item_activated(_Act(sent))
    assert opened == ["focus:list"]


FAIL_AUTH = {"verdict": "fail", "short_cs": "POZOR: odesílatel neověřen",
             "text_cs": "Pozor: doména v adrese odesílatele (firma.cz) tuto zprávu nepotvrdila (DMARC selhal)."}
PASS_AUTH = {"verdict": "pass", "short_cs": "Odesílatel ověřen",
             "text_cs": "Odesílatel ověřen: doména firma.cz potvrdila, že zprávu odeslala (DMARC)."}


def test_sender_authentication_is_shown_and_a_failure_announced(win):
    w, core, _ = win
    row = _row(w, 3)
    w.list_messages.Select(row)
    m3 = w.messages[row]
    # The body arrives with the provider's result: a failure is announced.
    w.handle_backend_event(type("E", (), {"event_type": "message.body_loaded", "account_id": ACCT, "payload": {
        "message_id": m3["id"], "text_body": "Text", "attachments": [], "authentication": FAIL_AUTH}})())
    assert m3["authentication"]["verdict"] == "fail"
    assert w.txt_preview_headers.GetLabel().endswith("| POZOR: odesílatel neověřen")
    assert "DMARC selhal" in status(w)


def test_cached_messages_show_the_stored_result(win):
    w, core, _ = win
    m1 = next(m for m in w.all_messages if m["uid"] == 1)
    core.get_cached_message_body.return_value = "Uložený text"
    core.get_message_authentication.return_value = json.dumps(PASS_AUTH)
    w._request_message_body(m1)
    assert m1["authentication"]["verdict"] == "pass"
    w._show_preview_headers(m1)
    assert w.txt_preview_headers.GetLabel().endswith("| Odesílatel ověřen")


def test_reader_window_explains_the_result(wx_app):
    from easymail.ui.reader_window import MessageReaderWindow

    core = MagicMock()
    core.get_message_authentication.return_value = json.dumps(PASS_AUTH)
    core.get_cached_message_body.return_value = "Text"
    r = MessageReaderWindow(None, {"id": "m1", "subject": "S", "sender": "Eva <eva@firma.cz>", "date": ""}, core=core)
    try:
        assert r.lbl_security.GetLabel().startswith("Odesílatel ověřen: doména firma.cz")
        assert "šifrované spojení" in r.lbl_security.GetLabel()
        r.message["authentication"] = FAIL_AUTH
        r.show_authentication()
        assert r.lbl_security.GetLabel().startswith("Pozor:")
    finally:
        r.Destroy()


def test_idle_watches_signed_in_accounts_and_a_change_syncs_that_account(win, monkeypatch):
    w, core, _ = win
    monkeypatch.setattr(w, "_has_account_credential", lambda acct: True)
    w.settings.values["sync.idle"] = True
    w.handle_backend_event(type("E", (), {"event_type": "sync.completed", "payload": {}, "account_id": None})())
    core.start_idle.assert_called_with(ACCT)

    calls = []
    monkeypatch.setattr(main_window.wx, "CallLater", lambda ms, fn, *a: calls.append((ms, fn, a)) or MagicMock(
        IsRunning=lambda: False))
    w.handle_backend_event(type("E", (), {"event_type": "mailbox.changed", "account_id": ACCT,
                                          "payload": {"account_id": ACCT, "folder": "INBOX", "changes": ["exists"]}})())
    assert calls and calls[0][0] == w.IDLE_SYNC_DELAY_MS
    calls[0][1](*calls[0][2])  # the delay ran out
    cmd, params = core.execute.call_args[0]
    assert cmd == "sync.account" and json.loads(params) == {"account_id": ACCT}

    # Switched off in the settings: every watcher stops; off: nothing starts.
    w.settings.values["sync.idle"] = False
    w.apply_settings(changed=["sync.idle"])
    core.stop_idle.assert_called_with()
    core.start_idle.reset_mock()
    w.ensure_idle()
    assert not core.start_idle.called


def test_manual_lists_chapters_with_the_current_shortcuts(wx_app):
    import re as _re

    from easymail.actions.registry import get_default_registry
    from easymail.help_text import CHAPTERS, chapters
    from easymail.ui.manual_dialog import ManualDialog

    registry = get_default_registry()
    text = "\n".join(t for _title, t in chapters(registry))
    assert "Nová zpráva (Ctrl+N)" in text and "Odeslat a přijmout vše (F5)" in text
    leftover = _re.findall(r"\[[a-z_]+\.[a-z_]+\]", text)
    assert not leftover, f"every [action] is a real action: {leftover}"
    # One line per paragraph: no break inside a sentence on a Braille display.
    first_chapter = chapters(registry)[0][1]
    assert "obrazovky (NVDA, JAWS, Předčítání, Orca) a s braillskými řádky." in first_chapter
    assert all(not p.startswith(" ") for p in first_chapter.split("\n"))
    # A changed shortcut shows in the manual.
    registry.get("msg.new").current_shortcut = "Ctrl+Alt+N"
    try:
        assert "Nová zpráva (Ctrl+Alt+N)" in "".join(t for _x, t in chapters(registry))
    finally:
        registry.get("msg.new").current_shortcut = "Ctrl+N"
    dlg = ManualDialog(None, registry)
    try:
        assert dlg.list.GetCount() == len(CHAPTERS)
        dlg.list.SetSelection(3)
        dlg.show(3)
        assert dlg.text.GetValue().startswith(CHAPTERS[3][0])
    finally:
        dlg.Destroy()


def test_manual_is_in_the_help_menu(win):
    w, _core, _ = win
    item = w.GetMenuBar().items_by_action["help.manual"][0]
    assert item.GetItemLabelText().startswith("Uživatelská příručka")
    assert "Shift+F1" in item.GetItemLabel()


def test_attachment_column_can_be_read_first(win):
    w, core, _ = win
    lst = w.list_messages
    w.set_list_columns(["attachments", "sender", "subject", "status"])
    assert lst.GetColumn(0).GetText() == "Příloha"
    row_with, row_without = _row(w, 2), _row(w, 3)  # message 2 has an attachment
    assert lst.OnGetItemText(row_with, 0) == "s přílohou"
    assert lst.OnGetItemText(row_without, 0) == "", "no 'bez přílohy' on every row"
    assert lst.OnGetItemText(row_with, 3) == "Přečteno", "said once, not again in the state column"
    w.set_list_columns(None)
    assert lst.OnGetItemText(row_with, 0) == "Přečteno, s přílohou", "without the column the state says it"
