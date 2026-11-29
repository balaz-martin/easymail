"""Main application window per specification sections 10, 11, 13, 14, 15, 26 and 27.

The window itself owns the layout, the folder tree, the message list and the
dialogs; drafts/outbox, backend events, search and the preview pane live in
the mixins of main_outbox, main_events, main_search and main_preview.

Layout:
  1. Folder and account tree (Ctrl+1)
  2. Message list (Ctrl+2) using virtual ListCtrl for non-blocking 5,000+ item performance
  3. Message preview (Ctrl+3, toggle F8)
  4. Separate Message Reader Window (Enter/Escape)
  5. Message Composer Window (Ctrl+N, Ctrl+R, Ctrl+Shift+R, Ctrl+L)
  6. Stage 4 & 5 Productivity Dialogs (Contacts, Move/Copy, Rules, Event Log, Shortcuts, Import/Export)
"""

import itertools
import json
import operator
import threading
import time
from typing import Any, Dict, List, Optional
import wx

from easymail.ui.a11y_controls import folder_tree_class

from easymail.actions.registry import ActionRegistry, ActionScope, get_default_registry
from easymail.ui.account_manager_dialog import AccountManagerDialog
from easymail.ui.account_wizard import (
    AddAccountDialog,
    get_gui_session_path,
    strip_secrets,
)
from easymail.ui import sounds  # noqa: F401  (tests patch main_window.sounds)
from easymail.ui.composer_window import (
    MessageComposerWindow,
    extract_email_address,
    extract_email_addresses,
)
from easymail.ui.contacts_dialog import ContactsDialog
from easymail.ui.event_log_dialog import EventLog, EventLogDialog
from easymail.ui.import_export_dialog import ImportExportDialog
from easymail.ui.main_actions import (
    MainWindowActions,
    account_label,
    is_starred,
    is_unread,
    message_timestamp,
    read_state_from_flags,
    attachments_from_content_type,
    take_flag_state,
)
from easymail.ui.main_events import BackendEventsMixin
from easymail.ui.main_outbox import DraftsOutboxMixin, outbox_state_explanation
from easymail.ui.main_preview import MessagePreviewMixin
from easymail.ui.main_search import MessageSearchMixin, search_summary_text  # noqa: F401
# Helpers that moved to main_support stay importable from here.
from easymail.ui.main_support import (  # noqa: F401
    czech_count,
    folder_message_key,
    format_local_timestamp,
    id_folder_key,
    load_gui_session,
    message_source_folder,
    pending_flags_text,
    remote_error_text,
    save_gui_session,
)
from easymail.ui.menu import EasyMailMenuBar, show_about_dialog
from easymail.ui.message_list import VirtualMessageListCtrl, _TreeSelection
from easymail.ui.move_dialog import MoveMessageDialog, folder_label
from easymail.ui.reader_window import MessageReaderWindow, clean_display_text, clean_header_text
from easymail.ui.rules_dialog import MessageRulesDialog
from easymail.ui.settings_dialog import SettingsDialog
from easymail.ui.shortcut_manager_dialog import ShortcutManagerDialog
from easymail.ui.shortcuts import accelerator_entries
from easymail.settings import BY_KEY, Settings, keybinding_rows, load_keybindings


class EasyMailMainWindow(
    DraftsOutboxMixin,
    BackendEventsMixin,
    MessageSearchMixin,
    MessagePreviewMixin,
    MainWindowActions,
    wx.Frame,
):
    """Accessible three-pane main window for EasyMail."""

    # Rows shown per search; the summary still reports the full match count.
    SEARCH_RESULT_LIMIT = 500
    #: Newest messages shown at once when a folder opens; the rest follows (§10.5).
    FIRST_PAGE_SIZE = 200
    FULL_LIST_LIMIT = 100000
    #: Arrowing through the folder tree opens a folder only once the selection
    #: rests this long, so passing folders are neither loaded nor synchronised.
    FOLDER_SELECT_DELAY_MS = 120
    #: A message body not stored locally is fetched from the server only once
    #: the selection rests this long: arrowing past messages costs no downloads.
    BODY_FETCH_DELAY_MS = 150
    #: A folder opened again within this time is not synchronised again on
    #: opening (F5 and the periodic sync still do).
    FOLDER_RESYNC_SECONDS = 30.0

    # Older action names still dispatched by some controls.
    ACTION_ALIASES = {
        "msg.toggle_read": "msg.mark_read",
        "msg.mark_unread": "msg.mark_read",
        "msg.flag": "msg.toggle_star",
        "msg.star": "msg.toggle_star",
        "msg.toggle_flag": "msg.toggle_star",
        "contacts.show": "tools.contacts",
        "view.search": "edit.search_messages",
        "edit.search": "edit.search_messages",
        "edit.search_focus": "edit.search_messages",
    }

    # Actions on server messages that make no sense for a local draft.
    SERVER_MESSAGE_ACTIONS = frozenset({
        "msg.reply", "msg.reply_all", "msg.forward", "msg.move", "msg.copy",
        "msg.mark_read", "msg.mark_unread", "msg.toggle_read",
        "msg.flag", "msg.star", "msg.toggle_flag", "msg.toggle_star",
    })

    def __init__(
        self,
        core: Optional[Any] = None,
        registry: Optional[ActionRegistry] = None,
        title: str = "EasyMail",
    ):
        super().__init__(None, title=title, size=(1024, 700))
        self.core = core
        self.registry = registry or get_default_registry()
        # Persisted settings and shortcut overrides (§16, §27.3, §27.4).
        self.settings = Settings.load(core)
        load_keybindings(core, self.registry)
        self.registry.safe_single_letter = bool(self.settings.get("accessibility.safe_single_letter"))
        self._sync_timer: Optional[wx.Timer] = None
        self._mark_read_timer: Optional[wx.Timer] = None
        self._active_search = ""  # search term the list currently shows
        self._programmatic_selection = False
        self._mark_read_target: Optional[Dict[str, Any]] = None
        self.event_log = EventLog()

        self.accounts: List[Dict[str, Any]] = []
        self.messages: List[Dict[str, Any]] = []
        self.all_messages: List[Dict[str, Any]] = []
        self.open_readers: List[MessageReaderWindow] = []
        self.open_composers: List[MessageComposerWindow] = []
        self._current_selected_msg_id: Optional[str] = None
        self._current_folder_id: str = "INBOX"
        # Current folder view: unified INBOX of all accounts, or one account's Sent folder.
        self._view_role: str = "inbox"
        # Server folder shown in the "folder" view (Trash, Junk, custom).
        self._view_folder: Optional[Dict[str, Any]] = None
        # (outbox_id, subject) of the last message queued from a composer: target of "Zrušit odeslání".
        self._last_enqueued: Optional[tuple] = None
        # Subjects of messages queued in this session, for announcements (events carry no subject).
        self._outbox_subjects: Dict[str, str] = {}
        self._view_account_id: Optional[str] = None
        self._list_generation = 0
        # Bumped by every search, Escape and folder switch; stale results are dropped.
        self._search_generation = 0
        self.last_search_summary = ""
        # Body requests waiting for `message.body_loaded`/`body_failed` (one per message).
        self._body_requests_in_flight: set = set()
        # Fast moving through messages (§10.5): the message the preview shows
        # (one key press sends both "selected" and "focused"), the pending
        # server fetch of a body (only once the selection rests), folder records
        # per account (no database call on the GUI thread per folder switch) and
        # when each folder was last synchronised on demand.
        self._preview_msg: Optional[Dict[str, Any]] = None
        self._body_fetch_timer: Optional[wx.CallLater] = None
        self._folder_cache: Dict[str, List[Dict[str, Any]]] = {}
        self._folder_synced_at: Dict[tuple, float] = {}
        # Per account: which server folder is synchronised as Sent (or why none).
        self.sent_folder_info: Dict[str, Dict[str, Any]] = {}

        # Coalescing refresh timer and background list worker controls
        self._refresh_pending = False
        self._list_worker_running = False
        self._coalescing_timer: Optional[wx.Timer] = None

        self._init_view_state()

        # Menu bar
        self.menu_bar = EasyMailMenuBar(
            self.registry, dispatcher=self.on_action, is_available=self.has_action, is_checked=self.is_action_checked
        )
        self.SetMenuBar(self.menu_bar)
        # Ticks always show the real state when a menu opens (§11.1).
        self.Bind(wx.EVT_MENU_OPEN, self._on_menu_open)

        # Status bar
        self.status_bar = self.CreateStatusBar(2)
        self.status_bar.SetStatusWidths([-1, 150])
        self.SetStatusText("Připraveno", 0)
        self.SetStatusText("Online", 1)

        self._init_layout()
        self._setup_shortcuts()
        self._setup_event_timer()
        self.apply_settings(initial=True)

        # Load accounts from session or core upon startup and trigger initial sync
        wx.CallAfter(self._load_initial_state)

        self.Bind(wx.EVT_CLOSE, self.on_close)

    def _has_account_credential(self, account: Dict[str, Any]) -> bool:
        """Whether the core holds a credential for the account (the secret never reaches Python)."""
        if account.get("has_credential"):
            return True
        if not self.core or not hasattr(self.core, "has_account_credential"):
            return False
        acct_id = str(account.get("id") or "").strip()
        email = str(account.get("email_address") or "").strip().lower()
        for candidate in (acct_id, email):
            if not candidate:
                continue
            try:
                if self.core.has_account_credential(candidate):
                    return True
            except Exception:
                pass
        return False

    def _migrate_legacy_session_secret(self) -> None:
        """One-time migration of a password left in gui_session.json by earlier revisions.

        The password is handed to the core (which stores it in the OS credential
        store) and removed from the file. Afterwards the file holds no secrets.
        """
        try:
            path = get_gui_session_path()
            if not path.exists():
                return
            with open(path, "r", encoding="utf-8") as f:
                data = json.load(f)
        except Exception:
            return
        if not isinstance(data, dict):
            return
        secret = str(data.get("password") or data.get("credential") or "").strip()
        if not any(k in data for k in ("password", "credential")):
            return

        email_addr = (data.get("email") or data.get("email_address") or "").strip()
        if secret and email_addr and self.core:
            use_tls = data.get("use_tls", True)
            payload = {
                "id": data.get("account_id") or data.get("id") or f"acc:{email_addr.lower()}",
                "display_name": data.get("display_name") or email_addr,
                "email_address": email_addr,
                "password": secret,
                "provider": data.get("provider", "seznam"),
                "imap_host": data.get("imap_host", "imap.seznam.cz"),
                "imap_port": data.get("imap_port", 993),
                "imap_tls": "ssl_tls" if use_tls else "none",
                "smtp_host": data.get("smtp_host", "smtp.seznam.cz"),
                "smtp_port": data.get("smtp_port", 465),
                "smtp_tls": "ssl_tls" if use_tls else "none",
                "auth_method": data.get("auth_method", "password"),
            }
            try:
                self.core.execute("account.create", json.dumps(payload))
            except Exception:
                pass
        secret = ""

        try:
            with open(path, "w", encoding="utf-8") as f:
                json.dump(strip_secrets(data), f, indent=2, ensure_ascii=False)
        except Exception:
            pass

    def _load_initial_state(self) -> None:
        """Query existing accounts from the core, check stored credentials, load cached messages and start sync."""
        if not self.core:
            return

        # Earlier revisions kept a password in gui_session.json; move it to the core once.
        self._migrate_legacy_session_secret()

        try:
            parsed = None
            if hasattr(self.core, "list_accounts"):
                try:
                    raw_accs = self.core.list_accounts()
                    parsed = json.loads(raw_accs) if isinstance(raw_accs, str) else raw_accs
                except Exception:
                    parsed = None

            if not parsed:
                try:
                    raw_accs = self.core.query("account.list", None)
                    parsed = json.loads(raw_accs) if isinstance(raw_accs, str) else raw_accs
                except Exception:
                    parsed = None

            if isinstance(parsed, list) and len(parsed) > 0:
                self.accounts = []
                self.tree_folders.DeleteChildren(self.tree_root)

                has_valid_account = False
                first_inbox_item = None

                for acct in parsed:
                    acct_node = self._add_account_to_tree(acct)
                    if self._has_account_credential(acct):
                        has_valid_account = True
                        save_gui_session(acct)

                    # Find Inbox node to select it by default
                    if acct_node and acct_node.IsOk() and not first_inbox_item:
                        child, cookie = self.tree_folders.GetFirstChild(acct_node)
                        while child.IsOk():
                            txt = self.tree_folders.GetItemText(child)
                            if "Doručená pošta" in txt:
                                first_inbox_item = child
                                break
                            child, cookie = self.tree_folders.GetNextChild(acct_node, cookie)

                # Preload cached messages from local SQLite storage immediately
                self._load_cached_messages_sync()
                wx.CallAfter(self.startup_storage_tasks)

                if first_inbox_item:
                    self.tree_folders.SelectItem(first_inbox_item)

                if has_valid_account:
                    # Credential present in the OS credential store: sync without asking
                    self.on_action("sync.all")
                else:
                    # Account exists but no stored credential: open wizard for that account
                    first_acct = parsed[0]
                    wx.CallAfter(self.show_account_wizard, first_acct)
            else:
                # No accounts saved in persistent storage: show Add Account wizard
                wx.CallAfter(self.show_account_wizard)
        except Exception:
            wx.CallAfter(self.show_account_wizard)

    def _load_cached_messages_sync(self) -> None:
        """Load the current folder view from the local cache without blocking the GUI.

        Kept under its historical name; the database is read in a background thread.
        """
        if not self.core:
            return
        self._list_generation += 1
        self._trigger_background_list_messages(force=True)

    def refresh_accounts_and_state(self) -> None:
        """Reload accounts and message lists after changes in Account Manager."""
        if not self.core:
            return

        try:
            parsed = None
            if hasattr(self.core, "list_accounts"):
                try:
                    raw = self.core.list_accounts()
                    parsed = json.loads(raw) if isinstance(raw, str) else raw
                except Exception:
                    parsed = None

            if not parsed:
                try:
                    raw = self.core.query("account.list", None)
                    parsed = json.loads(raw) if isinstance(raw, str) else raw
                except Exception:
                    parsed = None

            self.accounts = []
            self.tree_folders.DeleteChildren(self.tree_root)

            if isinstance(parsed, list):
                for acct in parsed:
                    self._add_account_to_tree(acct)

            # Refresh messages for remaining accounts
            self._trigger_background_list_messages()
        except Exception:
            pass

    def _init_layout(self) -> None:
        """Create the three primary panes with accessibility attributes (§10.1).

        Everything sits on one root wx.Panel: a panel, not the frame, runs wx's
        keyboard navigation. Without it GTK moves Tab only between native GTK
        widgets (search box, message text) and skips the folder tree and the
        message list, which are wx's own controls there (Fedora, Orca).
        """
        self.root_panel = wx.Panel(self, style=wx.TAB_TRAVERSAL)
        self.root_panel.SetName("Hlavní okno EasyMail")
        root_sizer = wx.BoxSizer(wx.VERTICAL)
        self.root_panel.SetSizer(root_sizer)
        frame_sizer = wx.BoxSizer(wx.VERTICAL)
        frame_sizer.Add(self.root_panel, 1, wx.EXPAND)
        self.SetSizer(frame_sizer)
        self.splitter_horizontal = wx.SplitterWindow(
            self.root_panel, style=wx.SP_3D | wx.SP_LIVE_UPDATE
        )
        root_sizer.Add(self.splitter_horizontal, 1, wx.EXPAND)
        self.splitter_vertical = wx.SplitterWindow(
            self.splitter_horizontal, style=wx.SP_3D | wx.SP_LIVE_UPDATE
        )

        # Pane 1: Folder and account tree (Ctrl+1)
        self.tree_folders = folder_tree_class()(
            self.splitter_horizontal,
            style=wx.TR_DEFAULT_STYLE | wx.TR_HIDE_ROOT | wx.BORDER_THEME,
        )
        self.tree_folders.SetName("Strom účtů a složek")
        self.tree_folders.SetHelpText("Strom účtů a složek pošty. Pohyb šipkami.")
        self.tree_root = self.tree_folders.AddRoot("Kořen")
        self.tree_folders.Bind(wx.EVT_TREE_SEL_CHANGED, self._on_tree_selection_changed)
        # Enter (or double click) on a folder: open it now and go to its messages.
        self.tree_folders.Bind(wx.EVT_TREE_ITEM_ACTIVATED, self.on_tree_item_activated)
        # Context menu key / Shift+F10 / right click: folder actions.
        self.tree_folders.Bind(wx.EVT_TREE_ITEM_MENU, self.on_tree_context_menu)
        self.Bind(wx.EVT_WINDOW_DESTROY, self._on_destroy_stop_timers)

        # Pane 2: Message list container with search bar (Ctrl+2, Ctrl+Shift+F)
        self.panel_messages = wx.Panel(self.splitter_vertical)
        messages_sizer = wx.BoxSizer(wx.VERTICAL)

        # Search bar over message list
        search_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.lbl_search = wx.StaticText(self.panel_messages, label="Hledat ve zprávách:")
        self.lbl_search.SetName("Hledat ve zprávách:")
        self.txt_search = wx.TextCtrl(self.panel_messages, style=wx.TE_PROCESS_ENTER)
        self.txt_search.SetName("Hledat ve zprávách")
        self.txt_search.SetHelpText(
            "Hledá při psaní. Enter přejde na výsledky, Escape nebo smazání textu zobrazí celou složku."
        )
        self.txt_search.Bind(wx.EVT_TEXT_ENTER, self.on_search_enter)
        # Searching while typing, once the typing pauses; clearing the box
        # shows the whole folder again.
        self.txt_search.Bind(wx.EVT_TEXT, self.on_search_text)
        self._search_timer = wx.Timer(self)
        self.Bind(wx.EVT_TIMER, lambda _e: self._run_search(focus_results=False), self._search_timer)
        self.txt_search.Bind(wx.EVT_KEY_DOWN, self.on_search_key_down)

        search_sizer.Add(self.lbl_search, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, 6)
        search_sizer.Add(self.txt_search, 1, wx.EXPAND)
        messages_sizer.Add(search_sizer, 0, wx.EXPAND | wx.ALL, 6)
        self._search_sizer = search_sizer
        self.search_visible = True

        # The list's name for screen readers: MSAA names a list after the text
        # label created just before it (not after SetName), which used to be
        # "Hledat ve zprávách:". This label carries the open folder's name.
        self.lbl_message_list = wx.StaticText(self.panel_messages, label="Doručená pošta")
        messages_sizer.Add(self.lbl_message_list, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 6)

        # Virtual ListCtrl for instant 50,000+ item performance
        self.list_messages = VirtualMessageListCtrl(self.panel_messages)
        self.list_messages.SetName("Seznam zpráv")
        self.list_messages.SetHelpText("Seznam zpráv ve složce. Pohyb šipkami nahoru a dolů. Enter otevře zprávu.")
        self.list_messages.set_columns(self.settings.get("display.list_columns"))
        # Context menu key, Shift+F10 or right click: message actions and columns.
        self.list_messages.Bind(wx.EVT_CONTEXT_MENU, self.on_message_list_context_menu)
        self.list_messages.Bind(wx.EVT_LIST_ITEM_SELECTED, self.on_message_selected)
        self.list_messages.Bind(wx.EVT_LIST_ITEM_FOCUSED, self.on_message_selected)
        self.list_messages.Bind(wx.EVT_LIST_ITEM_ACTIVATED, self.on_message_activated)
        self.list_messages.Bind(wx.EVT_KEY_DOWN, self.on_message_list_key_down)
        messages_sizer.Add(self.list_messages, 1, wx.EXPAND)
        self.panel_messages.SetSizer(messages_sizer)

        # Pane 3: Message preview (Ctrl+3)
        self.preview_panel = wx.Panel(self.splitter_vertical, style=wx.BORDER_THEME)
        self.preview_panel.SetName("Náhled zprávy")
        preview_sizer = wx.BoxSizer(wx.VERTICAL)

        self.txt_preview_headers = wx.StaticText(
            self.preview_panel,
            label="Vyberte zprávu v seznamu k zobrazení náhledu.",
        )
        self.txt_preview_headers.SetName("Hlavičky náhledu zprávy")
        preview_sizer.Add(self.txt_preview_headers, 0, wx.ALL, 8)

        # Accessible label immediately before message body wx.TextCtrl
        lbl_preview_body = wx.StaticText(self.preview_panel, label="Text zprávy:")
        lbl_preview_body.SetName("Popisek textu zprávy")
        preview_sizer.Add(lbl_preview_body, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 4)

        # Message body text control
        self.txt_preview = wx.TextCtrl(
            self.preview_panel,
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_preview.SetName("Text zprávy")
        preview_sizer.Add(self.txt_preview, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)

        # Attachments pane in preview placed AFTER message body
        self.preview_attachments: List[Dict[str, Any]] = []
        self.lbl_preview_att_header = wx.StaticText(self.preview_panel, label="Přílohy:")
        self.lbl_preview_att_header.SetName("Popisek příloh")
        self.lbl_preview_att_header.Hide()
        preview_sizer.Add(self.lbl_preview_att_header, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 4)

        self.box_preview_att = wx.StaticBox(
            self.preview_panel, label="Přílohy (0)"
        )
        self.box_preview_att.SetName("Přílohy náhledu zprávy")
        preview_att_sizer = wx.StaticBoxSizer(self.box_preview_att, wx.HORIZONTAL)

        self.list_preview_att = wx.ListBox(self.box_preview_att, style=wx.LB_SINGLE)
        self.list_preview_att.SetName("Seznam příloh v náhledu")
        preview_att_sizer.Add(self.list_preview_att, 1, wx.EXPAND)

        self.btn_preview_save_att = wx.Button(self.box_preview_att, label="Uložit přílohu...")
        self.btn_preview_save_att.SetName("Uložit vybranou přílohu z náhledu")
        self.btn_preview_save_att.Bind(wx.EVT_BUTTON, self.on_save_preview_attachment)
        preview_att_sizer.Add(self.btn_preview_save_att, 0, wx.LEFT, 6)

        self.box_preview_att.Hide()
        self.list_preview_att.Hide()
        self.btn_preview_save_att.Hide()
        preview_sizer.Add(preview_att_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 8)

        self.preview_panel.SetSizer(preview_sizer)

        # Splitters setup
        self.splitter_vertical.SplitHorizontally(
            self.panel_messages, self.preview_panel, 350
        )
        self.splitter_horizontal.SplitVertically(
            self.tree_folders, self.splitter_vertical, 240
        )
        # Tab order follows creation order; the tree was created after the right
        # pane, so it would come last. Folders, then search, list and preview.
        self.tree_folders.MoveBeforeInTabOrder(self.splitter_vertical)

        self.preview_visible = True

    def _setup_event_timer(self) -> None:
        """Timer to safely poll events from EasyMailCore on the GUI thread (§3.2)."""
        if wx.GetApp() is None:
            return
        try:
            self.event_timer = wx.Timer(self)
            self.Bind(wx.EVT_TIMER, self.on_poll_events, self.event_timer)
            self.event_timer.Start(50)

            # Coalescing timer to batch UI list updates smoothly during fast sync
            self._coalescing_timer = wx.Timer(self)
            self.Bind(wx.EVT_TIMER, self._on_coalescing_timeout, self._coalescing_timer)
        except Exception:
            pass

    def _schedule_coalesced_refresh(self) -> None:
        """Schedule coalesced refresh to avoid event flooding in wxPython."""
        self._refresh_pending = True
        if self._coalescing_timer and not self._coalescing_timer.IsRunning():
            self._coalescing_timer.StartOnce(1000)

    def _on_coalescing_timeout(self, _event: wx.TimerEvent) -> None:
        """Trigger message list refresh when coalescing timer expires."""
        if self._refresh_pending:
            self._refresh_pending = False
            self._trigger_background_list_messages()

    def _trigger_background_list_messages(self, force: bool = False) -> None:
        """Load the current folder view from the local database in a background
        thread; the GUI thread never waits for the database (§3.2, §10.5).

        A newer request (folder switch) wins: results of older requests are dropped.
        """
        if not self.core:
            return
        if self._view_role == "drafts":
            self._reload_drafts()
            return
        if self._view_role == "outbox":
            self._reload_outbox()
            return
        if self._list_worker_running and not force:
            self._refresh_pending = True
            return

        self._list_worker_running = True
        folder_target = self._current_folder_id or "INBOX"
        generation = self._list_generation

        view = self._view_snapshot()
        order_state = self._order_state()
        known = {self._message_key(m): m for m in list(self.all_messages)}

        def load(limit: int) -> List[Dict[str, Any]]:
            if hasattr(self.core, "list_messages"):
                raw_msgs = self.core.list_messages(folder_target, limit)
            else:
                raw_msgs = self.core.query("message.list", json.dumps({"folder_id": folder_target, "limit": limit}))
            parsed = json.loads(raw_msgs) if isinstance(raw_msgs, str) else raw_msgs
            return parsed if isinstance(parsed, list) else []

        def stale() -> bool:
            return generation != self._list_generation  # a newer folder view was requested

        def _worker() -> None:
            # Step 1: the newest messages at once (a page costs about a
            # millisecond even in a folder with 80,000 messages).
            # Step 2: the whole folder; decoding and ordering tens of thousands
            # of rows takes seconds and happens here, never on the GUI thread
            # (§10.5). Work for a folder the user has already left is skipped.
            cached_msgs: List[Dict[str, Any]] = []
            prepared = None
            try:
                cached_msgs = load(self.FIRST_PAGE_SIZE)
                if stale():
                    cached_msgs = []
                    return
                prepared = self._prepare_loaded_view(cached_msgs, view, order_state, known)
                if len(cached_msgs) < self.FIRST_PAGE_SIZE:
                    return  # that was the whole folder
                wx.CallAfter(self._on_background_messages_loaded, cached_msgs, generation, prepared, True)
                shown = dict(known, **{self._message_key(m): m for m in prepared["rows"]})
                cached_msgs, prepared = [], None
                full = load(self.FULL_LIST_LIMIT)
                if stale():
                    return
                prepared = self._prepare_loaded_view(full, view, order_state, shown)
                cached_msgs = full
            except Exception:
                prepared = None
            finally:
                wx.CallAfter(self._on_background_messages_loaded, cached_msgs, generation, prepared)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_background_messages_loaded(self, incoming: List[Dict[str, Any]], generation: Optional[int] = None,
                                       prepared: Optional[Dict[str, Any]] = None, partial: bool = False) -> None:
        """Handle background messages arrival on GUI thread. `partial`: the
        first page of a large folder; the rest follows from the same worker."""
        if partial:
            if generation == self._list_generation and prepared is not None \
                    and prepared.get("view") == self._view_snapshot():
                self._apply_loaded_view(prepared)
                self.SetStatusText(f"{self._view_label()}: zobrazeno {len(self.messages)} nejnovějších zpráv, "
                                   "načítám ostatní…", 0)
            return
        try:
            if generation is not None and generation != self._list_generation:
                return  # result of an older folder view
            if incoming and prepared is not None and prepared.get("view") == self._view_snapshot():
                self._apply_loaded_view(prepared)
                self.SetStatusText(f"{self._view_label()}: {len(self.messages)} zpráv", 0)
            elif incoming:
                self._merge_incoming_messages(incoming)
                self.SetStatusText(f"{self._view_label()}: {len(self.messages)} zpráv", 0)
            elif not self.accounts:
                self.messages = []
                self.all_messages = []
                self._populate_message_list()
                self.SetStatusText("Žádné účty", 0)
            else:
                self._populate_message_list()
                self.SetStatusText(f"{self._view_label()}: {len(self.messages)} zpráv", 0)
            if self._view_role == "sent" and not self.messages:
                self.txt_preview_headers.SetLabel(self._sent_folder_explanation(self._view_account_id))
        finally:
            self._list_worker_running = False
            if self._refresh_pending:
                self._refresh_pending = False
                self._trigger_background_list_messages()

    def _sent_folder_explanation(self, account_id: Optional[str]) -> str:
        """Why the Sent view of an account is empty, in Czech (announced to screen readers)."""
        info = self.sent_folder_info.get(str(account_id or ""))
        err = getattr(self, "last_sync_error", None)
        if err and (not err.get("account_id") or err.get("account_id") == str(account_id or "")):
            return (
                "Poslední synchronizace se nezdařila, Odeslaná pošta proto nemusí být aktuální. "
                f"Kód chyby: {err.get('code')} {err.get('message_key')}".strip()
            )
        if not info:
            return "Odeslaná pošta zatím nebyla synchronizována. Spusťte synchronizaci (F5) a chvíli počkejte."
        if info.get("found"):
            return f"Odeslaná pošta se synchronizuje ze složky {info.get('sent_folder')} na serveru."
        names = ", ".join(str(n) for n in (info.get("folders") or [])) or "žádné"
        return (
            "Na serveru nebyla nalezena složka odeslané pošty. "
            f"Složky na serveru: {names}. Pošlete prosím tento seznam vývojáři."
        )

    def _view_label(self) -> str:
        if self._view_role == "folder":
            return folder_label(getattr(self, "_view_folder", None) or {})
        label = {"sent": "Odeslaná pošta", "drafts": "Koncepty", "outbox": "K odeslání"}.get(
            self._view_role, "Doručená pošta"
        )
        if self._view_role in ("inbox", "sent") and len(self.accounts) > 1 and self._view_account_id:
            acct = next((a for a in self.accounts if str(a.get("id")) == str(self._view_account_id)), None)
            if acct:
                label += f" ({account_label(acct)})"  # which account, when there are several
        return label

    def server_folder_for_node(self, account_id: str, data: Dict[str, Any]) -> Optional[Dict[str, Any]]:
        """Folder record (from the last sync) behind a tree node."""
        if data.get("role") in ("trash", "junk"):
            use = "\\trash" if data["role"] == "trash" else "\\junk"
            pick = lambda folders: next(  # noqa: E731
                (f for f in folders if str(f.get("special_use") or "").lower() == use), None)
        else:
            remote = data.get("remote_name")
            pick = lambda folders: next(  # noqa: E731
                (f for f in folders if f.get("remote_name") == remote), None)
        # The cached records first; a folder not in them (new on the server) is read again.
        return pick(self._cached_account_folders(account_id)) or pick(self._list_account_folders(account_id))

    def _show_empty_view(self, text: str) -> None:
        self._view_role = "unsynced"
        self._view_folder = None
        self._list_generation += 1
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.txt_preview_headers.SetLabel(text)
        self.SetStatusText(text, 0)

    def show_server_folder_view(self, account_id: str, folder: Dict[str, Any]) -> None:
        """Trash, Junk or a custom folder: stored messages at once, then the
        folder's new headers are fetched from the server (on demand, §6.1)."""
        if folder.get("selectable") is False:
            self._show_empty_view(f"Složka {folder_label(folder)} na serveru neobsahuje zprávy, jen podsložky. "
                                  "Rozbalte ji šipkou doprava.")
            return
        self._view_role = "folder"
        self._view_account_id = account_id
        self._view_folder = folder
        self._current_folder_id = str(folder.get("id") or "")
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self._populate_message_list()
        self.SetStatusText(f"{self._view_label()}: načítám…", 0)
        self._trigger_background_list_messages(force=True)
        self.sync_open_folder()

    def sync_open_folder(self, force: bool = False) -> bool:
        """Fetch new headers of the open folder at once (on demand): Trash,
        Junk, custom folders, and Sent. Sent is also part of every sync, but
        only after the whole inbox, which can take long for a large mailbox.
        A folder opened again within FOLDER_RESYNC_SECONDS is not fetched
        again (moving back and forth between folders stays fast); `force`
        fetches anyway. Returns whether a sync was started."""
        if not self.core or self._core_offline():
            return False
        if self._view_role == "sent" and self._view_account_id:
            params = {"account_id": self._view_account_id, "role": "sent"}  # the core finds the folder
        elif self._view_role == "folder" and self._view_folder:
            params = {"account_id": self._view_account_id, "folder": self._view_folder.get("remote_name")}
        else:
            return False
        key = (str(params["account_id"]), str(params.get("folder") or params.get("role")))
        now = time.monotonic()
        last = self._folder_synced_at.get(key)
        if not force and last is not None and now - last < self.FOLDER_RESYNC_SECONDS:
            return False
        try:
            self.core.execute("sync.folder", json.dumps(params))
            self._folder_synced_at[key] = now
            return True
        except Exception as e:
            self.SetStatusText(f"Složku se nepodařilo synchronizovat ({getattr(e, 'code', e)}).", 0)
            return False

    def view_folder_special_use(self) -> str:
        folder = getattr(self, "_view_folder", None) if self._view_role == "folder" else None
        return str((folder or {}).get("special_use") or "").lower()

    def show_folder_view(self, role: str, account_id: Optional[str] = None) -> None:
        """Switch the message list to a folder view and load it in the background."""
        self._view_role = role
        # Every account has its own inbox; without an account (start-up) all inboxes.
        self._view_account_id = account_id if role in ("sent", "inbox") else None
        if role == "sent":
            self._current_folder_id = f"{account_id}:SENT"
        else:
            self._current_folder_id = f"{account_id}:INBOX" if account_id else "INBOX"
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self._populate_message_list()
        self.SetStatusText(f"{self._view_label()}: načítám…", 0)
        self._trigger_background_list_messages(force=True)
        if role == "sent":
            self.sync_open_folder()

    # --- Drafts folder (§12, §29 step 7) -------------------------------------


    # --- Outbox: queued, failed and ambiguous outgoing messages (§7.1, §7.2) --


    def _add_account_to_tree(self, account_data: Dict[str, Any]) -> wx.TreeItemId:
        # Avoid duplicate tree additions
        acct_id = account_data.get("id")
        email_addr = account_data.get("email_address", "").strip().lower()

        # Check if already present in self.accounts
        for existing in self.accounts:
            if (acct_id and existing.get("id") == acct_id) or (
                email_addr and existing.get("email_address", "").strip().lower() == email_addr
            ):
                existing.update(account_data)

                # Find and return the actual account TreeItemId node instead of self.tree_root
                child, cookie = self.tree_folders.GetFirstChild(self.tree_root)
                while child.IsOk():
                    display_text = self.tree_folders.GetItemText(child)
                    if (
                        display_text == (account_data.get("display_name") or "")
                        or display_text == (account_data.get("email_address") or "")
                        or display_text == (existing.get("display_name") or "")
                        or display_text == (existing.get("email_address") or "")
                    ):
                        return child
                    child, cookie = self.tree_folders.GetNextChild(self.tree_root, cookie)
                return self.tree_root

        self.accounts.append(account_data)
        acct_node = self.tree_folders.AppendItem(self.tree_root, account_label(account_data))

        acct_key = str(account_data.get("id") or "")
        self.tree_folders.SetItemData(acct_node, {"account_id": acct_key, "role": "inbox"})
        for label, role in (
            ("Doručená pošta", "inbox"),
            ("Odeslaná pošta", "sent"),
            ("Koncepty", "drafts"),
            ("K odeslání", "outbox"),
            ("Koš", "trash"),
            ("Nevyžádaná pošta (Spam)", "junk"),
        ):
            node = self.tree_folders.AppendItem(acct_node, label)
            self.tree_folders.SetItemData(node, {"account_id": acct_key, "role": role})

        self.add_server_folders_to_tree(acct_key)
        self.tree_folders.Expand(acct_node)
        return acct_node

    @staticmethod
    def message_role(item: Dict[str, Any]) -> str:
        """Folder role of a message: from the sync header or from its id
        (`acc:…:INBOX|SENT|M<hex>:uid`)."""
        role = item.get("folder_role")
        if role in ("inbox", "sent", "folder"):
            return role
        key = id_folder_key(str(item.get("id") or ""))
        if key == "SENT":
            return "sent"
        return "folder" if key.startswith("M") and key != "M" else "inbox"

    def _view_snapshot(self) -> tuple:
        """(role, account, folder) of the open view; plain values, safe to read from a worker."""
        folder = getattr(self, "_view_folder", None) or {}
        return (self._view_role, str(self._view_account_id or ""), str(folder.get("remote_name") or ""))

    def _order_state(self) -> tuple:
        if not hasattr(self, "_sort_key"):
            self._init_view_state()
        return (self._sort_key, self._sort_descending, self._filter, self._threads)

    @staticmethod
    def _message_key(m: Dict[str, Any]) -> str:
        return str(m.get("id") or m.get("uid") or "")

    def _matches_view(self, item: Dict[str, Any], view: Optional[tuple] = None) -> bool:
        role, account, folder = view or self._view_snapshot()
        if self.message_role(item) != role:
            return False
        if role == "sent":
            return str(item.get("account_id") or "") == account
        if role == "inbox" and account:
            return str(item.get("account_id") or "") == account  # this account's inbox only
        if role == "folder":
            return str(item.get("account_id") or "") == account and str(item.get("folder") or "") == folder
        return True

    def _prepare_messages(self, incoming: List[Dict[str, Any]], account_id: Optional[str] = None,
                          view: Optional[tuple] = None) -> List[Dict[str, Any]]:
        """Rows of the view from stored or synced headers: local ids, decoded
        header texts. Pure (no wx), so it can run on a worker thread."""
        view = view or self._view_snapshot()
        cleaned_incoming = []
        for m in incoming:
            item = dict(m)
            if account_id and not item.get("account_id"):
                item["account_id"] = account_id
            uid_val = item.get("uid")
            role = self.message_role(item)
            if uid_val is not None and (not item.get("id") or str(item.get("id")).isdigit()):
                acct = item.get("account_id")
                key = {"sent": "SENT", "folder": folder_message_key(str(item.get("folder") or ""))}.get(role, "INBOX")
                item["id"] = f"{acct}:{key}:{uid_val}" if acct else str(uid_val)
            item["folder_role"] = role
            if not self._matches_view(item, view):
                continue
            item["subject"] = clean_header_text(item.get("subject", ""))
            if role == "sent":
                item.setdefault("from_sender", clean_header_text(item.get("sender", "")))
                to = clean_header_text(item.get("recipients", "")) or "(bez příjemce)"
                item["sender"] = to if str(to).startswith("Komu:") else f"Komu: {to}"
            else:
                item["sender"] = clean_header_text(item.get("sender", ""))
            item["date"] = clean_header_text(item.get("date", ""))
            read_state_from_flags(item)
            if item.get("has_attachments") is None and item.get("content_type"):
                item["has_attachments"] = attachments_from_content_type(item["content_type"])
            message_timestamp(item)  # computed once, cached on the row
            cleaned_incoming.append(item)
        return cleaned_incoming

    def _prepare_loaded_view(self, incoming: List[Dict[str, Any]], view: tuple, order_state: tuple,
                             known: Dict[str, Dict[str, Any]]) -> Dict[str, Any]:
        """Worker part of a folder load: the complete, ordered view. Rows already
        shown keep their dict (reader windows and the list share it); status
        changes are only recorded here and applied on the GUI thread."""
        rows: List[Dict[str, Any]] = []
        status_updates = []
        for item in self._prepare_messages(incoming, None, view):
            old = known.get(self._message_key(item))
            if old is None:
                rows.append(item)
                continue
            if is_unread(old) != is_unread(item) or is_starred(old) != is_starred(item):
                status_updates.append((old, item))
            rows.append(old)
        rows.sort(key=lambda x: int(x.get("uid") or 0), reverse=True)
        ordered = self.ordered_view(rows, order_state)
        return {"view": view, "order": order_state, "rows": rows, "ordered": ordered,
                "ids": {self._message_key(m) for m in rows}, "status": status_updates}

    def _apply_loaded_view(self, prepared: Dict[str, Any]) -> None:
        """GUI part of a folder load: swap the prepared view in. Live headers
        that arrived meanwhile and are not stored yet are kept."""
        for row, fresh in prepared["status"]:
            take_flag_state(row, fresh)
        rows, ordered = prepared["rows"], prepared["ordered"]
        ids = prepared["ids"]
        extras = [m for m in self.all_messages if self._message_key(m) not in ids]
        if extras:
            rows = sorted(rows + extras, key=lambda x: int(x.get("uid") or 0), reverse=True)
            ordered = self.ordered_view(rows)
        elif prepared["order"] != self._order_state():
            ordered = self.ordered_view(rows)
        self.all_messages = rows
        if self._active_search:
            self._refresh_search()  # the search stays; its result follows the new data
            return
        self.messages = ordered
        self._populate_message_list()

    def _merge_incoming_messages(self, incoming: List[Dict[str, Any]], account_id: Optional[str] = None) -> int:
        """Merge messages of the current folder view and return the number of new ones.

        Live sync headers get the same id as stored messages (`acc:…:INBOX|SENT:uid`),
        so a message is never listed twice; headers of other folders are ignored here
        (the backend stores them). Lookups go through an id index, so a batch
        costs O(n) even in a folder with 100,000 messages.
        """
        if not incoming:
            return 0
        cleaned_incoming = self._prepare_messages(incoming, account_id)
        if not cleaned_incoming:
            return 0

        index = {str(m.get("id") or m.get("uid") or ""): m for m in self.all_messages}
        index.pop("", None)
        new_items = []
        changed = False
        for c_item in cleaned_incoming:
            old = index.get(self._message_key(c_item))
            if old is None:
                new_items.append(c_item)
            elif take_flag_state(old, c_item):
                changed = True

        if not new_items:
            if changed:
                self._populate_message_list()
            return 0

        uid = lambda x: int(x.get("uid") or 0)  # noqa: E731
        new_items.sort(key=uid, reverse=True)
        if not self.all_messages or uid(new_items[-1]) > uid(self.all_messages[0]):
            combined = new_items + list(self.all_messages)  # newer mail: no re-sort needed
        else:
            combined = sorted(list(self.all_messages) + new_items, key=uid, reverse=True)
        self.all_messages = combined
        if self._active_search:
            self._refresh_search()  # new mail is shown only if it matches
            return len(new_items)
        self.messages = self._ordered_with(new_items, combined)
        self._populate_message_list()

        return len(new_items)

    def _ordered_with(self, new_items: List[Dict[str, Any]], combined: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
        """View order after adding `new_items`. When the new rows all sort
        before the current view (new mail, sorted by date), they are put in
        front instead of sorting the whole folder again (§10.5)."""
        sort_key, descending, _filter, threads = self._order_state()
        if threads or not self.messages:
            return self.ordered_view(combined)
        ordered_new = self.ordered_view(new_items)
        if not ordered_new:
            return list(self.messages)
        key, reverse = self.order_key(sort_key, descending)
        last_new, first_old = key(ordered_new[-1]), key(self.messages[0])
        if (last_new >= first_old) if reverse else (last_new <= first_old):
            return ordered_new + self.messages
        return self.ordered_view(combined)

    def _populate_message_list(self, preferred_index: int = 0) -> None:
        """Update virtual ListCtrl count and preserve screen reader focus and selection (§10.1)."""
        count = len(self.messages)
        if count == 0:
            self.list_messages.set_items([])
            self.txt_preview.Clear()
            self._preview_msg = None
            self._update_preview_attachments([])
            self.txt_preview_headers.SetLabel("Žádné zprávy.")
            return

        cur_sel = self.list_messages.GetFirstSelected()
        target_idx = preferred_index
        selected_id = self._current_selected_msg_id
        if selected_id:
            # The selected row usually still shows it: checked before searching.
            def key_of(m: Dict[str, Any]) -> str:
                return str(m.get("id") or m.get("uid") or "")

            if 0 <= cur_sel < count and key_of(self.messages[cur_sel]) == selected_id:
                target_idx = cur_sel
            else:
                for i, m in enumerate(self.messages):
                    if key_of(m) == selected_id:
                        target_idx = i
                        break
        elif cur_sel != wx.NOT_FOUND and 0 <= cur_sel < count:
            target_idx = cur_sel

        target_idx = max(0, min(target_idx, count - 1))

        self.list_messages.set_items(self.messages)
        self.list_messages.Refresh()

        if count > 0:
            # Selected by the application (folder opened, sync batch), not by
            # the user: this never counts as having read the message.
            self._programmatic_selection = True
            try:
                self.list_messages.Select(target_idx)
                self.list_messages.Focus(target_idx)
            finally:
                self._programmatic_selection = False

    def _remove_message_from_list_and_refocus(self, msg_id: Optional[str]) -> None:
        if not msg_id:
            return
        key = str(msg_id)
        # str(uid) == key for an int uid, without str() per message.
        key_int = int(key) if key.isdigit() and str(int(key)) == key else None

        def hit(m: Dict[str, Any]) -> bool:
            # Same result as str(m.get("id")) == key or str(m.get("uid")) == key.
            mid = m.get("id")
            if mid == key or (mid.__class__ is not str and str(mid) == key):
                return True
            uid = m.get("uid")
            if uid.__class__ is int:
                return uid == key_int
            return uid == key if uid.__class__ is str else str(uid) == key

        # One pass per list (§10.5: a delete in a folder of 100,000 messages
        # stays under 50 ms on the GUI thread).
        hits = [i for i, m in enumerate(self.messages) if hit(m)]
        target_idx = hits[0] if hits else -1
        removed = self.messages[target_idx] if hits else None
        if len(hits) == 1:
            self.messages = self.messages[:target_idx] + self.messages[target_idx + 1:]
        elif hits:
            self.messages = [m for m in self.messages if not hit(m)]
        # A full message id (not a bare uid) names one message, listed once in
        # all_messages (see _merge_incoming_messages): found by identity.
        j = -1
        if len(hits) == 1 and key_int is None:
            j = next((n for n, same in enumerate(map(operator.is_, self.all_messages, itertools.repeat(removed)))
                      if same), -1)
        if j >= 0:
            self.all_messages = self.all_messages[:j] + self.all_messages[j + 1:]
        else:
            self.all_messages = [m for m in self.all_messages if not hit(m)]
        if removed is not None and self._current_selected_msg_id == str(removed.get("id") or removed.get("uid") or ""):
            # The selected message is gone: the one now in its place gets the
            # selection, without searching the list for the deleted id.
            self._current_selected_msg_id = None

        if target_idx != -1:
            self._populate_message_list(preferred_index=target_idx)
            self.list_messages.SetFocus()

    def _on_tree_selection_changed(self, event: wx.TreeEvent) -> None:
        """Open the selected folder once the selection rests (see FOLDER_SELECT_DELAY_MS)."""
        item = event.GetItem()
        if not item.IsOk():
            return
        self._pending_folder_item = item
        timer = getattr(self, "_folder_select_timer", None)
        if timer is not None and timer.IsRunning():
            timer.Restart(self.FOLDER_SELECT_DELAY_MS)
        else:
            self._folder_select_timer = wx.CallLater(self.FOLDER_SELECT_DELAY_MS, self._open_pending_folder)

    def on_tree_item_activated(self, event: Any) -> None:
        """Enter on a folder: open it without waiting for the selection delay
        and move to the message list (the list fills in as it loads)."""
        item = event.GetItem() if event is not None else self.tree_folders.GetSelection()
        if item is None or not item.IsOk():
            return
        if item != self.tree_folders.GetSelection():
            self.tree_folders.SelectItem(item)
        timer = getattr(self, "_folder_select_timer", None)
        if timer is not None and timer.IsRunning():
            timer.Stop()
            self._open_pending_folder()  # the selection had not opened it yet
        self.list_messages.SetFocus()
        count = len(self.messages)
        self.SetStatusText(f"Seznam zpráv: {self._view_label()}"
                           + (f", {czech_count(count, 'zpráva', 'zprávy', 'zpráv')}." if count else "."), 0)

    def _on_destroy_stop_timers(self, event: wx.WindowDestroyEvent) -> None:
        """No timer of the window may fire into it once it is destroyed.

        wx.Timer(self) keeps a raw pointer to its owner; on GTK a timer that
        fires after the owner is gone crashes the process (SIGSEGV).
        """
        if not self or event.GetEventObject() is self:  # GTK: `self` already counts as deleted
            for attr, value in list(vars(self).items()):
                if isinstance(value, (wx.Timer, wx.CallLater)):
                    value.Stop()
                    if isinstance(value, wx.CallLater):
                        setattr(self, attr, None)
        event.Skip()

    def _open_pending_folder(self) -> None:
        item = getattr(self, "_pending_folder_item", None)
        self._pending_folder_item = None
        if item is None or not item.IsOk() or item != self.tree_folders.GetSelection():
            return
        self.on_folder_selected(_TreeSelection(item))


    def set_message_list_name(self, name: str) -> None:
        """Name of the message list as screen readers say it: the folder
        chosen in the tree (the label just before the list, see _init_layout)."""
        name = str(name or "").strip() or "Seznam zpráv"
        self.lbl_message_list.SetLabel(name.replace("&", "&&"))  # no mnemonic from "&" in a name
        self.list_messages.SetName(name)
        self.panel_messages.Layout()

    def on_folder_selected(self, event: wx.TreeEvent) -> None:
        item = event.GetItem()
        if not item.IsOk():
            return
        folder_name = self.tree_folders.GetItemText(item)
        data = self.tree_folders.GetItemData(item) or {}
        role = data.get("role") if isinstance(data, dict) else None
        account_id = data.get("account_id") if isinstance(data, dict) else None
        self.SetStatusText(f"Složka: {folder_name}", 0)
        self.set_message_list_name(folder_name)

        if role in ("inbox", "sent"):
            self.show_folder_view(role, account_id)
            return
        if role == "drafts":
            self.show_drafts_view(account_id)
            return
        if role == "outbox":
            self.show_outbox_view(account_id)
            return
        if role in ("trash", "junk") or (isinstance(data, dict) and data.get("remote_name")):
            folder = self.server_folder_for_node(str(account_id or ""), data)
            if folder:
                self.show_server_folder_view(str(account_id or ""), folder)
                return
            text = {"trash": "Na serveru nebyl nalezen koš tohoto účtu.",
                    "junk": "Na serveru nebyla nalezena složka nevyžádané pošty."}.get(
                str(role), f"Složka {folder_name} na serveru není známá.") + " Spusťte synchronizaci (F5)."
            self._show_empty_view(text)
            return

        # Folders that are not synchronised yet: say so instead of pretending to be empty.
        self._view_role = "unsynced"
        self._list_generation += 1
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.txt_preview_headers.SetLabel(f"Složka {folder_name} se zatím nesynchronizuje.")
        self.SetStatusText(f"Složka {folder_name} se zatím nesynchronizuje.", 0)

    def on_message_selected(self, event: Any) -> None:
        idx = event.GetIndex()
        if 0 <= idx < len(self.messages):
            msg = self.messages[idx]
            clean_sender = clean_header_text(msg.get("sender", ""))
            clean_subj = clean_header_text(msg.get("subject", ""))
            clean_date = clean_header_text(msg.get("date", ""))
            body = msg.get("body")
            msg_id = str(msg.get("id") or msg.get("uid") or "")
            self._current_selected_msg_id = msg_id
            if msg is self._preview_msg:
                # The same row again: one key press sends "selected" and
                # "focused", list refreshes re-select it. The preview already
                # shows it; only reading state is handled.
                if not (isinstance(msg.get("outbox"), dict) or isinstance(msg.get("draft"), dict)):
                    if self._user_selected_message():
                        self._schedule_mark_read(msg)
                return
            self._preview_msg = msg
            if self._body_fetch_timer is not None:
                self._body_fetch_timer.Stop()  # the previous message is no longer wanted

            if isinstance(msg.get("outbox"), dict):
                item = msg["outbox"]
                self.txt_preview_headers.SetLabel(
                    f"{msg.get('status')} | {clean_sender} | Předmět: {clean_subj} | Zařazeno: {clean_date}"
                )
                self._update_preview_attachments([])
                self.txt_preview.SetValue(outbox_state_explanation(item))
                self.SetStatusText(f"{msg.get('status')}: {clean_subj}. Enter otevře možnosti.", 0)
                return

            if isinstance(msg.get("draft"), dict):
                # Local draft: its text is already here; nothing to fetch from a server.
                self.txt_preview_headers.SetLabel(
                    f"Koncept | {clean_sender} | Předmět: {clean_subj} | Uloženo: {clean_date}"
                )
                self._update_preview_attachments([])
                self.txt_preview.SetValue(body or "")
                self.SetStatusText(f"Koncept: {clean_subj}, {clean_sender}. Enter koncept otevře.", 0)
                return

            self._show_preview_headers(msg)

            atts = msg.get("attachments", [])
            self._update_preview_attachments(atts)

            if body and body.strip():
                self.txt_preview.SetValue(clean_display_text(body))
                if not atts and self.core and not msg.get("body_loaded"):
                    self._request_message_body(msg, wait_for_rest=True)
            else:
                self.txt_preview.SetValue("Načítám tělo zprávy...")
                if self.core:
                    self._request_message_body(msg, wait_for_rest=True)

            auth = msg.get("authentication") or {}
            warning = f" {auth.get('text_cs')}" if auth.get("verdict") == "fail" and auth.get("text_cs") else ""
            self.SetStatusText(f"Zpráva: {clean_subj} od {clean_sender}.{warning}", 0)
            if self._user_selected_message():
                self._schedule_mark_read(msg)
            elif self._mark_read_timer is not None:
                self._mark_read_timer.Stop()

    def _user_selected_message(self) -> bool:
        """The user chose the row (keyboard or mouse in the list), as opposed
        to the application selecting it while loading or updating the list."""
        if getattr(self, "_programmatic_selection", False):
            return False
        focus = wx.Window.FindFocus()
        return focus is not None and focus in (self.list_messages, self.txt_preview)

    def _schedule_mark_read(self, msg: Dict[str, Any]) -> None:
        """Setting "mark read on display": immediately or after the set delay,
        and only if the same message is still selected then."""
        if self._mark_read_timer is not None:
            self._mark_read_timer.Stop()
        if not is_unread(msg) or msg.get("local_only") or not self.settings.get("display.mark_read_on_view"):
            return
        delay = int(self.settings.get("display.mark_read_delay") or 0)
        if delay <= 0:
            self.change_flag(msg, "seen", True, quiet=True)
            return
        if self._mark_read_timer is None:
            self._mark_read_timer = wx.Timer(self)
            self.Bind(wx.EVT_TIMER, lambda _e: self._mark_read_due(), self._mark_read_timer)
        self._mark_read_target = msg
        self._mark_read_timer.StartOnce(delay * 1000)

    def _mark_read_due(self) -> None:
        msg = getattr(self, "_mark_read_target", None)
        if msg is not None and self._get_selected_message() is msg and is_unread(msg):
            self.change_flag(msg, "seen", True, quiet=True)

    def on_message_activated(self, event: wx.ListEvent) -> None:
        idx = event.GetIndex()
        if 0 <= idx < len(self.messages):
            self.open_message_reader(self.messages[idx])

    def on_message_list_key_down(self, event: wx.KeyEvent) -> None:
        kc = event.GetKeyCode()
        if kc == wx.WXK_RETURN:
            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                self.open_message_reader(self.messages[idx])
                return
        elif not (event.ControlDown() or event.AltDown() or event.ShiftDown()) and 32 < kc < 127:
            # Single-letter shortcuts: off by default, enabled one by one (§11.1, §13).
            action_id = self.registry.single_letter_action(chr(kc), ActionScope.MESSAGE_LIST)
            if action_id:
                self.on_action(action_id)
                return
        event.Skip()

    def open_message_reader(self, msg: Dict[str, Any]) -> None:
        if isinstance(msg.get("draft"), dict):
            self.open_selected_draft(msg)
            return
        if isinstance(msg.get("outbox"), dict):
            self.handle_outbox_item(msg["outbox"])
            return
        # One Enter can reach us twice on GTK (key press and row activation of
        # the native list): one reading window.
        now = time.monotonic()
        last = getattr(self, "_last_reader_open", None)
        if last is not None and last[0] is msg and now - last[1] < 0.5:
            return
        self._last_reader_open = (msg, now)
        if is_unread(msg) and not msg.get("local_only") and self.settings.get("display.mark_read_on_view"):
            self.change_flag(msg, "seen", True, quiet=True)  # opened in its own window: read now
        reader = MessageReaderWindow(self, msg, core=self.core, accounts=self.accounts)
        self.open_readers.append(reader)
        reader.Bind(wx.EVT_CLOSE, lambda evt, r=reader: self._on_reader_closed(evt, r))
        reader.Show(True)

    def _on_reader_closed(self, event: wx.CloseEvent, reader: MessageReaderWindow) -> None:
        if reader in self.open_readers:
            self.open_readers.remove(reader)
        event.Skip()

    def open_new_composer(self, initial_draft: Optional[Dict[str, Any]] = None, title: str = "Nová zpráva") -> None:
        composer = MessageComposerWindow(
            self,
            core=self.core,
            registry=self.registry,
            accounts=self.accounts,
            initial_draft=initial_draft,
            title=title,
            settings=self.settings,
        )
        self.open_composers.append(composer)
        composer.Bind(wx.EVT_CLOSE, lambda evt, c=composer: self._on_composer_closed(evt, c))
        composer.Show(True)

    def _on_composer_closed(self, event: wx.CloseEvent, composer: MessageComposerWindow) -> None:
        if composer in self.open_composers:
            self.open_composers.remove(composer)
        event.Skip()

    def _get_selected_message(self) -> Optional[Dict[str, Any]]:
        idx = self.list_messages.GetFirstSelected()
        if 0 <= idx < len(self.messages):
            return self.messages[idx]
        return None

    def _list_account_folders(self, account_id: str) -> List[Dict[str, Any]]:
        if not self.core or not hasattr(self.core, "list_folders"):
            return []
        try:
            parsed = json.loads(self.core.list_folders(account_id))
        except Exception:
            return []
        folders = parsed if isinstance(parsed, list) else []
        self._folder_cache[str(account_id)] = folders
        return folders

    def _cached_account_folders(self, account_id: str) -> List[Dict[str, Any]]:
        """Folder records for opening a folder: from the last read, without a
        database call on the GUI thread per folder switch (§10.5). The cache is
        refreshed by every full read and dropped by every event with folders."""
        cached = self._folder_cache.get(str(account_id))
        return cached if cached is not None else self._list_account_folders(account_id)

    def _note_folder_changes(self, event_type: str, payload: Dict[str, Any], account_id: Optional[str]) -> None:
        """Drop the cached folder records of an account when its folders may
        have changed. Sync batches repeat the known folder list; they keep the
        cache while the set of folder names stays the same (no database read
        per batch)."""
        account = str(account_id or payload.get("account_id") or payload.get("id") or "")
        if event_type.startswith(("folder.created", "folder.renamed", "folder.deleted", "folders.",
                                  "account.")):
            self._forget_cached_folders(account or None)
            return
        folders = payload.get("folders")
        if folders is None:
            return
        cached = self._folder_cache.get(account)
        if cached is None:
            return
        known = {str(f.get("remote_name")) for f in cached if isinstance(f, dict)}
        names = {str(f.get("remote_name") or f.get("name") or f) if isinstance(f, dict) else str(f)
                 for f in folders or []}
        if names != known:  # a folder was added or removed on the server
            self._forget_cached_folders(account)

    def _forget_cached_folders(self, account_id: Optional[str] = None) -> None:
        if account_id:
            self._folder_cache.pop(str(account_id), None)
        else:
            self._folder_cache.clear()

    def _run_remote_message_op(
        self,
        msg: Dict[str, Any],
        call: Any,
        progress: str,
        success: str,
        removes_from_list: bool,
    ) -> None:
        """Run a server operation off the GUI thread; the list changes only
        after the server confirmed it (§4.3). Failures keep the message."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        self.SetStatusText(progress, 0)

        def _worker() -> None:
            try:
                outcome = json.loads(call()).get("outcome")
                wx.CallAfter(self._on_remote_message_op_done, msg_id, outcome, None, success, removes_from_list)
            except Exception as e:  # stable code/message_key from the core
                wx.CallAfter(self._on_remote_message_op_done, msg_id, None, e, success, removes_from_list)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_remote_message_op_done(
        self,
        msg_id: str,
        outcome: Optional[str],
        error: Optional[Exception],
        success: str,
        removes_from_list: bool,
    ) -> None:
        if error is not None:
            text = remote_error_text(error)
            self.SetStatusText(text, 0)
            wx.MessageBox(text, "Operace se zprávou se nezdařila", wx.OK | wx.ICON_WARNING, self)
            return
        if outcome == "marked_deleted":
            success += (" Server nepodporuje přesun, proto byla zpráva zkopírována a původní označena ke smazání; "
                        "zmizí při příštím úklidu složky.")
        if removes_from_list:
            self._remove_message_from_list_and_refocus(msg_id)
        self.SetStatusText(success, 0)

    def move_selected_message(self, is_copy: bool = False) -> None:
        """Move or copy the selected message to a server folder (§4.3, §13)."""
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu k přesunutí nebo kopírování.", "Přesunout zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return
        if not self.core:
            self.SetStatusText("Zprávu nelze přesunout: jádro aplikace neběží.", 0)
            return
        account_id = str(msg.get("account_id") or "")
        dlg = MoveMessageDialog(
            self,
            is_copy=is_copy,
            folders=self._list_account_folders(account_id),
            source_remote_name=message_source_folder(msg),
        )
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.selected_folder:
                return
            target, label = dlg.selected_folder, dlg.selected_label or dlg.selected_folder
        finally:
            dlg.Destroy()
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        verb = "zkopírována do" if is_copy else "přesunuta do"
        self._run_remote_message_op(
            msg,
            lambda: self.core.move_message(msg_id, target, is_copy),
            f"{'Kopíruji' if is_copy else 'Přesouvám'} zprávu do složky {label}…",
            f"Zpráva byla {verb} složky {label}.",
            removes_from_list=not is_copy,
        )

    def delete_selected_message(self, permanent: bool = False) -> None:
        """Delete message to Trash or permanently with confirmation (§4.3, §13, §26.2)."""
        idx = self.list_messages.GetFirstSelected()
        if idx == wx.NOT_FOUND or idx >= len(self.messages):
            wx.MessageBox("Vyberte zprávu, kterou chcete smazat.", "Smazat zprávu", wx.OK | wx.ICON_INFORMATION, self)
            return

        msg = self.messages[idx]
        if isinstance(msg.get("draft"), dict):
            self.delete_selected_draft(msg)
            return
        if isinstance(msg.get("outbox"), dict):
            self.handle_outbox_item(msg["outbox"])
            return
        subj = clean_header_text(msg.get("subject", "")) or "(bez předmětu)"
        if not permanent and self.view_folder_special_use() == "\\trash":
            permanent = True  # already in Trash: Delete means permanent delete, always confirmed
        if permanent:
            # Always confirmed; cannot be disabled (§26.2, §28).
            confirm = wx.MessageBox(
                f"Opravdu chcete zprávu „{subj}“ trvale odstranit ze serveru? Tuto akci nelze vrátit.",
                "Trvale smazat zprávu",
                wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING,
                self,
            )
            if confirm != wx.YES:
                return
        if not self.core:
            self.SetStatusText("Zprávu nelze smazat: jádro aplikace neběží.", 0)
            return

        msg_id = str(msg.get("id") or msg.get("uid") or "")
        self._run_remote_message_op(
            msg,
            lambda: self.core.delete_message(msg_id, permanent),
            "Mažu zprávu…" if permanent else "Přesouvám zprávu do koše…",
            f"Zpráva „{subj}“ byla trvale smazána." if permanent else f"Zpráva „{subj}“ byla přesunuta do koše.",
            removes_from_list=True,
        )


    #: Typing pause after which the search runs.
    SEARCH_TYPING_DELAY_MS = 400


    def reply_to_selected(self, reply_all: bool = False) -> None:
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu, na kterou chcete odpovědět.", "Odpovědět", wx.OK | wx.ICON_INFORMATION, self)
            return

        sender = clean_header_text(msg.get("sender", ""))
        subj = clean_header_text(msg.get("subject", ""))
        date = clean_header_text(msg.get("date", ""))
        body = msg.get("body", "")
        msg_id = msg.get("message_id")
        orig_refs = msg.get("references")

        clean_subj = subj if subj.lower().startswith("re:") else f"Re: {subj}"
        quoted_body = f"\n\nDne {date}, {sender} napsal(a):\n"
        for line in body.splitlines():
            quoted_body += f"> {line}\n"

        clean_sender_email = extract_email_address(sender)
        to_list = [clean_sender_email] if clean_sender_email else ([sender] if sender else [])
        cc_list: List[str] = []

        if reply_all:
            raw_to = extract_email_addresses(msg.get("to", []))
            raw_cc = extract_email_addresses(msg.get("cc", []))
            for a in raw_to:
                if a and a not in to_list:
                    to_list.append(a)
            for c in raw_cc:
                if c and c not in to_list and c not in cc_list:
                    cc_list.append(c)

        draft = {
            "to": to_list,
            "cc": cc_list,
            "subject": clean_subj,
            "body": quoted_body,
            "in_reply_to": msg_id,
            "references": f"{orig_refs} {msg_id}".strip() if orig_refs and msg_id else msg_id,
        }
        title = "Odpovědět všem" if reply_all else "Odpovědět na zprávu"
        self.open_new_composer(initial_draft=draft, title=title)

    def forward_selected(self) -> None:
        msg = self._get_selected_message()
        if not msg:
            wx.MessageBox("Vyberte zprávu k přeposlání.", "Přeposlat", wx.OK | wx.ICON_INFORMATION, self)
            return

        sender = clean_header_text(msg.get("sender", ""))
        subj = clean_header_text(msg.get("subject", ""))
        date = clean_header_text(msg.get("date", ""))
        body = msg.get("body", "")

        clean_subj = subj if subj.lower().startswith("fwd:") else f"Fwd: {subj}"
        fwd_body = (
            f"\n\n-------- Původní zpráva --------\n"
            f"Od: {sender}\n"
            f"Datum: {date}\n"
            f"Předmět: {subj}\n\n"
            f"{body}"
        )

        draft = {
            "to": [],
            "cc": [],
            "subject": clean_subj,
            "body": fwd_body,
            "attachments": msg.get("attachments", []),
        }
        self.open_new_composer(initial_draft=draft, title="Přeposlat zprávu")


    def focus_folders(self) -> None:
        self.tree_folders.SetFocus()
        self.SetStatusText("Strom složek", 0)

    def focus_messages(self) -> None:
        self.list_messages.SetFocus()
        self.SetStatusText("Seznam zpráv", 0)

    def focus_preview(self) -> None:
        if self.preview_visible:
            self.txt_preview.SetFocus()
            self.SetStatusText("Náhled zprávy", 0)

    def toggle_preview(self, remember: bool = True) -> None:
        """F8: show or hide the preview pane; the choice is remembered
        (`remember=False` when applying the stored setting itself)."""
        if self.preview_visible:
            # Focus inside the hidden pane would be lost: back to the list.
            focus = wx.Window.FindFocus()
            in_preview = focus is not None and (focus is self.preview_panel or self.preview_panel.IsDescendant(focus))
            self.splitter_vertical.Unsplit(self.preview_panel)
            self.preview_visible = False
            if in_preview:
                self.list_messages.SetFocus()
            text = "Náhled zprávy skryt"
        else:
            # The same two panes as at start: the list's panel, not the list itself
            # (the splitter only accepts its own children).
            self.splitter_vertical.SplitHorizontally(self.panel_messages, self.preview_panel, 350)
            self.preview_panel.Show()
            self.preview_visible = True
            text = "Náhled zprávy zobrazen"
        saved = self.save_setting("display.show_preview", self.preview_visible) if remember else ""
        self.SetStatusText(text + saved, 0)
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()

    def show_settings_dialog(self) -> None:
        """Settings (§27.4): stored in the encrypted database and applied at once."""
        dlg = SettingsDialog(self, settings=self.settings, accounts=self.accounts, core=self.core)
        try:
            answer = dlg.ShowModal()
            panel = getattr(dlg, "storage_panel", None)
            if panel is not None and panel.restart_requested:
                wx.CallAfter(self.restart_application)
                return
            if answer != wx.ID_OK or dlg.result is None:
                self.SetStatusText("Změny nastavení zrušeny", 0)
                return
            updated = dlg.result
        finally:
            dlg.Destroy()
        changed = updated.changed_keys(self.settings)
        if not changed:
            self.SetStatusText("Nastavení se nezměnilo.", 0)
            return
        try:
            if not self.core:
                raise RuntimeError("jádro aplikace neběží")
            updated.save(self.core)
        except Exception as e:
            text = f"Nastavení se nepodařilo uložit ({getattr(e, 'code', e)}); nic se nezměnilo."
            wx.MessageBox(text, "Nastavení", wx.OK | wx.ICON_ERROR, self)
            self.SetStatusText(text, 0)
            return
        self.settings = updated
        self.apply_settings(changed=changed)
        restart = [k for k in changed if BY_KEY[k].restart]
        self.SetStatusText("Nastavení uloženo." + (" Některé změny se projeví po restartu." if restart else ""), 0)

    def show_contacts_dialog(self) -> None:
        def _on_compose_to(email_addr: str) -> None:
            self.open_new_composer(initial_draft={"to": [email_addr]})

        dlg = ContactsDialog(self, core=self.core, on_compose_to=_on_compose_to,
                             open_composers=lambda: list(self.open_composers))
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_rules_dialog(self, prefill_sender: Optional[str] = None) -> None:
        dlg = MessageRulesDialog(self, core=self.core, prefill_sender=prefill_sender, accounts=self.accounts)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_import_export_dialog(self) -> None:
        cur_msg = self._get_selected_message()
        dlg = ImportExportDialog(
            self,
            core=self.core,
            current_message=cur_msg,
            current_messages=self.messages,
            accounts=self.accounts,
        )
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_event_log_dialog(self) -> None:
        dlg = EventLogDialog(self, events=list(self.event_log.lines))
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_diagnostics_dialog(self) -> None:
        """Diagnostic information (§16): the full report is shown before it is saved."""
        from easymail.ui.diagnostics_dialog import DiagnosticsDialog
        from easymail.ui.menu import APP_VERSION

        if self.core is None or not hasattr(self.core, "diagnostic_report"):
            wx.MessageBox("Diagnostické informace nejsou dostupné, protože jádro aplikace neběží.",
                          "Diagnostické informace", wx.OK | wx.ICON_INFORMATION, self)
            return
        report = self.core.diagnostic_report(APP_VERSION)
        dlg = DiagnosticsDialog(self, report=report, save=self.core.save_text_file)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def show_shortcuts_manager(self) -> None:
        """Shortcut manager (§27.3): saved shortcuts apply at once, without a restart."""
        dlg = ShortcutManagerDialog(
            self, registry=self.registry, safe_single_letter=bool(self.settings.get("accessibility.safe_single_letter"))
        )
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.saved:
                self.SetStatusText("Změny zkratek zrušeny.", 0)
                return
        finally:
            dlg.Destroy()
        self.settings.values["accessibility.safe_single_letter"] = self.registry.safe_single_letter
        try:
            if self.core:
                self.core.save_keybindings(json.dumps(keybinding_rows(self.registry)))
                self.settings.save(self.core)
            saved = "Zkratky byly uloženy a platí okamžitě."
        except Exception as e:
            saved = f"Zkratky platí do ukončení aplikace, ale nepodařilo se je uložit ({getattr(e, 'code', e)})."
        self.rebuild_menus_and_shortcuts()
        self.SetStatusText(saved, 0)

    def apply_settings(self, initial: bool = False, changed: Optional[List[str]] = None) -> None:
        """Apply settings to the window (on start and after the settings dialog)."""
        st = self.settings
        if changed is None or "display.show_preview" in changed:
            if bool(st.get("display.show_preview")) != self.preview_visible:
                self.toggle_preview(remember=False)
        if changed is not None and "display.list_columns" in changed:
            self.list_messages.set_columns(st.get("display.list_columns"))
        order_keys = ("display.sort_key", "display.sort_descending", "display.threads")
        if changed is None or any(k in changed for k in order_keys):
            # Remembered order of the list; applied without saving it again.
            if not hasattr(self, "_sort_key"):
                self._init_view_state()
            before = self._order_state()
            self._sort_key = str(st.get("display.sort_key"))
            self._sort_descending = bool(st.get("display.sort_descending"))
            self._threads = bool(st.get("display.threads"))
            if self._order_state() != before and self.all_messages:
                self.messages = self.ordered_view(self.all_messages)
                self._populate_message_list()
            if getattr(self, "menu_bar", None) is not None:
                self.menu_bar.refresh_checks()
        if changed is not None and "sync.idle" in changed:
            if st.get("sync.idle"):
                self.ensure_idle()
            elif self.core and hasattr(self.core, "stop_idle"):
                self.core.stop_idle()  # every account
        if changed is not None and any(k.startswith("appearance.") for k in changed):
            from easymail.ui import appearance

            look_filter = appearance.current()
            if look_filter is not None:
                look_filter.apply_everywhere()
        if changed is None or "display.show_search" in changed:
            if bool(st.get("display.show_search")) != self.search_visible:
                self.toggle_search_box(bool(st.get("display.show_search")), remember=False)
        if changed is None or "display.show_status_bar" in changed:
            bar = self.GetStatusBar()
            if bar.IsShown() != bool(st.get("display.show_status_bar")):
                self.toggle_status_bar(remember=False)
        if changed is None or "display.compact_braille" in changed:
            if self._compact_braille != bool(st.get("display.compact_braille")):
                self.toggle_compact_braille(remember=False)
        self.registry.safe_single_letter = bool(st.get("accessibility.safe_single_letter"))
        if changed is None or "sync.interval_minutes" in changed:
            minutes = int(st.get("sync.interval_minutes"))
            if self._sync_timer is None:
                self._sync_timer = wx.Timer(self)
                self.Bind(wx.EVT_TIMER, lambda _e: self._on_periodic_sync(), self._sync_timer)
            self._sync_timer.Stop()
            if minutes > 0:
                self._sync_timer.Start(minutes * 60_000)
        if initial and st.get("sync.start_offline") and self.core and hasattr(self.core, "set_offline"):
            try:
                self.core.set_offline(True)
                self.SetStatusText("Offline", 1)
            except Exception:
                pass

    def startup_storage_tasks(self) -> None:
        """At start: announce a restore done at this start, then make the
        automatic backup when the newest one is older than the setting."""
        if not self.core or not hasattr(self.core, "storage_info"):
            return
        try:
            raw = self.core.take_restore_result() if hasattr(self.core, "take_restore_result") else None
            if raw:
                result = json.loads(raw)
                if result.get("ok"):
                    text = "Záloha byla obnovena. Předchozí stav databáze je uložen mezi zálohami."
                else:
                    from easymail.ui.storage_panel import restore_error_text

                    reason = restore_error_text(result, "Zálohu se nepodařilo obnovit")
                    text = f"{reason} Aplikace pokračuje s dosavadní databází, nic se nezměnilo."
                wx.MessageBox(text, "Obnova zálohy", wx.OK | wx.ICON_INFORMATION, self)
                self.SetStatusText(text, 0)
        except Exception:
            pass
        days = int(self.settings.get("storage.backup_interval_days") or 0)
        if days <= 0:
            return
        try:
            info = json.loads(self.core.storage_info())
        except Exception:
            return
        import datetime

        newest = next((b for b in info.get("backups") or [] if str(b.get("name", "")).startswith("easymail-")), None)
        if newest:
            try:
                age = datetime.datetime.now(datetime.timezone.utc) - datetime.datetime.fromisoformat(newest["modified"])
                if age < datetime.timedelta(days=days):
                    return
            except (KeyError, TypeError, ValueError):
                pass
        keep = int(self.settings.get("storage.backup_keep"))

        def done(_r: Any, error: Optional[Exception]) -> None:
            if error is not None:
                self.SetStatusText(f"Automatickou zálohu se nepodařilo vytvořit ({getattr(error, 'code', error)}).", 0)

        self._in_background(lambda: self.core.backup_database(keep), done)

    def _on_periodic_sync(self) -> None:
        if self.core and self.accounts and not self._core_offline():
            self.sync_all_accounts()


    def show_account_wizard(self, account_to_edit: Optional[Dict[str, Any]] = None) -> None:
        dlg = AddAccountDialog(self, core=self.core, account_to_edit=account_to_edit)
        try:
            if dlg.ShowModal() == wx.ID_OK and dlg.account_data:
                data = dlg.account_data
                email_addr = data.get("email_address", "").strip()

                self.SetStatusText(f"Ověřuji a připojuji účet {email_addr}...", 0)

                # The core stores the password in the OS credential store; the
                # session file only keeps non-secret data.
                save_gui_session(strip_secrets(data))

                cmd = "account.update" if account_to_edit else "account.create"
                if self.core:
                    try:
                        self.core.execute(cmd, json.dumps(data))
                    except Exception as e:
                        wx.MessageBox(
                            f"Nepodařilo se odeslat požadavek na připojení účtu:\n{e}",
                            "Chyba",
                            wx.OK | wx.ICON_ERROR,
                        )
                    finally:
                        # The secret was handed to the core; drop it from UI memory.
                        data.pop("password", None)
                else:
                    data.pop("password", None)
                    self._add_account_to_tree(data)
                    self.SetStatusText(f"Účet {email_addr} byl přidán (offline režim)", 0)

                self.refresh_accounts_and_state()
                self._load_cached_messages_sync()
                self.on_action("sync.all")
        finally:
            dlg.Destroy()

    def show_account_manager(self) -> None:
        dlg = AccountManagerDialog(self, core=self.core)
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def action_handlers(self) -> Dict[str, Any]:
        """Every action the main window can perform (§13). Menus enable only
        these; a test fails when an enabled menu action has no entry here."""
        if getattr(self, "_handlers", None) is None:
            self._handlers = {
                "app.exit": self.Close,
                "help.about": lambda: show_about_dialog(self),
                "help.event_log": self.show_event_log_dialog,
                "help.diagnostics": self.show_diagnostics_dialog,
                "file.import_export": self.show_import_export_dialog,
                "tools.accounts": self.show_account_manager,
                "tools.contacts": self.show_contacts_dialog,
                "tools.rules": self.show_rules_dialog,
                "tools.shortcuts": self.show_shortcuts_manager,
                "tools.settings": self.show_settings_dialog,
                "msg.new": self.open_new_composer,
                "msg.reply": lambda: self.reply_to_selected(reply_all=False),
                "msg.reply_all": lambda: self.reply_to_selected(reply_all=True),
                "msg.forward": self.forward_selected,
                "msg.move": lambda: self.move_selected_message(is_copy=False),
                "msg.copy": lambda: self.move_selected_message(is_copy=True),
                "msg.delete": lambda: self.delete_selected_message(permanent=False),
                "msg.delete_permanent": lambda: self.delete_selected_message(permanent=True),
                "msg.mark_read": self.toggle_current_read_state,
                "msg.undo_send": self.undo_last_send,
                "sync.all": self.sync_all_accounts,
                "sync.outbox": self.send_pending_outbox,
                "edit.quick_filter": self.quick_filter,
                "edit.search_messages": self.focus_search,
                "edit.undo": lambda: self._text_command("Undo", "CanUndo", "Není co vrátit zpět."),
                "edit.redo": lambda: self._text_command("Redo", "CanRedo", "Není co opakovat."),
                "edit.cut": lambda: self._text_command("Cut", "CanCut", "Není vybrán text k vyjmutí."),
                "edit.copy": lambda: self._text_command("Copy", "CanCopy", "Není vybrán text ke kopírování."),
                "edit.paste": lambda: self._text_command("Paste", "CanPaste", "Ve schránce není text k vložení."),
                "edit.select_all": lambda: self._text_command("SelectAll", None, "Kurzor není v textovém poli."),
                "msg.toggle_star": self.toggle_current_flagged_state,
                "view.focus_folders": self.focus_folders,
                "view.focus_messages": self.focus_messages,
                "view.focus_preview": self.focus_preview,
                "view.toggle_preview": self.toggle_preview,
            }
            self._handlers.update(self.extra_action_handlers())
        return self._handlers

    def extra_action_handlers(self) -> Dict[str, Any]:
        """Reading, view, folder and maintenance handlers (see main_actions.py)."""
        return self.view_action_handlers()

    def has_action(self, action_id: str) -> bool:
        return action_id in self.action_handlers()

    def _focused_text_control(self) -> Optional[wx.Window]:
        focus = wx.Window.FindFocus()
        if isinstance(focus, (wx.TextCtrl, wx.ComboBox, wx.SearchCtrl)):
            return focus
        return None

    def _text_command(self, method: str, can: Optional[str], nothing: str) -> None:
        """Standard editing command on the focused text field (§26.2)."""
        ctrl = self._focused_text_control()
        if ctrl is not None and (can is None or getattr(ctrl, can)()):
            getattr(ctrl, method)()
        else:
            self.SetStatusText(nothing, 0)

    def _text_field_takes_precedence(self, action_id: str) -> bool:
        """When a text field has focus, Delete / Shift+Delete edit text (§13)."""
        ctrl = self._focused_text_control()
        if ctrl is None or action_id not in ("msg.delete", "msg.delete_permanent"):
            return False
        if action_id == "msg.delete_permanent":
            ctrl.Cut()
            return True
        start, end = ctrl.GetSelection()
        if start == end:
            end = min(start + 1, ctrl.GetLastPosition())
        if end > start:
            ctrl.Remove(start, end)
        return True

    def on_action(self, action_id: str) -> None:
        """Central action dispatcher: menus, accelerators and keys all end here."""
        if self._text_field_takes_precedence(action_id):
            return
        if self._view_role in ("drafts", "outbox") and action_id in self.SERVER_MESSAGE_ACTIONS:
            # Drafts and queued messages exist only locally; server message actions do not apply.
            what = "koncepty" if self._view_role == "drafts" else "zprávy ve frontě k odeslání"
            self.SetStatusText(f"Tato akce není pro {what} dostupná. Možnosti otevřete klávesou Enter.", 0)
            return
        action_id = self.ACTION_ALIASES.get(action_id, action_id)
        handler = self.action_handlers().get(action_id)
        if handler is None:
            # Never pretend: an action without a handler is reported as unavailable.
            action = self.registry.get(action_id)
            self.SetStatusText(f"Akce {action.name_cs if action else action_id} zatím není k dispozici.", 0)
            return
        handler()

    def sync_all_accounts(self) -> None:
        if not self.core:
            self.SetStatusText("Synchronizace není možná: jádro aplikace neběží.", 0)
            return
        try:
            self.last_sync_error = None
            # F5, the periodic timer and going online also refresh the open
            # folder, in the same connection as Inbox and Sent.
            folder = self._view_folder if self._view_role == "folder" else None
            params: Dict[str, Any] = {}
            if folder:
                params["extra_folders"] = {str(self._view_account_id): [folder.get("remote_name")]}
            if self.settings.get("sync.all_folders"):
                # Every other folder too, after Inbox, Sent and the open folder.
                params["all_folders"] = True
            self.core.execute("sync.all", json.dumps(params)) if params else self.core.execute("sync.all")
        except Exception as e:
            err_text = f"Chyba přihlášení nebo synchronizace: {e}"
            self.SetStatusText(err_text, 0)
            wx.MessageBox(err_text, "Chyba synchronizace", wx.OK | wx.ICON_ERROR, self)
            return
        if folder:
            self.SetStatusText(f"Probíhá synchronizace všech účtů a složky {self._view_label()}…", 0)
        else:
            self.SetStatusText("Probíhá synchronizace všech účtů…", 0)

    def _setup_shortcuts(self) -> None:
        """Accelerators from the Action Registry for actions not in a menu (§13).

        Menu items carry their own shortcut (shown after a tab, so assistive
        technology announces it); nothing here is hard-coded."""
        in_menus = set(self.menu_bar.menu_item_map.values())
        ids: Dict[str, int] = {}

        def bind(action_id: str) -> int:
            if action_id not in ids:
                ids[action_id] = wx.NewIdRef()
                self.Bind(wx.EVT_MENU, lambda _e, a=action_id: self.on_action(a), id=ids[action_id])
            return ids[action_id]

        candidates = [
            a.action_id for a in self.registry.all_actions()
            if a.action_id not in in_menus and self.has_action(a.action_id)
        ]
        self.SetAcceleratorTable(wx.AcceleratorTable(accelerator_entries(self.registry, candidates, bind)))

    def rebuild_menus_and_shortcuts(self) -> None:
        """Apply changed shortcuts without a restart (§27.3)."""
        old = self.GetMenuBar()
        self.menu_bar = EasyMailMenuBar(
            self.registry, dispatcher=self.on_action, is_available=self.has_action, is_checked=self.is_action_checked
        )
        self.SetMenuBar(self.menu_bar)
        if old is not None and old is not self.menu_bar:
            old.Destroy()
        self._setup_shortcuts()

    #: A burst of IDLE notifications (several messages at once) makes one sync.
    IDLE_SYNC_DELAY_MS = 1500

    def ensure_idle(self) -> None:
        """Watch every signed-in account's inbox with IMAP IDLE (§6.2) when the
        setting is on and the application is online; already watched ones
        are left alone."""
        if not self.core or not hasattr(self.core, "start_idle") or self._core_offline():
            return
        if not self.settings.get("sync.idle"):
            return
        for acct in self.accounts:
            account_id = str(acct.get("id") or "")
            if account_id and self._has_account_credential(acct):
                try:
                    self.core.start_idle(account_id)
                except Exception:
                    pass  # e.g. offline meanwhile; the periodic sync still runs


    #: Two syncs ending together (all accounts, the open folder): one sound.
    NEW_MAIL_SOUND_GAP_S = 3.0


    def _on_menu_open(self, event: wx.MenuEvent) -> None:
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()
        event.Skip()

    def restart_application(self) -> bool:
        """Close everything and start EasyMail again (a scheduled restore runs
        at start). An editor the user keeps open cancels the restart; the
        restore then stays scheduled for the next start."""
        kept_open = False
        for composer in list(self.open_composers):
            try:
                kept_open = not composer.Close() or kept_open  # False: the user kept editing
            except Exception:
                pass
        if kept_open:
            text = "Restart zrušen, rozepsaná zpráva zůstala otevřená. Obnova proběhne při příštím spuštění."
            self.SetStatusText(text, 0)
            wx.MessageBox(text, "Restartovat EasyMail", wx.OK | wx.ICON_INFORMATION, self)
            return False
        app = wx.GetApp()
        if app is not None:
            app.restart_requested = True
        self.Close()
        return True

    def on_close(self, event: wx.CloseEvent) -> None:
        """Safe shutdown."""
        # Open composers first: "Pokračovat v úpravách" (or a draft that could
        # not be saved) keeps EasyMail running, the text is never lost (§12).
        # Ctrl+Q quits from anywhere on Linux, so this matters (ADR 0015).
        for composer in list(self.open_composers):
            try:
                closed = composer.Close()
            except Exception:
                closed = True
            if not closed and event.CanVeto():
                event.Veto()
                try:
                    composer.Raise()
                except Exception:
                    pass
                return
        if hasattr(self, "event_timer") and self.event_timer.IsRunning():
            self.event_timer.Stop()
        if hasattr(self, "_coalescing_timer") and self._coalescing_timer and self._coalescing_timer.IsRunning():
            self._coalescing_timer.Stop()
        for timer in self.__dict__.get("_idle_sync_timers", {}).values():
            timer.Stop()
        if self.core and hasattr(self.core, "stop_idle"):
            try:
                self.core.stop_idle()  # the IDLE connections are closed now, not at process exit
            except Exception:
                pass
        for reader in list(self.open_readers):
            try:
                reader.Close()
            except Exception:
                pass
        event.Skip()
