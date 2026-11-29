"""Czech (cs-CZ) menu bar generated from the Action Registry (section 26).

Every item comes from the registry. An item is enabled only when the window
has a handler for its action (§26: an item MUST NOT appear functional without
one); shortcuts are shown after a tab so screen readers announce them.
"""

from typing import Callable, Dict, List, Optional

import wx

from easymail.actions.registry import ActionRegistry, get_default_registry, is_linux_platform

from easymail import __version__ as APP_VERSION  # noqa: E402

THIRD_PARTY = (
    "wxPython / wxWidgets (wxWindows Library Licence), Python (PSF License), "
    "Rust, Tokio, PyO3 (MIT / Apache-2.0), SQLite (public domain), "
    "SQLCipher (BSD-style), OpenSSL / native-tls (Apache-2.0 / MIT)"
)

# Menu layout (§26). None = separator.
MENU_LAYOUT: List[tuple] = [
    ("&Soubor", [
        "msg.new", "folder.new", None,
        "sync.all", "sync.outbox", "app.offline_toggle", None,
        "file.open_eml", "file.save_as", "file.import_export", None,
        "tools.accounts", "file.print", None,
        "app.exit",
    ]),
    ("Ú&pravy", [
        "edit.undo", "edit.redo", None,
        "edit.cut", "edit.copy", "edit.paste", "edit.select_all", None,
        "edit.find_in_msg", "edit.find_next", "edit.search_messages", "edit.quick_filter", None,
        "msg.delete", "msg.delete_permanent", None,
        "folder.rename", "folder.delete", "folder.properties",
    ]),
    ("&Zobrazit", [
        "view.toggle_preview", "view.toggle_search", "view.toggle_statusbar", "view.html_mode", "view.compact_braille", "view.list_columns", None,
        ("Seřadit &podle", [
            "view.sort_date", "view.sort_sender", "view.sort_subject", "view.sort_size", "view.sort_read",
            None, "view.sort_descending",
        ]),
        "view.toggle_threads",
        ("&Filtr", ["view.filter_all", "view.filter_unread", "view.filter_starred", "view.filter_attachments"]),
        None,
        "view.extract_links", "view.extract_attachments", "view.raw_source",
    ]),
    ("Zp&ráva", [
        "msg.new", "msg.reply", "msg.reply_all", "msg.forward", "msg.undo_send", None,
        "msg.move", "msg.copy", None,
        "msg.mark_read", "msg.mark_all_read", "msg.toggle_star", "msg.mark_spam", "msg.not_spam", None,
        "msg.add_sender_contact", "msg.rule_from_sender",
    ]),
    ("&Nástroje", [
        "tools.contacts", "tools.shortcuts", "tools.rules", None,
        "tools.empty_trash", "tools.db_maintenance", None,
        "tools.settings",
    ]),
    ("Nápov&ěda", ["help.manual", "help.shortcuts", "help.audio_test", "help.event_log", "help.diagnostics", None, "help.about"]),
]


def menu_layout(platform: Optional[str] = None) -> List[tuple]:
    """MENU_LAYOUT for the platform. Linux: Settings at the end of Edit, as
    in GNOME applications (Úpravy, Předvolby); Windows: in Tools (§26.5).
    ADR 0015."""
    if not is_linux_platform(platform):
        return MENU_LAYOUT
    layout: List[tuple] = []
    for title, entries in MENU_LAYOUT:
        entries = [e for e in entries if e != "tools.settings"]
        while entries and entries[-1] is None:
            entries.pop()
        if title == "Ú&pravy":
            entries += [None, "tools.settings"]
        layout.append((title, entries))
    return layout


def settings_menu_name(platform: Optional[str] = None) -> str:
    """The menu that holds Settings, as the manual names it."""
    return "Úpravy" if is_linux_platform(platform) else "Nástroje"


def show_about_dialog(parent: Optional[wx.Window] = None) -> None:
    """About EasyMail (§26.6): name, version, licence, copyright and third-party components."""
    text = (
        f"EasyMail {APP_VERSION}\n\n"
        "© Martin Baláž, 2026\n\n"
        "Přístupný, bezpečný a spolehlivý poštovní klient pro Windows a Linux, "
        "ovladatelný z klávesnice a s podporou odečítačů obrazovky a braillských řádků.\n\n"
        "Licence: GNU General Public License verze 3 nebo novější (GPL-3.0-or-later). "
        "Program smíte šířit a upravovat za podmínek této licence. Je poskytován bez jakékoli záruky. "
        "Plné znění licence je v souboru LICENSE.txt ve složce programu.\n\n"
        "Zdrojový kód: https://github.com/balaz-martin/easymail\n\n"
        f"Komponenty třetích stran: {THIRD_PARTY}."
    )
    # A plain message box: its text is fully readable by screen readers.
    wx.MessageBox(text, "O aplikaci EasyMail", wx.OK | wx.ICON_INFORMATION, parent)


class EasyMailMenuBar(wx.MenuBar):
    """Accessible menu bar configured from the central Action Registry."""

    def __init__(
        self,
        registry: Optional[ActionRegistry] = None,
        dispatcher: Optional[Callable[[str], None]] = None,
        is_available: Optional[Callable[[str], bool]] = None,
        is_checked: Optional[Callable[[str], bool]] = None,
    ):
        super().__init__()
        self.registry = registry or get_default_registry()
        self.dispatcher = dispatcher
        self.is_available = is_available or (lambda _aid: dispatcher is not None)
        self.is_checked = is_checked or (lambda _aid: False)
        self.menu_item_map: Dict[int, str] = {}
        self.items_by_action: Dict[str, List[wx.MenuItem]] = {}
        for title, entries in menu_layout():
            self.Append(self._build_menu(entries), title)

    def _build_menu(self, entries: list) -> wx.Menu:
        menu = wx.Menu()
        for entry in entries:
            if entry is None:
                menu.AppendSeparator()
            elif isinstance(entry, tuple):
                menu.AppendSubMenu(self._build_menu(entry[1]), entry[0])
            else:
                self._append_action(menu, entry)
        return menu

    def _append_action(self, menu: wx.Menu, action_id: str, is_check: bool = False) -> Optional[wx.MenuItem]:
        action = self.registry.get(action_id)
        if not action:
            return None

        text = action.name_cs
        if action.current_shortcut and action.is_enabled:
            text = f"{text}\t{action.current_shortcut}"

        item_id = wx.NewIdRef()
        if action.radio_group:
            kind = wx.ITEM_RADIO
        else:
            kind = wx.ITEM_CHECK if (is_check or action.checkable) else wx.ITEM_NORMAL
        item = wx.MenuItem(menu, item_id, text, action.description_cs, kind)
        menu.Append(item)
        self.menu_item_map[item_id] = action_id
        self.items_by_action.setdefault(action_id, []).append(item)
        item.Enable(bool(action.is_enabled and self.is_available(action_id)))
        if kind in (wx.ITEM_CHECK, wx.ITEM_RADIO):
            item.Check(bool(self.is_checked(action_id)))

        if self.dispatcher:
            wx.GetApp().Bind(wx.EVT_MENU, lambda evt, aid=action_id: self._dispatch(aid), id=item_id)
        return item

    def _dispatch(self, action_id: str) -> None:
        self.dispatcher(action_id)
        # wx ticks a check item itself on click; show the real state (an
        # action can fail, e.g. offline mode that could not be switched).
        self.refresh_checks()

    def refresh_checks(self) -> None:
        """Every check and radio item shows the window's current state, also
        after a change made by a keyboard shortcut (called when a menu opens)."""
        for action_id, items in self.items_by_action.items():
            for item in items:
                if item.IsCheckable():
                    checked = bool(self.is_checked(action_id))
                    if item.IsChecked() != checked:
                        item.Check(checked)

    def set_checked(self, action_id: str, checked: bool) -> None:
        for item in self.items_by_action.get(action_id, []):
            if item.IsCheckable():
                item.Check(checked)

    def enabled_action_ids(self) -> List[str]:
        return [aid for aid, items in self.items_by_action.items() if any(i.IsEnabled() for i in items)]
