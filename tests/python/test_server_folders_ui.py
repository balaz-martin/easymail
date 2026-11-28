"""Trash, Junk and custom folders: on-demand sync and actions on real folder data (§4.3, §6.1, §10.2)."""

import json
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest
import wx

import easymail.ui.main_actions as main_actions
import easymail.ui.main_window as main_window
from easymail.ui.main_window import EasyMailMainWindow, folder_message_key, message_source_folder

ACCT = "acc:jan@seznam.cz"
TRASH = {"id": "f-trash", "remote_name": "Ko&AWE-", "display_name": "Koš", "special_use": "\\Trash"}
JUNK = {"id": "f-junk", "remote_name": "Spam", "display_name": "Spam", "special_use": "\\Junk"}
CUSTOM = {"id": "f-proj", "remote_name": "Projekty", "display_name": "Projekty", "special_use": None}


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
def win(wx_app, monkeypatch):
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.is_offline.return_value = False
    core.list_folders.return_value = json.dumps([TRASH, JUNK, CUSTOM])
    stored = {"f-trash": [], "f-junk": [], "f-proj": []}
    core.list_messages.side_effect = lambda fid, limit: json.dumps(stored.get(fid, [])[:limit])
    core.move_message.return_value = json.dumps({"outcome": "done"})
    core.delete_message.return_value = json.dumps({"outcome": "done"})
    w = EasyMailMainWindow(core=core)
    monkeypatch.setattr(main_window.threading, "Thread", InlineThread)
    monkeypatch.setattr(main_actions.threading, "Thread", InlineThread)
    monkeypatch.setattr(wx, "CallAfter", lambda fn, *a, **k: fn(*a, **k))
    boxes = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: boxes.append(a[0]) or wx.YES)
    w._add_account_to_tree({"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"})
    yield w, core, stored, boxes
    w.Destroy()


def row(folder, uid, **extra):
    base = {"id": f"{ACCT}:{folder_message_key(folder['remote_name'])}:{uid}", "uid": uid, "account_id": ACCT,
            "folder": folder["remote_name"], "subject": f"S{uid}", "sender": "Eva <eva@x.cz>",
            "date": "Thu, 19 Nov 2026 10:00:00 +0100", "status": "Nová"}
    base.update(extra)
    return base


def node_data(w, label):
    node = w._account_tree_node(ACCT)
    child, cookie = w.tree_folders.GetFirstChild(node)
    while child.IsOk():
        if w.tree_folders.GetItemText(child) == label:
            return w.tree_folders.GetItemData(child)
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    raise AssertionError(label)


def tree_item(w, label):
    node = w._account_tree_node(ACCT)
    child, cookie = w.tree_folders.GetFirstChild(node)
    while child.IsOk() and w.tree_folders.GetItemText(child) != label:
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    return child


def test_message_ids_match_the_core():
    assert folder_message_key("Ko&AWE-") == "M4b6f264157452d"
    assert message_source_folder({"id": f"{ACCT}:M4b6f264157452d:3", "folder": "Ko&AWE-"}) == "Ko&AWE-"


def test_custom_server_folders_appear_in_the_tree(win):
    w, _core, _, _ = win
    assert node_data(w, "Projekty")["remote_name"] == "Projekty"


def test_opening_trash_shows_stored_mail_and_syncs_that_folder_only(win):
    w, core, stored, _ = win
    stored["f-trash"] = [row(TRASH, 5), row(TRASH, 4)]
    w.on_folder_selected(_ev(w, "Koš"))
    assert w._view_role == "folder" and w._current_folder_id == "f-trash"
    core.list_messages.assert_called_once_with("f-trash", EasyMailMainWindow.FIRST_PAGE_SIZE)  # small: one page is all
    core.execute.assert_any_call("sync.folder", json.dumps({"account_id": ACCT, "folder": "Ko&AWE-"}))
    assert [m["uid"] for m in w.messages] == [5, 4]
    # Live headers of this folder merge; other folders' headers are ignored.
    w.handle_backend_event(SimpleNamespace(event_type="folder.synced", request_id="r", account_id=ACCT, payload=json.dumps({
        "account_id": ACCT, "has_more": False, "messages": [
            {"uid": 6, "uidvalidity": 1, "folder": "Ko&AWE-", "folder_role": "folder", "subject": "Nová v koši",
             "sender": "x", "date": "Thu, 19 Nov 2026 12:00:00 +0100"},
            {"uid": 7, "uidvalidity": 1, "folder": "INBOX", "folder_role": "inbox", "subject": "Doručená",
             "sender": "x", "date": "Thu, 19 Nov 2026 12:00:00 +0100"}]})))
    assert [m["uid"] for m in w.messages] == [6, 5, 4]
    assert w.messages[0]["id"] == f"{ACCT}:{folder_message_key('Ko&AWE-')}:6"
    assert "Koš" in w._view_label()


def _ev(w, label):
    item = tree_item(w, label)
    return SimpleNamespace(GetItem=lambda: item)


def test_delete_in_trash_is_a_confirmed_permanent_delete(win, monkeypatch):
    w, core, stored, _ = win
    stored["f-trash"] = [row(TRASH, 5)]
    w.on_folder_selected(_ev(w, "Koš"))
    w.list_messages.Select(0)
    asked = []
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: asked.append(a[0]) or wx.NO)
    w.delete_selected_message()
    assert asked and "trvale" in asked[0]
    core.delete_message.assert_not_called()
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: wx.YES)
    w.delete_selected_message()
    core.delete_message.assert_called_once_with(f"{ACCT}:{folder_message_key('Ko&AWE-')}:5", True)
    assert w.messages == []


def test_not_spam_moves_back_to_inbox_from_junk(win):
    w, core, stored, _ = win
    stored["f-junk"] = [row(JUNK, 8)]
    w.on_folder_selected(_ev(w, "Nevyžádaná pošta (Spam)"))
    w.list_messages.Select(0)
    w.on_action("msg.mark_spam")
    assert "už je v nevyžádané poště" in w.GetStatusBar().GetStatusText(0)
    w.on_action("msg.not_spam")
    core.move_message.assert_called_once_with(f"{ACCT}:{folder_message_key('Spam')}:8", "INBOX", False)
    assert w.messages == []


def test_custom_folder_opens_and_move_excludes_the_source(win, monkeypatch):
    w, core, stored, _ = win
    stored["f-proj"] = [row(CUSTOM, 1)]
    w.on_folder_selected(_ev(w, "Projekty"))
    assert [m["uid"] for m in w.messages] == [1]
    shown = {}

    class Dlg:
        def __init__(self, parent, is_copy=False, folders=None, source_remote_name=None):
            shown["source"] = source_remote_name
            self.selected_folder, self.selected_label = None, None

        def ShowModal(self):
            return wx.ID_CANCEL

        def Destroy(self):
            pass

    monkeypatch.setattr(main_window, "MoveMessageDialog", Dlg)
    w.list_messages.Select(0)
    w.move_selected_message()
    assert shown["source"] == "Projekty"


def test_missing_trash_is_explained_not_shown_as_empty(win):
    w, core, _, _ = win
    core.list_folders.return_value = json.dumps([CUSTOM])
    # The sync reports the server's folders: the cached folder records are dropped.
    w.handle_backend_event(SimpleNamespace(event_type="folder.synced", request_id=None, account_id=ACCT,
                                           payload=json.dumps({"account_id": ACCT, "folders": [CUSTOM]})))
    w.on_folder_selected(_ev(w, "Koš"))
    assert w._view_role == "unsynced"
    assert "nebyl nalezen koš" in w.txt_preview_headers.GetLabel()
    core.execute.assert_not_called()


def test_offline_shows_cache_without_contacting_the_server(win):
    w, core, stored, _ = win
    core.is_offline.return_value = True
    stored["f-proj"] = [row(CUSTOM, 2)]
    w.on_folder_selected(_ev(w, "Projekty"))
    assert [m["uid"] for m in w.messages] == [2]
    assert not any(c.args and c.args[0] == "sync.folder" for c in core.execute.call_args_list)


def folder_syncs(core):
    return [c.args[1] for c in core.execute.call_args_list if c.args and c.args[0] == "sync.folder"]


def test_f5_and_periodic_sync_also_refresh_the_open_folder(win):
    w, core, stored, _ = win
    w.on_folder_selected(_ev(w, "Projekty"))
    core.execute.reset_mock()
    w.on_action("sync.all")
    # One sync.all; the open folder rides along in the same connection.
    calls = [c.args for c in core.execute.call_args_list]
    assert [c[0] for c in calls] == ["sync.all"]
    assert json.loads(calls[0][1]) == {"extra_folders": {ACCT: ["Projekty"]}}
    assert "a složky Projekty" in w.GetStatusBar().GetStatusText(0)
    w.accounts = [{"id": ACCT}]
    w._on_periodic_sync()
    assert len(core.execute.call_args_list) == 2 and folder_syncs(core) == []


def test_inbox_view_sync_adds_no_folder_sync(win):
    w, core, _, _ = win
    w.show_folder_view("inbox")
    core.execute.reset_mock()
    w.on_action("sync.all")
    assert [c.args for c in core.execute.call_args_list] == [("sync.all",)], "no extra folder for the inbox view"


def test_failed_or_offline_sync_starts_no_folder_sync(win):
    w, core, _, _ = win
    w.on_folder_selected(_ev(w, "Projekty"))
    core.execute.reset_mock()
    core.execute.side_effect = RuntimeError("NETWORK_UNAVAILABLE: app.offline")
    w.on_action("sync.all")
    assert folder_syncs(core) == []
    core.execute.side_effect = None
    core.is_offline.return_value = True
    assert w.sync_open_folder() is False


def tree_children(w, node):
    out = {}
    child, cookie = w.tree_folders.GetFirstChild(node)
    while child.IsOk():
        out[w.tree_folders.GetItemText(child)] = child
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    return out


def test_nested_folders_follow_the_server_hierarchy(wx_app, monkeypatch):
    folders = [
        {"id": "i", "remote_name": "INBOX", "display_name": "INBOX", "special_use": "\\Inbox", "parent_id": None},
        {"id": "t", "remote_name": "Trash", "display_name": "Trash", "special_use": "\\Trash", "parent_id": None},
        # Children listed before parents: order from the server must not matter.
        {"id": "a26", "remote_name": "INBOX.Archiv.2026", "display_name": "INBOX.Archiv.2026", "parent_id": "a"},
        {"id": "a", "remote_name": "INBOX.Archiv", "display_name": "INBOX.Archiv", "parent_id": "i", "selectable": False},
        {"id": "pe", "remote_name": "Projekty/E&AWE-", "display_name": "Projekty/Eš", "parent_id": "p"},
        {"id": "p", "remote_name": "Projekty", "display_name": "Projekty", "parent_id": None},
        {"id": "ts", "remote_name": "Trash/Staré", "display_name": "Trash/Staré", "parent_id": "t"},
        {"id": "o", "remote_name": "Osirelá/x", "display_name": "Osirelá/x", "parent_id": "neexistuje"},
    ]
    core = MagicMock()
    core.poll_events.return_value = []
    core.query.return_value = "[]"
    core.list_messages.return_value = "[]"
    core.is_offline.return_value = False
    core.list_folders.return_value = json.dumps(folders)
    w = EasyMailMainWindow(core=core)
    try:
        acct = w._add_account_to_tree({"id": ACCT, "email_address": "jan@seznam.cz", "display_name": "Jan"})
        top = tree_children(w, acct)
        assert "Projekty" in top and "Osirelá/x" in top, "unknown parent: shown under the account"
        assert "Eš" in tree_children(w, top["Projekty"])
        inbox = tree_children(w, top["Doručená pošta"])
        assert list(inbox) == ["Archiv (obsahuje jen podsložky)"]
        assert list(tree_children(w, inbox["Archiv (obsahuje jen podsložky)"])) == ["2026"]
        assert list(tree_children(w, top["Koš"])) == ["Staré"]
        # A \Noselect folder explains itself and is not synchronised.
        w.on_folder_selected(SimpleNamespace(GetItem=lambda: inbox["Archiv (obsahuje jen podsložky)"]))
        assert "jen podsložky" in w.txt_preview_headers.GetLabel()
        assert not any(c.args and c.args[0] == "sync.folder" for c in core.execute.call_args_list)
        # A nested selectable folder opens with its full server name.
        archiv = tree_children(w, inbox["Archiv (obsahuje jen podsložky)"])["2026"]
        w.on_folder_selected(SimpleNamespace(GetItem=lambda: archiv))
        core.execute.assert_any_call("sync.folder", json.dumps({"account_id": ACCT, "folder": "INBOX.Archiv.2026"}))
    finally:
        w.Destroy()


class NameDlg:
    def __init__(self, parent, prompt, *a, **k):
        NameDlg.prompt = prompt

    def ShowModal(self):
        return wx.ID_OK

    def GetValue(self):
        return "Nová"

    def Destroy(self):
        pass


def test_new_folder_inside_the_selected_folder_is_a_subfolder(win, monkeypatch):
    w, core, _, _ = win
    monkeypatch.setattr(wx, "TextEntryDialog", NameDlg)
    sub = {"id": "f-sub", "remote_name": "Projekty.Nov&AOE-", "display_name": "Projekty.Nová", "parent_id": "f-proj"}
    core.create_folder.return_value = json.dumps(sub)
    w.tree_folders.SelectItem(tree_item(w, "Projekty"))
    core.list_folders.return_value = json.dumps([TRASH, JUNK, CUSTOM, sub])
    w.on_action("folder.new")
    core.create_folder.assert_called_once_with(ACCT, "Nová", "Projekty")
    assert "podsložky ve složce Projekty" in NameDlg.prompt
    assert list(tree_children(w, tree_item(w, "Projekty"))) == ["Nová"]
    assert "ve složce Projekty" in w.GetStatusBar().GetStatusText(0)


def test_new_folder_on_the_account_or_inbox(win, monkeypatch):
    w, core, _, _ = win
    monkeypatch.setattr(wx, "TextEntryDialog", NameDlg)
    core.create_folder.return_value = json.dumps({"id": "x", "remote_name": "X", "display_name": "X"})
    w.tree_folders.SelectItem(w._account_tree_node(ACCT))
    w.on_action("folder.new")
    assert core.create_folder.call_args.args == (ACCT, "Nová", None)
    assert "nejvyšší úrovni" in NameDlg.prompt
    w.tree_folders.SelectItem(tree_item(w, "Doručená pošta"))
    w.on_action("folder.new")
    assert core.create_folder.call_args.args == (ACCT, "Nová", "INBOX")


def test_server_side_folders_appear_after_a_sync_without_restart(win):
    w, core, _, _ = win
    new = {"id": "f-new", "remote_name": "Faktury", "display_name": "Faktury", "parent_id": None}
    core.list_folders.return_value = json.dumps([TRASH, JUNK, CUSTOM, new])
    w.handle_backend_event(SimpleNamespace(event_type="folders.updated", request_id=None, account_id=ACCT,
                                           payload=json.dumps({"account_id": ACCT})))
    labels = list(tree_children(w, w._account_tree_node(ACCT)))
    assert "Faktury" in labels and labels.count("Projekty") == 1, "added once, existing nodes kept"


def removed(w, folders):
    w.handle_backend_event(SimpleNamespace(event_type="folders.removed", request_id=None, account_id=None,
                                           payload=json.dumps({"account_id": ACCT, "folders": folders})))


def test_removed_folder_disappears_and_the_user_is_told_what_went(win):
    w, core, _, boxes = win
    removed(w, [{"remote_name": "Projekty", "display_name": "Projekty", "cached_messages": 3, "rules": 1}])
    assert "Projekty" not in tree_children(w, w._account_tree_node(ACCT))
    text = w.GetStatusBar().GetStatusText(0)
    assert "Projekty už na serveru neexistuje" in text and "odebráno 3 uložených zpráv" in text
    assert "pravidla" in text and "Na serveru se nic nezměnilo" in text
    assert boxes == [], "a folder that is not open does not interrupt"
    assert "Koš" in tree_children(w, w._account_tree_node(ACCT)), "fixed nodes stay"


def test_open_removed_folder_is_closed_with_an_explanation(win):
    w, core, stored, boxes = win
    stored["f-proj"] = [row(CUSTOM, 1)]
    w.on_folder_selected(_ev(w, "Projekty"))
    assert w.messages
    removed(w, [{"remote_name": "Projekty", "display_name": "Projekty", "cached_messages": 1, "rules": 0}])
    assert w._view_role == "unsynced" and w.messages == []
    assert "byla na serveru smazána nebo přejmenována" in w.txt_preview_headers.GetLabel()
    assert boxes and "Projekty už na serveru neexistuje" in boxes[-1]


def test_removed_parent_keeps_still_listed_children_visible(win):
    w, core, _, _ = win
    child = {"id": "f-c", "remote_name": "Projekty/Dítě", "display_name": "Projekty/Dítě", "parent_id": "f-proj"}
    core.list_folders.return_value = json.dumps([TRASH, JUNK, CUSTOM, child])
    w.add_server_folders_to_tree(ACCT)
    assert "Dítě" in tree_children(w, tree_item(w, "Projekty"))
    # The server removed the parent; the core re-parented the child to the top level.
    core.list_folders.return_value = json.dumps([TRASH, JUNK, dict(child, parent_id=None)])
    removed(w, [{"remote_name": "Projekty", "display_name": "Projekty", "cached_messages": 0, "rules": 0}])
    w.handle_backend_event(SimpleNamespace(event_type="folders.updated", request_id=None, account_id=ACCT,
                                           payload=json.dumps({"account_id": ACCT})))
    assert "Projekty/Dítě" in tree_children(w, w._account_tree_node(ACCT))


def test_renamed_open_folder_stays_open_under_its_new_name(win):
    w, core, stored, _ = win
    stored["f-proj"] = [row(CUSTOM, 1)]
    w.on_folder_selected(_ev(w, "Projekty"))
    renamed = {"id": "f-arch", "remote_name": "Archiv", "display_name": "Archiv", "parent_id": None}
    core.list_folders.return_value = json.dumps([TRASH, JUNK, renamed])
    stored["f-arch"] = [row(renamed, 1)]
    w.handle_backend_event(SimpleNamespace(event_type="folders.renamed", request_id=None, account_id=None,
                                           payload=json.dumps({"account_id": ACCT, "renamed": [
                                               {"from": "Projekty", "to": "Archiv", "from_display": "Projekty",
                                                "to_display": "Archiv", "messages": 1, "rules": 2}]})))
    labels = list(tree_children(w, w._account_tree_node(ACCT)))
    assert "Projekty" not in labels and "Archiv" in labels
    assert w._view_role == "folder" and w._current_folder_id == "f-arch"
    assert [m["uid"] for m in w.messages] == [1], "cache moved, nothing downloaded again"
    text = w.GetStatusBar().GetStatusText(0)
    assert "přejmenována na Archiv" in text and "1 uložených zpráv" in text and "pravidel: 2" in text


def test_large_folder_shows_the_newest_page_first_and_keeps_the_selection(win):
    w, core, stored, _ = win
    page = EasyMailMainWindow.FIRST_PAGE_SIZE
    stored["f-proj"] = [row(CUSTOM, u) for u in range(page + 50, 0, -1)]
    shown = []
    real = w._on_background_messages_loaded

    def spy(incoming, generation=None, prepared=None, partial=False):
        real(incoming, generation, prepared, partial)
        shown.append((partial, len(w.messages), w.GetStatusBar().GetStatusText(0)))
        if partial:  # the user selects a message while the rest is loading
            w._current_selected_msg_id = w.messages[3]["id"]

    w._on_background_messages_loaded = spy
    w.on_folder_selected(_ev(w, "Projekty"))
    assert [c.args[1] for c in core.list_messages.call_args_list[-2:]] == [page, EasyMailMainWindow.FULL_LIST_LIMIT]
    assert shown[0][0] is True and shown[0][1] == page and "nejnovějších" in shown[0][2]
    assert shown[-1][0] is False and shown[-1][1] == page + 50 and "250 zpráv" in shown[-1][2]
    assert w.list_messages.GetFirstSelected() == 3, "selection survives the full load"


def test_work_for_a_folder_already_left_is_skipped(win):
    w, core, stored, _ = win
    stored["f-proj"] = [row(CUSTOM, u) for u in range(500, 0, -1)]
    calls = []

    def list_and_leave(fid, limit):
        calls.append(limit)
        w._list_generation += 1  # the user moved on while this page was read
        return json.dumps(stored.get(fid, [])[:limit])

    core.list_messages.side_effect = list_and_leave
    w.on_folder_selected(_ev(w, "Projekty"))
    assert calls == [EasyMailMainWindow.FIRST_PAGE_SIZE], "no full load for a folder that is no longer open"


def test_tree_opens_a_folder_only_when_the_selection_rests(win, monkeypatch):
    w, _core, _, _ = win
    later = []
    monkeypatch.setattr(main_window.wx, "CallLater", lambda ms, fn: later.append((ms, fn)) or SimpleNamespace(
        IsRunning=lambda: True, Restart=lambda ms: later.append((ms, "restart"))))
    opened = []
    monkeypatch.setattr(w, "on_folder_selected", lambda ev: opened.append(w.tree_folders.GetItemText(ev.GetItem())))
    trash, proj = tree_item(w, "Koš"), tree_item(w, "Projekty")
    w._on_tree_selection_changed(SimpleNamespace(GetItem=lambda: trash))
    w._on_tree_selection_changed(SimpleNamespace(GetItem=lambda: proj))
    assert opened == [] and later[1] == (EasyMailMainWindow.FOLDER_SELECT_DELAY_MS, "restart"), "passing folders wait"
    w.tree_folders.SelectItem(proj)
    later[0][1]()  # the timer fires
    assert opened == ["Projekty"]


def test_setting_all_folders_asks_the_core_for_every_folder(win):
    from easymail.settings import Settings

    w, core, _, _ = win
    core.execute.reset_mock()
    w.on_action("sync.all")
    assert core.execute.call_args_list[-1].args == ("sync.all",), "off by default"
    w.settings = Settings({"sync.all_folders": True})
    w.on_folder_selected(_ev(w, "Projekty"))
    core.execute.reset_mock()
    w.on_action("sync.all")
    assert json.loads(core.execute.call_args_list[-1].args[1]) == {
        "extra_folders": {ACCT: ["Projekty"]}, "all_folders": True}


def test_gmail_folder_layout_opens_trash_and_labels_with_czech_names(win):
    """Gmail: special folders under the Noselect parent [Gmail], names in
    modified UTF-7 with spaces; real folder ids are `{account}:{remote name}`."""
    w, core, stored, _ = win
    gmail = [
        {"id": f"{ACCT}:[Gmail]", "remote_name": "[Gmail]", "display_name": "[Gmail]", "special_use": None,
         "selectable": False},
        {"id": f"{ACCT}:[Gmail]/Odeslan&AOE- po&AWE-ta", "remote_name": "[Gmail]/Odeslan&AOE- po&AWE-ta",
         "display_name": "[Gmail]/Odeslaná pošta", "special_use": "\\Sent", "parent_id": f"{ACCT}:[Gmail]"},
        {"id": f"{ACCT}:[Gmail]/Ko&AWE-", "remote_name": "[Gmail]/Ko&AWE-", "display_name": "[Gmail]/Koš",
         "special_use": "\\Trash", "parent_id": f"{ACCT}:[Gmail]"},
        {"id": f"{ACCT}:[Gmail]/Spam", "remote_name": "[Gmail]/Spam", "display_name": "[Gmail]/Spam",
         "special_use": "\\Junk", "parent_id": f"{ACCT}:[Gmail]"},
        {"id": f"{ACCT}:Faktury 2026", "remote_name": "Faktury 2026", "display_name": "Faktury 2026", "special_use": None},
    ]
    core.list_folders.return_value = json.dumps(gmail)
    w.add_server_folders_to_tree(ACCT)  # as after "folders.updated"

    def labels(node, depth=0):
        out = []
        child, cookie = w.tree_folders.GetFirstChild(node)
        while child.IsOk():
            out.append("  " * depth + w.tree_folders.GetItemText(child))
            out += labels(child, depth + 1)
            child, cookie = w.tree_folders.GetNextChild(node, cookie)
        return out

    tree = labels(w._account_tree_node(ACCT))
    for label, folder in [("Koš", gmail[2]), ("Faktury 2026", gmail[4])]:
        stored[folder["id"]] = [row(folder, 9), row(folder, 8)]
        item = tree_item(w, label)
        assert item.IsOk(), f"{label!r} not in tree: {tree}"
        w.on_folder_selected(SimpleNamespace(GetItem=lambda item=item: item))
        assert w._current_folder_id == folder["id"], (label, w._current_folder_id)
        assert [m["uid"] for m in w.messages] == [9, 8], f"{label}: {w.messages} / tree {tree}"


def test_opening_sent_fetches_it_at_once_without_waiting_for_the_inbox(win):
    w, core, _, _ = win
    core.execute.reset_mock()
    w.show_folder_view("sent", ACCT)
    assert folder_syncs(core) == [json.dumps({"account_id": ACCT, "role": "sent"})]
    core.execute.reset_mock()
    core.is_offline.return_value = True
    w.show_folder_view("sent", ACCT)
    assert folder_syncs(core) == [], "nothing while offline"
    core.is_offline.return_value = False
    w.show_folder_view("inbox", ACCT)
    assert folder_syncs(core) == [], "the inbox is covered by every sync"


class _Entry:
    """wx.TextEntryDialog stand-in answering with a fixed text."""
    answer = ""

    def __init__(self, *_a, **_k):
        pass

    def ShowModal(self):
        return wx.ID_OK

    def GetValue(self):
        return self.answer

    def Destroy(self):
        pass


def _select(w, label):
    item = tree_item(w, label)
    w.tree_folders.SelectItem(item)
    return item


def _labels(w):
    node = w._account_tree_node(ACCT)
    out, (child, cookie) = [], w.tree_folders.GetFirstChild(node)
    while child.IsOk():
        out.append(w.tree_folders.GetItemText(child))
        child, cookie = w.tree_folders.GetNextChild(node, cookie)
    return out


def test_renaming_a_folder_updates_the_server_tree_and_open_view(win, monkeypatch):
    w, core, stored, _ = win
    renamed = {"id": "f-zak", "remote_name": "Zak&AOE-zky", "display_name": "Zakázky", "special_use": None}
    monkeypatch.setattr(_Entry, "answer", "Zakázky")
    monkeypatch.setattr(main_actions.wx, "TextEntryDialog", _Entry)
    def rename_on_server(*_a):
        core.list_folders.return_value = json.dumps([TRASH, JUNK, renamed])  # as after the rename
        return json.dumps({"from": "Projekty", "to": "Zak&AOE-zky", "from_display": "Projekty",
                           "to_display": "Zakázky", "messages": 4, "rules": 1})

    core.rename_folder.side_effect = rename_on_server
    w.on_folder_selected(_ev(w, "Projekty"))
    _select(w, "Projekty")
    w.on_action("folder.rename")
    core.rename_folder.assert_called_once_with(ACCT, "Projekty", "Zakázky")
    assert "Zakázky" in _labels(w) and "Projekty" not in _labels(w)
    assert w._current_folder_id == "f-zak", "the open folder stays open under its new name"
    assert "přejmenována na Zakázky" in w.GetStatusBar().GetStatusText(0) and "pravidel: 1" in w.GetStatusBar().GetStatusText(0)


def test_deleting_a_folder_asks_with_the_message_count_and_removes_it(win):
    w, core, stored, boxes = win
    core.folder_status.return_value = json.dumps({"messages": 5, "unseen": 1, "uidvalidity": 3})
    core.delete_folder.return_value = json.dumps({"remote_name": "Projekty", "cached_messages": 2, "rules": 1})
    _select(w, "Projekty")
    w.on_action("folder.delete")
    assert "Opravdu smazat složku Projekty" in boxes[-1] and "5 zpráv" in boxes[-1]
    core.delete_folder.assert_called_once_with(ACCT, "Projekty")
    assert "Projekty" not in _labels(w)
    status = w.GetStatusBar().GetStatusText(0)
    assert "smazána na serveru" in status and "odebráno 2 zpráv" in status and "Pravidla zpráv" in status


def test_declined_delete_and_special_folders_change_nothing(win, monkeypatch):
    w, core, stored, boxes = win
    core.folder_status.return_value = json.dumps({"messages": 0})
    monkeypatch.setattr(wx, "MessageBox", lambda *a, **k: boxes.append(a[0]) or wx.NO)
    _select(w, "Projekty")
    w.on_action("folder.delete")
    core.delete_folder.assert_not_called()
    assert "Projekty" in _labels(w) and "nebyla smazána" in w.GetStatusBar().GetStatusText(0)

    _select(w, "Koš")
    w.on_action("folder.rename")
    w.on_action("folder.delete")
    core.rename_folder.assert_not_called()
    assert "nelze přejmenovat ani smazat" in w.GetStatusBar().GetStatusText(0)
