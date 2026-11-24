"""Main-window actions for reading, viewing, folders and maintenance (§10, §14, §26).

Mixed into :class:`EasyMailMainWindow`. Every handler here is listed in
:meth:`MainWindowActions.view_action_handlers`, which the main window merges
into its action table; long work runs off the GUI thread and reports through
the status bar (and a dialog for results the user must read).
"""

import email.utils
import json
import os
import re
import threading
from typing import Any, Callable, Dict, List, Optional, Tuple

import wx

from easymail.ui.message_tools import (
    AudioTestDialog,
    LinkListDialog,
    ReadOnlyTextDialog,
    TextFinder,
    extract_links,
    print_message,
    shortcut_help_text,
)
from easymail.ui.move_dialog import folder_label

SORT_LABELS = {
    "date": "data",
    "sender": "odesílatele",
    "subject": "předmětu",
    "size": "velikosti",
    "read": "stavu přečtení",
}
FILTER_LABELS = {
    "all": "všechny zprávy",
    "unread": "jen nepřečtené",
    "starred": "jen s hvězdičkou",
    "attachments": "jen s přílohami",
}
# Special folders shown as fixed tree nodes, with the role of that node.
FIXED_ROLE_FOR_SPECIAL = {"\\inbox": "inbox", "\\sent": "sent", "\\trash": "trash", "\\junk": "junk"}
_FIXED_SPECIAL = {"\\inbox", "\\sent", "\\drafts", "\\trash", "\\junk"}


def is_fixed_folder(folder: Dict[str, Any]) -> bool:
    return str(folder.get("special_use") or "").lower() in _FIXED_SPECIAL or str(folder.get("remote_name")).upper() == "INBOX"


def folder_depth(folder: Dict[str, Any], by_id: Dict[str, Dict[str, Any]]) -> int:
    depth, seen, cur = 0, set(), folder
    while cur.get("parent_id") and str(cur["parent_id"]) in by_id and cur["parent_id"] not in seen:
        seen.add(cur["parent_id"])
        cur = by_id[str(cur["parent_id"])]
        depth += 1
    return depth


def folder_leaf_label(folder: Dict[str, Any], parent: Optional[Dict[str, Any]]) -> str:
    """Name of the folder without its parent's path (shown in the hierarchy)."""
    name = str(folder.get("display_name") or folder.get("remote_name") or "")
    parent_name = str((parent or {}).get("display_name") or (parent or {}).get("remote_name") or "")
    if parent_name and name.startswith(parent_name) and len(name) > len(parent_name) + 1:
        return name[len(parent_name) + 1:]
    return name


_REPLY_PREFIX = re.compile(r"^\s*((re|fw|fwd|odp|vs|aw|wg)\s*(\[\d+\])?\s*:\s*)+", re.IGNORECASE)


def normalized_subject(subject: str) -> str:
    return _REPLY_PREFIX.sub("", subject or "").strip().lower()


def account_label(acct: Dict[str, Any]) -> str:
    """How an account is named in the application (folder tree, account
    choice, confirmations): its e-mail address. The sender name entered in the
    account settings belongs to sent mail only (the From header)."""
    return str(acct.get("email_address") or acct.get("display_name") or "Účet")


def message_timestamp(msg: Dict[str, Any]) -> float:
    """Sort time of a message; parsed once per date text and cached on the row
    (`_ts`), because parsing dominated sorting large folders (§10.5)."""
    ts_core = msg.get("timestamp")
    if isinstance(ts_core, (int, float)) and not isinstance(ts_core, bool):
        return float(ts_core)  # parsed by the core
    date = str(msg.get("date") or "")
    cached = msg.get("_ts")
    if cached is not None and cached[0] == date:
        return cached[1]
    try:
        ts = email.utils.parsedate_to_datetime(date).timestamp()
    except (TypeError, ValueError, IndexError):
        ts = float(msg.get("uid") or 0)
    msg["_ts"] = (date, ts)
    return ts


def is_unread(msg: Dict[str, Any]) -> bool:
    if "is_read" in msg:
        return not msg["is_read"]
    return str(msg.get("status") or "Nová") not in ("Přečteno", "Viděno")


READ_TEXT, UNREAD_TEXT = "Přečteno", "Nepřečteno"


def is_starred(msg: Dict[str, Any]) -> bool:
    return bool(msg.get("is_flagged") or msg.get("flagged"))


def set_read_state(msg: Dict[str, Any], read: bool) -> None:
    """The only way a row's read state changes: flag and text together."""
    msg["is_read"] = bool(read)
    msg["status"] = READ_TEXT if read else UNREAD_TEXT


def set_star_state(msg: Dict[str, Any], starred: bool) -> None:
    msg["is_flagged"] = msg["flagged"] = bool(starred)


def read_state_from_flags(msg: Dict[str, Any]) -> None:
    """Rows built from server headers carry IMAP flags only (`\\Seen`, `\\Flagged`)."""
    flags = msg.get("flags")
    if "is_read" in msg or not isinstance(flags, list):
        return
    lower = {str(f).lower() for f in flags}
    set_read_state(msg, "\\seen" in lower)
    set_star_state(msg, "\\flagged" in lower)


def attachments_from_content_type(content_type: str) -> Optional[bool]:
    """Same estimate as the core's list rows: `multipart/mixed` or a single
    non-text part means attachments; unknown (no Content-Type yet) is None."""
    main = str(content_type or "").split(";")[0].strip().lower()
    if not main:
        return None
    return main == "multipart/mixed" or not (main.startswith("multipart/") or main.startswith("text/"))


def set_attachment_state(msg: Dict[str, Any], attachments: Any) -> bool:
    """After the body was read the attachments are known exactly; True when
    the row changed."""
    if not isinstance(attachments, list):
        return False
    has = len(attachments) > 0
    if msg.get("has_attachments") is has:
        return False
    msg["has_attachments"] = has
    return True


def take_flag_state(target: Dict[str, Any], source: Dict[str, Any]) -> bool:
    """Copy the read / star state of a fresher row; True when it differed."""
    changed = False
    if "is_read" in source and is_unread(target) != is_unread(source):
        set_read_state(target, not is_unread(source))
        changed = True
    if ("is_flagged" in source or "flagged" in source) and is_starred(target) != is_starred(source):
        set_star_state(target, is_starred(source))
        changed = True
    if source.get("has_attachments") is not None and target.get("has_attachments") is None:
        target["has_attachments"] = source["has_attachments"]  # learnt later (older headers)
        changed = True
    return changed


def sender_address(raw: str) -> Tuple[str, str]:
    name, addr = email.utils.parseaddr(raw or "")
    return name.strip(), addr.strip()


def thread_groups(messages: List[Dict[str, Any]]) -> List[List[Dict[str, Any]]]:
    """Conversations from Message-ID / In-Reply-To / References (§14).

    Safe fallback when headers are missing or duplicated: messages without any
    thread header join the conversation of the same normalised subject; a
    duplicated Message-ID never merges unrelated subjects.
    """
    parent: Dict[str, str] = {}

    def find(x: str) -> str:
        while parent.get(x, x) != x:
            parent[x] = parent.get(parent[x], parent[x])
            x = parent[x]
        return x

    def union(a: str, b: str) -> None:
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[rb] = ra

    keys = []
    mid_subject: Dict[str, str] = {}
    for m in messages:
        own = str(m.get("message_id") or "").strip()
        subject = normalized_subject(str(m.get("subject") or ""))
        refs = re.findall(r"<[^<>\s]+>", f"{m.get('references') or ''} {m.get('in_reply_to') or ''}")
        node = f"id:{m.get('id')}"
        parent.setdefault(node, node)
        if own:
            # A Message-ID reused for an unrelated subject is not trusted to join threads.
            claimed = mid_subject.setdefault(own, subject)
            key = f"mid:{own}" if claimed == subject else f"dup:{own}:{m.get('id')}"
            parent.setdefault(key, key)
            union(key, node)
        for r in refs:
            parent.setdefault(f"mid:{r}", f"mid:{r}")
            union(f"mid:{r}", node)
        if not own and not refs:
            subj = f"subj:{normalized_subject(str(m.get('subject') or ''))}"
            parent.setdefault(subj, subj)
            union(subj, node)
        keys.append(node)

    groups: Dict[str, List[Dict[str, Any]]] = {}
    for m, node in zip(messages, keys):
        groups.setdefault(find(node), []).append(m)
    out = [sorted(g, key=message_timestamp) for g in groups.values()]
    out.sort(key=lambda g: max(message_timestamp(m) for m in g), reverse=True)
    return out


class MainWindowActions:
    """Reading, view, folder and maintenance actions of the main window."""

    def _init_view_state(self) -> None:
        self._sort_key = "date"
        self._sort_descending = True
        self._filter = "all"
        self._threads = False
        self._compact_braille = False
        self._finder = TextFinder()

    def view_action_handlers(self) -> Dict[str, Callable[[], None]]:
        handlers: Dict[str, Callable[[], None]] = {
            "edit.find_in_msg": lambda: self._finder.find(self, self.txt_preview, self.announce),
            "edit.find_next": lambda: self._finder.find_next(self.txt_preview, self.announce),
            "view.extract_links": self.show_message_links,
            "view.extract_attachments": self.focus_preview_attachments,
            "view.raw_source": self.show_message_source,
            "file.save_as": self.save_message_as,
            "file.print": self.print_current_message,
            "file.open_eml": self.open_eml_file,
            "help.shortcuts": self.show_shortcut_help,
            "help.manual": self.show_manual,
            "help.audio_test": self.show_audio_test,
            "view.sort_descending": self.toggle_sort_direction,
            "view.toggle_statusbar": self.toggle_status_bar,
            "view.compact_braille": self.toggle_compact_braille,
            "view.list_columns": self.show_columns_dialog,
            "view.toggle_search": self.toggle_search_box,
            "view.html_mode": self.toggle_html_mode,
            "view.toggle_threads": self.toggle_threads,
            "msg.mark_all_read": self.mark_all_read,
            "msg.mark_spam": self.mark_selected_spam,
            "msg.not_spam": self.mark_selected_not_spam,
            "msg.add_sender_contact": self.add_sender_to_contacts,
            "msg.rule_from_sender": self.create_rule_from_sender,
            "folder.new": self.create_folder,
            "folder.properties": self.show_folder_properties,
            "folder.rename": self.rename_folder,
            "folder.delete": self.delete_folder,
            "tools.empty_trash": self.empty_trash,
            "tools.db_maintenance": self.run_db_maintenance,
            "app.offline_toggle": self.toggle_offline,
        }
        for key in SORT_LABELS:
            handlers[f"view.sort_{key}"] = lambda k=key: self.set_sort(k)
        for key in FILTER_LABELS:
            handlers[f"view.filter_{key}"] = lambda k=key: self.set_filter(k)
        return handlers

    def is_action_checked(self, action_id: str) -> bool:
        if action_id.startswith("view.sort_") and action_id != "view.sort_descending":
            return getattr(self, "_sort_key", "date") == action_id[len("view.sort_"):]
        if action_id.startswith("view.filter_"):
            return getattr(self, "_filter", "all") == action_id[len("view.filter_"):]
        return {
            "view.toggle_preview": bool(getattr(self, "preview_visible", True)),
            "view.toggle_search": bool(getattr(self, "search_visible", True)),
            "view.html_mode": bool(self.settings.get("security.html_view")) if hasattr(self, "settings") else False,
            "view.sort_descending": getattr(self, "_sort_descending", True),
            "view.toggle_statusbar": bool(self.GetStatusBar() and self.GetStatusBar().IsShown()),
            "view.compact_braille": getattr(self, "_compact_braille", False),
            "view.toggle_threads": getattr(self, "_threads", False),
            "app.offline_toggle": self._core_offline(),
        }.get(action_id, False)

    def show_manual(self) -> None:
        """Nápověda, Uživatelská příručka (shortcuts from the current key bindings)."""
        from easymail.ui.manual_dialog import ManualDialog

        dlg = ManualDialog(self, self.registry)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    # --- helpers -----------------------------------------------------------

    def announce(self, text: str) -> None:
        """Short status announcement; the status bar is exposed to assistive technology."""
        self.SetStatusText(text, 0)

    def _in_background(self, work: Callable[[], Any], done: Callable[[Any, Optional[Exception]], None]) -> None:
        def _worker() -> None:
            try:
                result, error = work(), None
            except Exception as e:  # stable code / message_key on core errors
                result, error = None, e
            wx.CallAfter(done, result, error)

        threading.Thread(target=_worker, daemon=True).start()

    def _server_message(self) -> Optional[Dict[str, Any]]:
        """Selected message that exists on a server (not a draft or queued item)."""
        msg = self._get_selected_message()
        if not msg:
            self.announce("Není vybrána žádná zpráva.")
            return None
        if "draft" in msg or "outbox" in msg or msg.get("local_only"):
            self.announce("Tato akce je dostupná jen pro zprávy na serveru.")
            return None
        return msg

    def _core_offline(self) -> bool:
        try:
            return bool(self.core and hasattr(self.core, "is_offline") and self.core.is_offline())
        except Exception:
            return False

    def _error_text(self, error: Exception) -> str:
        from easymail.ui.main_window import remote_error_text  # avoid an import cycle

        if getattr(error, "message_key", "") == "app.offline":
            return "Aplikace pracuje offline. Vypněte Soubor, Pracovat offline."
        return remote_error_text(error)

    # --- reading -------------------------------------------------------------

    def show_message_links(self) -> None:
        links = extract_links(self.txt_preview.GetValue())
        if not links:
            self.announce("Ve zprávě nejsou žádné odkazy.")
            return
        dlg = LinkListDialog(self, links, core=self.core)
        try:
            dlg.ShowModal()
            if dlg.copied:
                self.announce(f"Zkopírován skutečný cíl odkazu: {dlg.copied}")
        finally:
            dlg.Destroy()

    def focus_preview_attachments(self) -> None:
        if self.list_preview_att.GetCount() > 0 and self.list_preview_att.IsShownOnScreen():
            self.list_preview_att.SetFocus()
            if self.list_preview_att.GetSelection() == wx.NOT_FOUND:
                self.list_preview_att.SetSelection(0)
            self.announce(f"Přílohy zprávy: {self.list_preview_att.GetCount()}.")
        else:
            self.announce("Vybraná zpráva nemá žádné přílohy.")

    def show_message_source(self) -> None:
        msg = self._server_message()
        if not msg or not self.core:
            return
        msg_id = str(msg.get("id") or "")
        self.announce("Načítám zdroj zprávy…")

        def done(text: Any, error: Optional[Exception]) -> None:
            if error is not None:
                self.announce(self._error_text(error))
                return
            dlg = ReadOnlyTextDialog(self, "Zdroj zprávy a hlavičky", str(text), "Zdrojový text zprávy")
            try:
                dlg.ShowModal()
            finally:
                dlg.Destroy()

        self._in_background(lambda: self.core.get_message_source(msg_id), done)

    def save_message_as(self) -> None:
        msg = self._server_message()
        if not msg or not self.core:
            return
        subject = re.sub(r'[\\/:*?"<>|\x00-\x1f]+', "_", str(msg.get("subject") or "zprava")).strip(" ._") or "zprava"
        dlg = wx.FileDialog(
            self, "Uložit zprávu jako", defaultFile=f"{subject[:80]}.eml",
            wildcard="Zpráva e-mailu (*.eml)|*.eml", style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return
            path = dlg.GetPath()
        finally:
            dlg.Destroy()
        msg_id = str(msg.get("id") or "")
        self.announce("Ukládám zprávu…")

        def done(size: Any, error: Optional[Exception]) -> None:
            self.announce(self._error_text(error) if error else f"Zpráva byla uložena do souboru {path}.")

        self._in_background(lambda: self.core.save_message_source(msg_id, path), done)

    def print_current_message(self) -> None:
        msg = self._get_selected_message()
        if not msg:
            self.announce("Není vybrána žádná zpráva k tisku.")
            return
        headers = {
            "Od": str(msg.get("sender") or ""),
            "Komu": str(msg.get("recipients") or ""),
            "Datum": str(msg.get("date") or ""),
            "Předmět": str(msg.get("subject") or ""),
        }
        if not print_message(self, headers, self.txt_preview.GetValue()):
            self.announce("Tisk byl zrušen nebo se nezdařil.")

    def open_eml_file(self) -> None:
        dlg = wx.FileDialog(self, "Otevřít uloženou zprávu", wildcard="Zpráva e-mailu (*.eml)|*.eml|Všechny soubory|*.*",
                            style=wx.FD_OPEN | wx.FD_FILE_MUST_EXIST)
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return
            path = dlg.GetPath()
        finally:
            dlg.Destroy()
        if not self.core or not hasattr(self.core, "open_eml_file"):
            self.announce("Soubor nelze otevřít: jádro aplikace neběží.")
            return

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                key = getattr(error, "message_key", "")
                text = {"eml.too_large": "Soubor je příliš velký (limit 50 MB).",
                        "eml.not_found": "Soubor nebyl nalezen."}.get(key, f"Soubor nelze přečíst ({key or error}).")
                wx.MessageBox(text, "Otevřít zprávu", wx.OK | wx.ICON_WARNING, self)
                return
            view = json.loads(raw)
            view.update(local_only=True, eml_path=path, id=f"eml:{path}")
            self.open_message_reader(view)
            self.announce(f"Otevřena uložená zpráva {os.path.basename(path)}.")

        self._in_background(lambda: self.core.open_eml_file(path), done)

    def show_shortcut_help(self) -> None:
        dlg = ReadOnlyTextDialog(self, "Aktivní klávesové zkratky", shortcut_help_text(self.registry),
                                 "Přehled klávesových zkratek")
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_audio_test(self) -> None:
        dlg = AudioTestDialog(self)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    # --- view: sort, filter, threads, layout -------------------------------

    @staticmethod
    def order_key(sort_key: str, descending: bool) -> Tuple[Callable[[Dict[str, Any]], Any], bool]:
        """Sort function and direction of the message list for a sort key."""
        keyfuncs: Dict[str, Callable[[Dict[str, Any]], Any]] = {
            "date": message_timestamp,
            "sender": lambda m: sender_address(str(m.get("sender") or ""))[0].lower()
            or str(m.get("sender") or "").lower(),
            "subject": lambda m: normalized_subject(str(m.get("subject") or "")),
            "size": lambda m: int(m.get("size") or 0),
            "read": lambda m: 0 if is_unread(m) else 1,
        }
        return keyfuncs[sort_key], (descending if sort_key != "read" else False)

    def ordered_view(self, items: List[Dict[str, Any]], order_state: Optional[tuple] = None) -> List[Dict[str, Any]]:
        """Filter, sort and (optionally) group the folder's messages.

        `order_state` = (sort key, descending, filter, threads) lets a worker
        thread order rows with the settings captured when it started."""
        if not hasattr(self, "_sort_key"):
            self._init_view_state()
        sort_key, descending, f, threads = order_state or (self._sort_key, self._sort_descending, self._filter,
                                                           self._threads)
        rows = [
            m for m in items
            if f == "all"
            or (f == "unread" and is_unread(m))
            or (f == "starred" and (m.get("is_flagged") or m.get("flagged")))
            or (f == "attachments" and m.get("has_attachments") is True)
        ]
        key, reverse = self.order_key(sort_key, descending)
        rows.sort(key=key, reverse=reverse)
        # The same message dicts are returned (not copies), so a state change
        # (read, star) made through the list is the same everywhere.
        if threads:
            out: List[Dict[str, Any]] = []
            for group in thread_groups(rows):
                for i, m in enumerate(group):
                    m["thread_position"] = (i + 1, len(group))
                    out.append(m)
            return out
        for m in rows:
            m.pop("thread_position", None)
        return rows

    def apply_view(self, announce: str) -> None:
        if self._view_role in ("drafts", "outbox"):
            self.announce("Řazení a filtry platí pro složky se zprávami ze serveru.")
            return
        self.messages = self.ordered_view(self.all_messages)
        self._populate_message_list()
        extra = ""
        if self._filter == "attachments":
            extra = " U starších zpráv se údaj o přílohách doplňuje postupně při synchronizaci (F5)."
        self.announce(f"{announce} Zobrazeno {len(self.messages)} z {len(self.all_messages)} zpráv.{extra}")

    def set_sort(self, key: str) -> None:
        self._sort_key = key
        direction = "sestupně" if self._sort_descending else "vzestupně"
        saved = self.save_setting("display.sort_key", key)
        self.apply_view(f"Seřazeno podle {SORT_LABELS[key]}, {direction}.{saved}")

    def toggle_sort_direction(self) -> None:
        self._sort_descending = not self._sort_descending
        self.menu_bar.set_checked("view.sort_descending", self._sort_descending)
        self.save_setting("display.sort_descending", self._sort_descending)
        self.set_sort(self._sort_key)

    def set_filter(self, key: str) -> None:
        self._filter = key
        self.apply_view(f"Filtr: {FILTER_LABELS[key]}.")

    def toggle_threads(self) -> None:
        self._threads = not self._threads
        self.menu_bar.set_checked("view.toggle_threads", self._threads)
        saved = self.save_setting("display.threads", self._threads)
        self.apply_view(("Seskupování do konverzací zapnuto." if self._threads else "Seskupování do konverzací vypnuto.")
                        + saved)

    def toggle_status_bar(self, remember: bool = True) -> None:
        """Show or hide the status bar; the choice is remembered
        (`remember=False` when applying the stored setting itself)."""
        bar = self.GetStatusBar()
        bar.Show(not bar.IsShown())
        self.SendSizeEvent()
        self.menu_bar.set_checked("view.toggle_statusbar", bar.IsShown())
        saved = self.save_setting("display.show_status_bar", bar.IsShown()) if remember else ""
        if bar.IsShown():
            self.announce("Stavový řádek zobrazen." + saved)

    def toggle_compact_braille(self, remember: bool = True) -> None:
        """Compact rows for Braille displays; the choice is remembered
        (`remember=False` when applying the stored setting itself)."""
        self._compact_braille = not self._compact_braille
        self.list_messages.compact = self._compact_braille
        self.list_messages.Refresh()
        self.menu_bar.set_checked("view.compact_braille", self._compact_braille)
        saved = self.save_setting("display.compact_braille", self._compact_braille) if remember else ""
        self.announce(("Kompaktní zobrazení zapnuto." if self._compact_braille else "Kompaktní zobrazení vypnuto.")
                      + saved)

    # --- message list columns and context menu (§11.1) ------------------------

    LIST_MENU_ACTIONS = ("msg.reply", "msg.reply_all", "msg.forward", None,
                         "msg.mark_read", "msg.toggle_star", "msg.move", "msg.copy", None,
                         "msg.delete", "msg.delete_permanent")

    def on_message_list_context_menu(self, _event: Any) -> None:
        """Message actions with their shortcuts, then the list's columns."""
        from easymail.ui.columns_dialog import MESSAGE_COLUMNS

        menu = wx.Menu()
        for action_id in self.LIST_MENU_ACTIONS:
            if action_id is None:
                menu.AppendSeparator()
                continue
            action = self.registry.get(action_id) if self.registry else None
            if action is None or not action.is_enabled:
                continue
            label = action.name_cs + (f"\t{action.current_shortcut}" if action.current_shortcut else "")
            entry = menu.Append(wx.ID_ANY, label)
            entry.Enable(self._get_selected_message() is not None)
            self.Bind(wx.EVT_MENU, lambda _e, a=action_id: self.on_action(a), entry)
        menu.AppendSeparator()
        columns = wx.Menu()
        shown = list(self.list_messages.columns)
        for key, (label, _w) in MESSAGE_COLUMNS.items():
            entry = columns.AppendCheckItem(wx.ID_ANY, label)
            entry.Check(key in shown)
            self.Bind(wx.EVT_MENU, lambda _e, k=key: self.toggle_list_column(k), entry)
        columns.AppendSeparator()
        arrange = columns.Append(wx.ID_ANY, "Uspořádat sloupce...")
        self.Bind(wx.EVT_MENU, lambda _e: self.show_columns_dialog(), arrange)
        reset = columns.Append(wx.ID_ANY, "Výchozí sloupce")
        self.Bind(wx.EVT_MENU, lambda _e: self.set_list_columns(None), reset)
        menu.AppendSubMenu(columns, "S&loupce")
        self.list_messages.PopupMenu(menu)
        menu.Destroy()

    def toggle_list_column(self, key: str) -> None:
        from easymail.ui.columns_dialog import MESSAGE_COLUMNS

        shown = list(self.list_messages.columns)
        label = MESSAGE_COLUMNS[key][0]
        if key in shown:
            if len(shown) == 1:
                self.announce("Alespoň jeden sloupec musí zůstat zobrazený.")
                return
            shown.remove(key)
            self.set_list_columns(shown, f"Sloupec {label} skryt.")
        else:
            # A shown column goes to the end; the dialog changes the order.
            self.set_list_columns(shown + [key], f"Sloupec {label} zobrazen na konci.")

    def show_columns_dialog(self) -> None:
        from easymail.ui.columns_dialog import ColumnsDialog

        dlg = ColumnsDialog(self, self.list_messages.columns)
        try:
            if dlg.ShowModal() != wx.ID_OK or dlg.result is None:
                self.announce("Sloupce se nezměnily.")
                return
            chosen = dlg.result
        finally:
            dlg.Destroy()
        self.set_list_columns(chosen)

    def set_list_columns(self, keys: Optional[List[str]], text: str = "") -> None:
        """Show and remember the columns (`None`: the default ones)."""
        from easymail.ui.columns_dialog import DEFAULT_COLUMNS, columns_text, normalize_columns

        keys = normalize_columns(keys if keys is not None else DEFAULT_COLUMNS)
        self.list_messages.set_columns(keys)
        saved = self.save_setting("display.list_columns", keys)
        self.announce(f"{text + ' ' if text else ''}Sloupce seznamu: {columns_text(keys)}.{saved}")

    def toggle_html_mode(self) -> None:
        """Zobrazit, Zobrazovat zprávy v HTML (ADR 0010): the same setting as in
        Nastavení; switching it on needs the same explicit yes."""
        on = not bool(self.settings.get("security.html_view"))
        if on:
            answer = wx.MessageBox(
                "Zapnout pokusné HTML zobrazení zpráv? Zprávy s HTML se v okně čtení ukážou jako stránka, po které "
                "se lze pohybovat režimem prohlížení odečítače. HTML se před zobrazením čistí, skripty a obsah "
                "z internetu se nenačítají a každý odkaz projde kontrolou. Funkce neprošla nezávislým "
                "bezpečnostním auditem.",
                "Potvrzení změny zabezpečení", wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self)
            if answer != wx.YES:
                if getattr(self, "menu_bar", None) is not None:
                    self.menu_bar.refresh_checks()
                self.announce("HTML zobrazení zůstává vypnuté.")
                return
        saved = self.save_setting("security.html_view", on)
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()
        self.announce(("HTML zobrazení zapnuto; platí pro nově otevřené zprávy (Enter). Ctrl+Shift+H v okně "
                       "zprávy přepíná na prostý text." if on else "HTML zobrazení vypnuto; zprávy jsou v prostém textu.")
                      + saved)

    def save_setting(self, key: str, value: Any) -> str:
        """Remember one setting changed outside the settings dialog. Returns
        an empty text, or what to tell the user when it could not be stored."""
        from easymail.settings import Settings

        updated = Settings(dict(self.settings.values, **{key: value}))
        updated.extra = dict(self.settings.extra)
        self.settings = updated
        try:
            if self.core and hasattr(self.core, "save_settings"):
                updated.save(self.core)
        except Exception as e:
            return f" Nastavení se nepodařilo uložit ({getattr(e, 'code', e)}); platí do ukončení aplikace."
        return ""

    # --- message actions -------------------------------------------------------

    def mark_all_read(self) -> None:
        if self._view_role in ("drafts", "outbox"):
            self.announce("Tato akce je dostupná jen pro zprávy na serveru.")
            return
        unread = [m for m in self.all_messages if is_unread(m)]
        if not unread:
            self.announce("Ve složce nejsou žádné nepřečtené zprávy.")
            return
        ids = [str(m.get("id") or "") for m in unread]
        for m in unread:  # shown at once; what the server refuses is put back
            set_read_state(m, True)
        self.messages = self.ordered_view(self.all_messages)
        self._populate_message_list()

        def work() -> List[str]:
            failed = []
            for mid in ids:
                try:
                    self.core.change_message_flag(mid, "seen", True)  # server first; offline: pending
                except Exception:
                    failed.append(mid)
            return failed

        def done(failed: Any, error: Optional[Exception]) -> None:
            failed = set(failed or [])
            if failed:
                for m in unread:
                    if str(m.get("id")) in failed:
                        set_read_state(m, False)
                self.messages = self.ordered_view(self.all_messages)
                self._populate_message_list()
            ok = len(ids) - len(failed)
            self.announce(f"Označeno jako přečtené: {ok} zpráv." + (f" Nepodařilo se: {len(failed)}." if failed else ""))

        if not self.core:
            self.announce("Jádro aplikace neběží.")
            return
        self._in_background(work, done)

    def _special_folder(self, account_id: str, special_use: str) -> Optional[Dict[str, Any]]:
        for f in self._list_account_folders(account_id):
            if str(f.get("special_use") or "").lower() == special_use.lower():
                return f
        return None

    def mark_selected_spam(self) -> None:
        msg = self._server_message()
        if not msg or not self.core:
            return
        if self.view_folder_special_use() == "\\junk":
            self.announce("Zpráva už je v nevyžádané poště.")
            return
        junk = self._special_folder(str(msg.get("account_id") or ""), "\\Junk")
        if not junk:
            self.announce("Na serveru nebyla nalezena složka nevyžádané pošty; zpráva zůstala na místě.")
            return
        msg_id, target = str(msg.get("id") or ""), str(junk["remote_name"])
        self._run_remote_message_op(msg, lambda: self.core.move_message(msg_id, target, False),
                                    "Přesouvám zprávu do nevyžádané pošty…",
                                    "Zpráva byla přesunuta do nevyžádané pošty.", removes_from_list=True)

    def mark_selected_not_spam(self) -> None:
        msg = self._server_message()
        if not msg or not self.core:
            return
        if self.view_folder_special_use() != "\\junk":
            self.announce("Vybraná zpráva není ve složce nevyžádané pošty; nic se nezměnilo.")
            return
        msg_id = str(msg.get("id") or "")
        self._run_remote_message_op(msg, lambda: self.core.move_message(msg_id, "INBOX", False),
                                    "Vracím zprávu do Doručené pošty…",
                                    "Zpráva byla vrácena do Doručené pošty.", removes_from_list=True)

    def add_sender_to_contacts(self) -> None:
        msg = self._server_message()
        if not msg or not self.core:
            return
        name, addr = sender_address(str(msg.get("sender") or ""))
        if "@" not in addr:
            self.announce("Odesílatel nemá platnou e-mailovou adresu.")
            return
        try:
            self.core.execute("contact.create", json.dumps({"email_address": addr, "display_name": name or addr}))
        except Exception as e:
            self.announce(f"Kontakt se nepodařilo uložit ({getattr(e, 'code', e)}).")
            return
        self.announce(f"{name or addr} <{addr}> byl přidán do adresáře.")

    def create_rule_from_sender(self) -> None:
        msg = self._server_message()
        if not msg:
            return
        _name, addr = sender_address(str(msg.get("sender") or ""))
        self.show_rules_dialog(prefill_sender=addr or None)

    # --- folders -------------------------------------------------------------

    def _selected_tree_folder(self) -> Dict[str, Any]:
        item = self.tree_folders.GetSelection()
        data = self.tree_folders.GetItemData(item) if item.IsOk() else None
        info = dict(data) if isinstance(data, dict) else {}
        if item.IsOk():
            info["label"] = self.tree_folders.GetItemText(item)
        if not info.get("account_id") and len(self.accounts) == 1:
            info["account_id"] = str(self.accounts[0].get("id") or "")
        return info

    def _choose_account(self, title: str) -> Optional[Dict[str, Any]]:
        info = self._selected_tree_folder()
        for a in self.accounts:
            if str(a.get("id")) == str(info.get("account_id")):
                return a
        if not self.accounts:
            self.announce("Nejdříve přidejte e-mailový účet.")
            return None
        if len(self.accounts) == 1:
            return self.accounts[0]
        names = [account_label(a) for a in self.accounts]
        dlg = wx.SingleChoiceDialog(self, "Vyberte účet:", title, names)
        try:
            return self.accounts[dlg.GetSelection()] if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def parent_for_new_folder(self, account_id: str) -> Optional[Dict[str, Any]]:
        """Server folder selected in the tree, as the parent of a new folder;
        None for the account itself or local folders (Koncepty, K odeslání)."""
        item = self.tree_folders.GetSelection()
        if not item.IsOk() or self.tree_folders.GetItemParent(item) == self.tree_root:
            return None
        data = self.tree_folders.GetItemData(item) or {}
        if not isinstance(data, dict) or str(data.get("account_id")) != str(account_id):
            return None
        if data.get("remote_name"):
            return self.server_folder_for_node(account_id, data) or {"remote_name": data["remote_name"],
                                                                     "display_name": data["remote_name"]}
        role = data.get("role")
        if role == "inbox":
            return {"remote_name": "INBOX", "display_name": "Doručená pošta"}
        special = {"sent": "\\Sent", "trash": "\\Trash", "junk": "\\Junk"}.get(str(role))
        return self._special_folder(account_id, special) if special else None

    def create_folder(self) -> None:
        acct = self._choose_account("Nová složka")
        if not acct or not self.core:
            return
        parent = self.parent_for_new_folder(str(acct.get("id") or ""))
        prompt = (f"Název nové podsložky ve složce {folder_label(parent)}:" if parent
                  else f"Název nové složky na nejvyšší úrovni účtu {acct.get('email_address')}:")
        dlg = wx.TextEntryDialog(self, prompt, "Nová složka")
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return
            name = dlg.GetValue().strip()
        finally:
            dlg.Destroy()
        if not name:
            self.announce("Název složky je prázdný; nic nebylo vytvořeno.")
            return
        account_id = str(acct.get("id") or "")

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                text = self._error_text(error)
                wx.MessageBox(text, "Nová složka", wx.OK | wx.ICON_WARNING, self)
                self.announce(text)
                return
            folder = json.loads(raw)
            by_id = {str(f.get("id")): f for f in self._list_account_folders(account_id) if f.get("id")}
            self.add_custom_folder_node(account_id, folder, by_id)
            where = f" ve složce {folder_label(parent)}" if parent else ""
            self.announce(f"Složka {name} byla vytvořena na serveru{where}.")

        parent_remote = str(parent["remote_name"]) if parent else None
        self._in_background(lambda: self.core.create_folder(account_id, name, parent_remote), done)

    # --- renaming and deleting folders (§10.2) ---------------------------------

    FOLDER_MENU_ACTIONS = ("folder.new", "folder.rename", "folder.delete", "folder.properties")

    def on_tree_context_menu(self, event: Any) -> None:
        """Folder actions for the folder under the context menu (keyboard: the
        context menu key or Shift+F10), with the same names and shortcuts as in
        the main menu."""
        item = event.GetItem()
        if item.IsOk():
            self.tree_folders.SelectItem(item)
        menu = wx.Menu()
        editable = self.editable_selected_folder() is not None
        for action_id in self.FOLDER_MENU_ACTIONS:
            action = self.registry.get(action_id) if self.registry else None
            if action is None:
                continue
            label = action.name_cs + (f"\t{action.current_shortcut}" if getattr(action, "current_shortcut", None) else "")
            entry = menu.Append(wx.ID_ANY, label)
            entry.Enable(editable or action_id in ("folder.new", "folder.properties"))
            self.Bind(wx.EVT_MENU, lambda _e, a=action_id: self.on_action(a), entry)
        self.tree_folders.PopupMenu(menu)
        menu.Destroy()

    def editable_selected_folder(self) -> Optional[Dict[str, Any]]:
        """The selected server folder if it can be renamed or deleted: an
        ordinary folder (no special role), without subfolders."""
        item = self.tree_folders.GetSelection()
        if not item.IsOk():
            return None
        data = self.tree_folders.GetItemData(item) or {}
        if not isinstance(data, dict) or not data.get("remote_name") or data.get("role") not in (None, "folder"):
            return None
        account_id = str(data.get("account_id") or "")
        folder = self.server_folder_for_node(account_id, data)
        if not folder or is_fixed_folder(folder) or self.tree_folders.ItemHasChildren(item):
            return None
        return dict(folder, account_id=account_id)

    def _folder_not_editable_reason(self) -> str:
        item = self.tree_folders.GetSelection()
        data = (self.tree_folders.GetItemData(item) or {}) if item.IsOk() else {}
        if isinstance(data, dict) and data.get("remote_name") and item.IsOk() and self.tree_folders.ItemHasChildren(item):
            return "Složka obsahuje podsložky. Nejdříve je přesuňte nebo smažte."
        if isinstance(data, dict) and (data.get("role") or not data.get("remote_name")):
            return ("Tuto složku nelze přejmenovat ani smazat: speciální a místní složky (Doručená, Odeslaná, "
                    "Koncepty, K odeslání, Koš, Nevyžádaná pošta) patří k účtu.")
        return "Vyberte ve stromu složek (Ctrl+1) vlastní složku, kterou chcete přejmenovat nebo smazat."

    def rename_folder(self) -> None:
        folder = self.editable_selected_folder()
        if folder is None or not self.core:
            self.announce(self._folder_not_editable_reason())
            return
        account_id, old_remote = folder["account_id"], str(folder.get("remote_name"))
        # The name as shown in the tree: the folder's own name, without its parents.
        current = self.tree_folders.GetItemText(self.tree_folders.GetSelection())
        dlg = wx.TextEntryDialog(self, f"Nový název složky {folder_label(folder)}:", "Přejmenovat složku", current)
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return
            name = dlg.GetValue().strip()
        finally:
            dlg.Destroy()
        if not name or name == current:
            self.announce("Název složky se nezměnil.")
            return

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                text = self._error_text(error)
                wx.MessageBox(text, "Přejmenovat složku", wx.OK | wx.ICON_WARNING, self)
                self.announce(text)
                return
            renamed = json.loads(raw)
            self._replace_folder_node(account_id, old_remote, renamed)
            text = f"Složka {renamed.get('from_display')} byla přejmenována na {renamed.get('to_display')}"
            if renamed.get("rules"):
                text += f"; upraveno pravidel: {renamed['rules']}"
            self.announce(text + ".")

        self._in_background(lambda: self.core.rename_folder(account_id, old_remote, name), done)

    def _replace_folder_node(self, account_id: str, old_remote: str, renamed: Dict[str, Any]) -> None:
        """Tree and open view after a rename by the user."""
        account_node = self._account_tree_node(account_id)
        if account_node is not None:
            node = self._find_tree_node(account_node, lambda d: d.get("remote_name") == old_remote)
            if node is not None:
                self.tree_folders.Delete(node)
        self.add_server_folders_to_tree(account_id)
        new_remote = renamed.get("to")
        folder = next((f for f in self._list_account_folders(account_id) if f.get("remote_name") == new_remote), None)
        if account_node is not None and folder:
            node = self._find_tree_node(account_node, lambda d: d.get("remote_name") == new_remote)
            if node is not None:
                self.tree_folders.SelectItem(node)
        open_folder = (self._view_folder or {}) if self._view_role == "folder" else {}
        if folder and open_folder.get("remote_name") == old_remote and str(self._view_account_id) == account_id:
            self.show_server_folder_view(account_id, folder)

    def delete_folder(self) -> None:
        folder = self.editable_selected_folder()
        if folder is None or not self.core:
            self.announce(self._folder_not_editable_reason())
            return
        account_id, remote = folder["account_id"], str(folder.get("remote_name"))
        label = folder_label(folder)

        def counted(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                text = self._error_text(error)
                wx.MessageBox(text, "Smazat složku", wx.OK | wx.ICON_WARNING, self)
                self.announce(text)
                return
            messages = int((json.loads(raw) or {}).get("messages") or 0)
            contents = (f"Obsahuje {messages} zpráv, které budou nevratně smazány i ze serveru."
                        if messages else "Složka je na serveru prázdná.")
            if wx.MessageBox(f"Opravdu smazat složku {label} na serveru?\n\n{contents}",
                             "Smazat složku", wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self) != wx.YES:
                self.announce("Složka nebyla smazána.")
                return
            self._in_background(lambda: self.core.delete_folder(account_id, remote), deleted)

        def deleted(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                text = self._error_text(error)
                wx.MessageBox(text, "Smazat složku", wx.OK | wx.ICON_WARNING, self)
                self.announce(text)
                return
            report = json.loads(raw) or {}
            account_node = self._account_tree_node(account_id)
            if account_node is not None:
                node = self._find_tree_node(account_node, lambda d: d.get("remote_name") == remote)
                if node is not None:
                    self.tree_folders.Delete(node)
            open_folder = (self._view_folder or {}) if self._view_role == "folder" else {}
            if open_folder.get("remote_name") == remote and str(self._view_account_id) == account_id:
                self._show_empty_view(f"Složka {label} byla smazána. Vyberte jinou složku ve stromu (Ctrl+1).")
            text = f"Složka {label} byla smazána na serveru"
            if report.get("cached_messages"):
                text += f"; z místní mezipaměti bylo odebráno {report['cached_messages']} zpráv"
            if report.get("rules"):
                text += (f"; pravidel, která do ní přesouvala zprávy, je {report['rules']}: "
                         "neprovádějí se, upravte je v nabídce Nástroje, Pravidla zpráv")
            self.announce(text + ".")

        self._in_background(lambda: self.core.folder_status(account_id, remote), counted)

    def show_folder_properties(self) -> None:
        info = self._selected_tree_folder()
        account_id = str(info.get("account_id") or "")
        acct = next((a for a in self.accounts if str(a.get("id")) == account_id), None)
        if not acct:
            self.announce("Vyberte složku ve stromu složek (Ctrl+1).")
            return
        remote = info.get("remote_name")
        role_to_special = {"inbox": "\\Inbox", "sent": "\\Sent", "drafts": "\\Drafts", "trash": "\\Trash", "junk": "\\Junk"}
        if not remote and info.get("role") in role_to_special:
            folder = self._special_folder(account_id, role_to_special[str(info["role"])])
            remote = folder.get("remote_name") if folder else None
        lines = [
            f"Složka: {info.get('label', '')}",
            f"Účet: {account_label(acct)}",
            f"Název na serveru: {remote or 'není známý (spusťte synchronizaci)'}",
        ]
        showing_this = (self._view_role == info.get("role") and info.get("role") in ("inbox", "sent")) or (
            self._view_role == "folder" and remote and (self._view_folder or {}).get("remote_name") == remote)
        if showing_this:
            lines.append(f"Zpráv v místní mezipaměti: {len(self.all_messages)}")
        if info.get("role") in ("drafts", "outbox"):
            lines.append("Místní složka; zprávy jsou uložené jen v šifrované databázi.")

        def show(extra: List[str]) -> None:
            dlg = ReadOnlyTextDialog(self, "Vlastnosti složky", "\n".join(lines + extra), "Vlastnosti složky", size=(520, 320))
            try:
                dlg.ShowModal()
            finally:
                dlg.Destroy()

        if not remote or not self.core or info.get("role") in ("drafts", "outbox"):
            show([])
            return

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                show([f"Stav na serveru: nepodařilo se zjistit ({self._error_text(error)})"])
            else:
                st = json.loads(raw)
                show([f"Zpráv na serveru: {st.get('messages')}", f"Nepřečtených na serveru: {st.get('unseen')}",
                      f"UIDVALIDITY: {st.get('uidvalidity')}"])

        self.announce("Zjišťuji stav složky na serveru…")
        self._in_background(lambda: self.core.folder_status(account_id, str(remote)), done)

    def empty_trash(self) -> None:
        acct = self._choose_account("Vysypat koš")
        if not acct or not self.core:
            return
        account_id = str(acct.get("id") or "")
        label = account_label(acct)

        def counted(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                text = ("Na serveru nebyl nalezen koš tohoto účtu." if getattr(error, "message_key", "") ==
                        "folder.trash_not_found" else self._error_text(error))
                wx.MessageBox(text, "Vysypat koš", wx.OK | wx.ICON_WARNING, self)
                return
            info = json.loads(raw)
            count = int(info.get("messages") or 0)
            if count == 0:
                self.announce(f"Koš účtu {label} je prázdný.")
                return
            confirm = wx.MessageBox(
                f"Trvale smazat všech {count} zpráv z koše účtu {label}? Tuto akci nelze vrátit.",
                "Vysypat koš", wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self)
            if confirm != wx.YES:
                return
            self.announce("Vysypávám koš…")
            self._in_background(
                lambda: self.core.empty_trash(account_id),
                lambda n, err: self.announce(self._error_text(err) if err else f"Z koše účtu {label} bylo trvale smazáno {n} zpráv."),
            )

        self.announce("Zjišťuji počet zpráv v koši…")
        self._in_background(lambda: self.core.trash_status(account_id), counted)

    # --- maintenance and offline -------------------------------------------------

    def run_db_maintenance(self) -> None:
        if not self.core or not hasattr(self.core, "maintain_database"):
            self.announce("Údržba není dostupná: jádro aplikace neběží.")
            return
        confirm = wx.MessageBox(
            "Údržba nejdříve vytvoří šifrovanou zálohu databáze a ověří ji. Teprve potom databázi zkontroluje "
            "a zkompaktní. Během údržby může být aplikace krátce pomalejší. Pokračovat?",
            "Údržba databáze", wx.YES_NO | wx.ICON_QUESTION, self)
        if confirm != wx.YES:
            return
        self.announce("Probíhá záloha a údržba databáze…")

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                text = (f"Údržba se nezdařila a databáze nebyla změněna ({getattr(error, 'message_key', error)}).")
                wx.MessageBox(text, "Údržba databáze", wx.OK | wx.ICON_ERROR, self)
                self.announce(text)
                return
            report = json.loads(raw)
            text = (f"Údržba dokončena. Ověřená šifrovaná záloha: {report.get('backup_path')}. "
                    "Kontrola integrity databáze proběhla bez chyb.")
            wx.MessageBox(text, "Údržba databáze", wx.OK | wx.ICON_INFORMATION, self)
            self.announce(text)

        self._in_background(self.core.maintain_database, done)

    def toggle_offline(self) -> None:
        if not self.core or not hasattr(self.core, "set_offline"):
            self.announce("Režim offline nelze přepnout: jádro aplikace neběží.")
            return
        offline = not self._core_offline()
        try:
            self.core.set_offline(offline)
        except Exception as e:
            self.announce(f"Režim offline se nepodařilo přepnout ({getattr(e, 'code', e)}).")
            return
        self.menu_bar.set_checked("app.offline_toggle", offline)
        self.SetStatusText("Offline" if offline else "Online", 1)
        if offline:
            self.announce("Pracujete offline. Uložené zprávy lze číst; odchozí zprávy počkají ve frontě.")
        else:
            self.announce("Pracujete online. Zprávy z fronty se odesílají a spouští se synchronizace.")
            self.sync_all_accounts()

    # --- custom folders in the tree (§10.2) ------------------------------------------

    def _find_tree_node(self, start: wx.TreeItemId, match: Callable[[Dict[str, Any]], bool]) -> Optional[wx.TreeItemId]:
        """Depth-first search below `start` for a node whose data matches."""
        child, cookie = self.tree_folders.GetFirstChild(start)
        while child.IsOk():
            data = self.tree_folders.GetItemData(child) or {}
            if isinstance(data, dict) and match(data):
                return child
            found = self._find_tree_node(child, match)
            if found is not None:
                return found
            child, cookie = self.tree_folders.GetNextChild(start, cookie)
        return None

    def _parent_tree_node(self, account_id: str, account_node: wx.TreeItemId,
                          parent: Optional[Dict[str, Any]]) -> wx.TreeItemId:
        """Node under which a folder belongs: its parent folder's node, the fixed
        node of a special parent (e.g. INBOX.Archiv under Doručená pošta), or the account."""
        if not parent:
            return account_node
        role = FIXED_ROLE_FOR_SPECIAL.get(str(parent.get("special_use") or "").lower())
        if str(parent.get("remote_name") or "").upper() == "INBOX":
            role = "inbox"
        if role:
            node = self._find_tree_node(account_node, lambda d: d.get("role") == role and not d.get("remote_name"))
            if node is not None:
                return node
        node = self._find_tree_node(account_node, lambda d: d.get("remote_name") == parent.get("remote_name"))
        return node if node is not None else account_node

    def add_custom_folder_node(self, account_id: str, folder: Dict[str, Any],
                               by_id: Optional[Dict[str, Dict[str, Any]]] = None) -> None:
        """Show a server folder that is not one of the fixed special folders, under its parent."""
        node = self._account_tree_node(account_id)
        if node is None or not node.IsOk():
            return
        remote = folder.get("remote_name")
        if self._find_tree_node(node, lambda d: d.get("remote_name") == remote) is not None:
            return
        parent = (by_id or {}).get(str(folder.get("parent_id") or ""))
        label = folder_leaf_label(folder, parent)
        if folder.get("selectable") is False:
            label += " (obsahuje jen podsložky)"
        item = self.tree_folders.AppendItem(self._parent_tree_node(account_id, node, parent), label)
        self.tree_folders.SetItemData(item, {"account_id": account_id, "role": None,
                                             "remote_name": remote, "folder": folder})

    def _account_tree_node(self, account_id: str) -> Optional[wx.TreeItemId]:
        child, cookie = self.tree_folders.GetFirstChild(self.tree_root)
        while child.IsOk():
            data = self.tree_folders.GetItemData(child) or {}
            if isinstance(data, dict) and str(data.get("account_id")) == str(account_id):
                return child
            child, cookie = self.tree_folders.GetNextChild(self.tree_root, cookie)
        return None

    def on_folders_renamed(self, payload: Dict[str, Any]) -> None:
        """Folders renamed on the server: the cache moved with them, nothing is
        downloaded again; an open renamed folder stays open under its new name."""
        account_id = str(payload.get("account_id") or "")
        renamed = [r for r in payload.get("renamed") or [] if isinstance(r, dict)]
        if not account_id or not renamed:
            return
        account_node = self._account_tree_node(account_id)
        parts = []
        for r in renamed:
            if account_node is not None:
                node = self._find_tree_node(account_node, lambda d, old=r.get("from"): d.get("remote_name") == old)
                if node is not None:
                    self.tree_folders.Delete(node)
            text = f"Složka {r.get('from_display')} byla na serveru přejmenována na {r.get('to_display')}"
            text += f"; {int(r.get('messages') or 0)} uložených zpráv zůstalo k dispozici"
            if r.get("rules"):
                text += f"; upraveno pravidel: {r['rules']}"
            parts.append(text + ".")
        self.add_server_folders_to_tree(account_id)
        open_folder = (self._view_folder or {}) if self._view_role == "folder" else {}
        for r in renamed:
            if open_folder and str(self._view_account_id) == account_id and open_folder.get("remote_name") == r.get("from"):
                folder = next((f for f in self._list_account_folders(account_id) if f.get("remote_name") == r.get("to")), None)
                if folder:
                    self.show_server_folder_view(account_id, folder)
        self.SetStatusText(" ".join(parts), 0)
        self.event_log.record("folders.renamed", {"count": len(renamed)}, account_id)

    def on_folders_removed(self, payload: Dict[str, Any]) -> None:
        """Folders the server no longer lists were removed from the cache (§10.2).

        The user is told what went: the folder, how many stored messages left
        the local cache (the server copy was already gone) and which rules
        still point there. An open removed folder is closed with an explanation.
        """
        account_id = str(payload.get("account_id") or "")
        folders = [f for f in payload.get("folders") or [] if isinstance(f, dict)]
        if not account_id or not folders:
            return
        account_node = self._account_tree_node(account_id)
        names = {str(f.get("remote_name")) for f in folders}
        if account_node is not None:
            while True:
                node = self._find_tree_node(account_node, lambda d: d.get("remote_name") in names)
                if node is None:
                    break
                self.tree_folders.Delete(node)
        parts = []
        for f in folders:
            text = f"Složka {f.get('display_name') or f.get('remote_name')} už na serveru neexistuje"
            cached = int(f.get("cached_messages") or 0)
            text += f"; z místní mezipaměti bylo odebráno {cached} uložených zpráv" if cached else ""
            rules = int(f.get("rules") or 0)
            text += f"; pravidla, která do ní přesouvají zprávy, je třeba upravit: {rules}" if rules else ""
            parts.append(text + ".")
        summary = " ".join(parts) + " Na serveru se nic nezměnilo."
        open_folder = (self._view_folder or {}) if self._view_role == "folder" else {}
        if open_folder and str(self._view_account_id) == account_id and open_folder.get("remote_name") in names:
            self._show_empty_view(
                f"Otevřená složka {folder_label(open_folder)} byla na serveru smazána nebo přejmenována. "
                "Vyberte jinou složku ve stromu (Ctrl+1)."
            )
            wx.MessageBox(summary, "Složka už neexistuje", wx.OK | wx.ICON_INFORMATION, self)
        self.SetStatusText(summary, 0)
        self.event_log.record("folders.removed", {"count": len(folders)}, account_id)

    def add_server_folders_to_tree(self, account_id: str) -> None:
        """Custom server folders of the account as a hierarchy (§10.2), parents first."""
        folders = self._list_account_folders(account_id)
        by_id = {str(f.get("id")): f for f in folders if f.get("id")}
        custom = [f for f in folders if not is_fixed_folder(f)]
        for f in sorted(custom, key=lambda f: folder_depth(f, by_id)):
            self.add_custom_folder_node(account_id, f, by_id)
