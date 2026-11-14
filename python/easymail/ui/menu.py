"""Czech (cs-CZ) Menu bar generation from Action Registry (section 26)."""

from typing import Callable, Dict, Optional
import wx

from easymail.actions.registry import ActionRegistry, get_default_registry


def show_about_dialog(parent: Optional[wx.Window] = None) -> None:
    """Display the About EasyMail dialog per section 26.6."""
    info = wx.adv.AboutDialogInfo() if hasattr(wx, "adv") and hasattr(wx.adv, "AboutDialogInfo") else None
    
    name = "EasyMail"
    version = "3.0.0"
    copyright_text = "© Martin Baláž, 2026"
    description = (
        "Přístupný, bezpečný a spolehlivý poštovní klient pro Windows a Linux.\n"
        "Navrženo s důrazem na špičkovou ovladatelnost z klávesnice a podporu odečítačů obrazovky."
    )

    if info:
        info.SetName(name)
        info.SetVersion(version)
        info.SetCopyright(copyright_text)
        info.SetDescription(description)
        wx.adv.AboutBox(info, parent)
    else:
        # Fallback native message dialog
        msg = f"{name} {version}\n\n{copyright_text}\n\n{description}"
        wx.MessageBox(msg, "O aplikaci EasyMail", wx.OK | wx.ICON_INFORMATION, parent)


class EasyMailMenuBar(wx.MenuBar):
    """Accessible menu bar configured from the central Action Registry."""

    def __init__(self, registry: Optional[ActionRegistry] = None, dispatcher: Optional[Callable[[str], None]] = None):
        super().__init__()
        self.registry = registry or get_default_registry()
        self.dispatcher = dispatcher
        self.menu_item_map: Dict[int, str] = {}

        self._build_file_menu()
        self._build_edit_menu()
        self._build_view_menu()
        self._build_message_menu()
        self._build_tools_menu()
        self._build_help_menu()

    def _append_action(self, menu: wx.Menu, action_id: str, is_check: bool = False) -> Optional[wx.MenuItem]:
        action = self.registry.get(action_id)
        if not action:
            return None

        text = action.name_cs
        if action.current_shortcut:
            text = f"{text}\t{action.current_shortcut}"

        item_id = wx.NewIdRef()
        kind = wx.ITEM_CHECK if is_check else wx.ITEM_NORMAL
        item = wx.MenuItem(menu, item_id, text, action.description_cs, kind)
        menu.Append(item)
        self.menu_item_map[item_id] = action_id

        # Bind event
        if self.dispatcher:
            wx.GetApp().Bind(
                wx.EVT_MENU,
                lambda evt, aid=action_id: self.dispatcher(aid),
                id=item_id,
            )

        return item

    def _build_file_menu(self) -> None:
        menu = wx.Menu()
        self._append_action(menu, "msg.new")
        self._append_action(menu, "folder.new")
        menu.AppendSeparator()
        self._append_action(menu, "sync.all")
        self._append_action(menu, "sync.outbox")
        self._append_action(menu, "app.offline_toggle", is_check=True)
        menu.AppendSeparator()
        self._append_action(menu, "file.open_eml")
        self._append_action(menu, "file.save_as")
        self._append_action(menu, "file.import_export")
        menu.AppendSeparator()
        self._append_action(menu, "tools.accounts")
        self._append_action(menu, "file.print")
        menu.AppendSeparator()
        self._append_action(menu, "app.exit")
        self.Append(menu, "&Soubor")

    def _build_edit_menu(self) -> None:
        menu = wx.Menu()
        self._append_action(menu, "edit.undo")
        self._append_action(menu, "edit.redo")
        menu.AppendSeparator()
        self._append_action(menu, "edit.find_in_msg")
        self._append_action(menu, "edit.find_next")
        self._append_action(menu, "edit.search_messages")
        self._append_action(menu, "edit.quick_filter")
        menu.AppendSeparator()
        self._append_action(menu, "msg.delete")
        self._append_action(menu, "msg.delete_permanent")
        menu.AppendSeparator()
        self._append_action(menu, "folder.properties")
        self.Append(menu, "&Úpravy")

    def _build_view_menu(self) -> None:
        menu = wx.Menu()
        self._append_action(menu, "view.toggle_preview")
        self._append_action(menu, "view.sort_date")
        self._append_action(menu, "view.toggle_threads", is_check=True)
        menu.AppendSeparator()
        self._append_action(menu, "view.extract_links")
        self._append_action(menu, "view.extract_attachments")
        self._append_action(menu, "view.raw_source")
        self.Append(menu, "&Zobrazit")

    def _build_message_menu(self) -> None:
        menu = wx.Menu()
        self._append_action(menu, "msg.new")
        self._append_action(menu, "msg.reply")
        self._append_action(menu, "msg.reply_all")
        self._append_action(menu, "msg.forward")
        menu.AppendSeparator()
        self._append_action(menu, "msg.move")
        self._append_action(menu, "msg.copy")
        menu.AppendSeparator()
        self._append_action(menu, "msg.mark_read")
        self.Append(menu, "Zp&ráva")

    def _build_tools_menu(self) -> None:
        menu = wx.Menu()
        self._append_action(menu, "tools.contacts")
        self._append_action(menu, "tools.shortcuts")
        self._append_action(menu, "tools.rules")
        menu.AppendSeparator()
        self._append_action(menu, "tools.empty_trash")
        self._append_action(menu, "tools.db_maintenance")
        menu.AppendSeparator()
        self._append_action(menu, "tools.settings")
        self.Append(menu, "&Nástroje")

    def _build_help_menu(self) -> None:
        menu = wx.Menu()
        self._append_action(menu, "help.shortcuts")
        self._append_action(menu, "help.audio_test")
        self._append_action(menu, "help.event_log")
        menu.AppendSeparator()
        self._append_action(menu, "help.about")
        self.Append(menu, "Nápov&ěda")
