"""Message search and quick filter of the main window (§15).

Mixed into :class:`EasyMailMainWindow`. Full-text search runs in the core
(FTS5 in the encrypted database) off the GUI thread.
"""

import json
import threading
from typing import Any, Dict, Optional
import wx


from easymail.ui.reader_window import clean_header_text
from easymail.ui.main_support import czech_count


def search_summary_text(term: str, scope_label: str, result: Dict[str, Any]) -> str:
    """Announced search summary: text, scope, result count and unsearched bodies (§14).

    While the counts are still being computed (`counts_pending`), the first
    page is announced as such; the full summary follows when they arrive."""
    total = int(result.get("total_matches") or 0)
    returned = int(result.get("returned") or len(result.get("messages") or []))
    if result.get("counts_pending"):
        parts = [f"Hledání „{term}“ v rozsahu {scope_label}: zobrazeno "
                 f"{czech_count(returned, 'výsledek', 'výsledky', 'výsledků')}, celkový počet se zjišťuje"]
        if not result.get("scope_known", True):
            parts.append("složka zatím nebyla synchronizována")
        return ", ".join(parts) + "."
    parts = [f"Hledání „{term}“ v rozsahu {scope_label}: nalezeno {czech_count(total, 'zpráva', 'zprávy', 'zpráv')}"]
    if returned < total:
        parts.append(f"zobrazeno prvních {returned}")
    if not result.get("scope_known", True):
        parts.append("složka zatím nebyla synchronizována")
    missing = int(result.get("bodies_not_searched") or 0)
    if missing:
        parts.append(
            f"u {czech_count(missing, 'zprávy', 'zpráv', 'zpráv')} není staženo tělo, "
            "prohledány byly jen hlavičky"
        )
    return ", ".join(parts) + "."


class MessageSearchMixin:
    """Search box, full-text search, quick filter and restoring the folder view."""

    def quick_filter(self) -> None:
        """Quick filter dialog for message list (Ctrl+K, §13, §26.2)."""
        dlg = wx.TextEntryDialog(self, "Zadejte hledaný výraz pro rychlé filtrování seznamu zpráv:", "Rychlý filtr")
        try:
            if dlg.ShowModal() == wx.ID_OK:
                term = dlg.GetValue().lower().strip()
                if not term:
                    self.messages = list(self.all_messages)
                else:
                    self.messages = [
                        m for m in self.all_messages
                        if term in clean_header_text(m.get("subject", "")).lower()
                        or term in clean_header_text(m.get("sender", "")).lower()
                    ]
                self._populate_message_list()
                self.SetStatusText(f"Filtrováno: nalezeno {len(self.messages)} zpráv", 0)
        finally:
            dlg.Destroy()

    def search_messages(self) -> None:
        """Search all messages (Ctrl+Shift+F). Focus the accessible search box."""
        self.focus_search()

    def on_search_text(self, _event: wx.CommandEvent) -> None:
        self._search_timer.StartOnce(self.SEARCH_TYPING_DELAY_MS)

    def on_search_enter(self, _event: wx.CommandEvent) -> None:
        """Enter: search now and move to the results."""
        self._search_timer.Stop()
        self._run_search(focus_results=True)

    def _reset_search(self) -> None:
        """A new view: forget the search and empty the box (no text event)."""
        self._search_generation += 1
        self._active_search = ""
        self.last_search_summary = ""
        if hasattr(self, "_search_timer"):
            self._search_timer.Stop()
        if hasattr(self, "txt_search") and self.txt_search.GetValue():
            self.txt_search.ChangeValue("")

    def _refresh_search(self) -> None:
        """The folder's data changed during a search: run it again quietly."""
        self._search_timer.StartOnce(self.SEARCH_TYPING_DELAY_MS)

    def _run_search(self, focus_results: bool) -> None:
        """Full-text search in the core over the current view (§14).

        The database is read on a worker thread; a newer search, Escape or a
        folder switch supersedes a running one and its result is dropped. An
        empty box shows the whole folder again.
        """
        term = self.txt_search.GetValue().strip()
        if not term:
            if self._active_search or focus_results:  # Enter in an empty box: the whole folder
                self.cancel_search()
            return
        self._active_search = term
        if self._view_role in ("drafts", "outbox"):
            self.search_local_items(term, focus_results)
            return
        if not self.core or not hasattr(self.core, "search_messages"):
            self.SetStatusText("Vyhledávání není k dispozici: jádro aplikace neběží.", 0)
            return

        self._search_generation += 1
        generation = self._search_generation
        folder_target = self._current_folder_id
        scope_label = self._view_label()
        self.SetStatusText(f"Vyhledávám „{term}“ v rozsahu {scope_label}…", 0)

        def _search_worker() -> None:
            result: Optional[Dict[str, Any]] = None
            error: Optional[str] = None
            try:
                # First page at once; the counts (all matches, unsearched
                # bodies) follow in a second step (§10.5, §14).
                raw = self.core.search_messages(term, folder_id=folder_target, limit=self.SEARCH_RESULT_LIMIT,
                                                with_counts=False)
                parsed = json.loads(raw) if isinstance(raw, str) else raw
                if isinstance(parsed, dict):
                    result = parsed
                else:
                    error = "neočekávaná odpověď jádra"
            except Exception as exc:  # error code only; never the search text
                error = str(getattr(exc, "code", "") or type(exc).__name__)
            wx.CallAfter(self._on_search_completed, generation, folder_target, term, scope_label, result, error,
                         focus_results)
            if result is None or not result.get("counts_pending") or not hasattr(self.core, "search_counts"):
                return
            counts: Optional[Dict[str, Any]] = None
            try:
                raw_counts = self.core.search_counts(term, folder_id=folder_target)
                parsed_counts = json.loads(raw_counts) if isinstance(raw_counts, str) else raw_counts
                counts = parsed_counts if isinstance(parsed_counts, dict) else None
            except Exception:
                counts = None
            wx.CallAfter(self._on_search_counts, generation, folder_target, term, scope_label, result, counts)

        threading.Thread(target=_search_worker, daemon=True).start()

    def _on_search_completed(
        self,
        generation: int,
        folder_target: str,
        term: str,
        scope_label: str,
        result: Optional[Dict[str, Any]],
        error: Optional[str],
        focus_results: bool = True,
    ) -> None:
        """Show a search result on the GUI thread unless it was superseded."""
        if (generation != self._search_generation or folder_target != self._current_folder_id
                or term != self._active_search):
            return
        if result is None:
            self.SetStatusText(f"Vyhledávání se nezdařilo ({error}).", 0)
            return
        # Rows already in the folder keep their dict: a read / star change
        # in the results is the same change in the folder (and back).
        known = {self._message_key(m): m for m in self.all_messages}
        self.messages = [known.get(self._message_key(m), m) for m in result.get("messages") or []]
        self.last_search_summary = search_summary_text(term, scope_label, result)
        self._populate_message_list()
        if focus_results and self.messages:
            self.list_messages.SetFocus()
        self.SetStatusText(self.last_search_summary, 0)

    def _on_search_counts(
        self,
        generation: int,
        folder_target: str,
        term: str,
        scope_label: str,
        result: Dict[str, Any],
        counts: Optional[Dict[str, Any]],
    ) -> None:
        """Second step of a search: announce the complete summary, unless the
        search was superseded meanwhile."""
        if generation != self._search_generation or folder_target != self._current_folder_id:
            return
        if counts is None:
            self.last_search_summary = (search_summary_text(term, scope_label, result).rstrip(".")
                                        .replace(", celkový počet se zjišťuje", "")
                                        + ", celkový počet se nepodařilo zjistit.")
        else:
            self.last_search_summary = search_summary_text(term, scope_label,
                                                           dict(result, **counts, counts_pending=False))
        self.SetStatusText(self.last_search_summary, 0)

    def on_search_key_down(self, event: wx.KeyEvent) -> None:
        """Escape cancels a running search, clears it and restores the folder."""
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.cancel_search()
            self.list_messages.SetFocus()
            return
        event.Skip()

    def cancel_search(self) -> None:
        """Drop any running search and show the current folder again."""
        self._search_generation += 1
        self._search_timer.Stop()
        self._active_search = ""
        self.last_search_summary = ""
        self.restore_current_folder_messages()

    def search_local_items(self, term: str, focus_results: bool = True) -> None:
        """Drafts and queued messages are local: search their own fields (subject,
        recipients, draft text) instead of the server-message index (§14)."""
        needle = term.lower()

        def text_of(row: Dict[str, Any]) -> str:
            item = row.get("draft") or row.get("outbox") or {}
            parts = [row.get("subject"), row.get("sender"), item.get("body"),
                     " ".join(str(r) for r in (item.get("to") or item.get("recipients") or []))]
            return " ".join(str(p or "") for p in parts).lower()

        self.messages = [m for m in self.all_messages if needle in text_of(m)]
        self._populate_message_list()
        where = "v Konceptech" if self._view_role == "drafts" else "ve frontě K odeslání"
        self.last_search_summary = (f"Hledání „{term}“ {where}: "
                                    + czech_count(len(self.messages), "výsledek", "výsledky", "výsledků")
                                    + f" z {len(self.all_messages)}. Escape hledání zruší.")
        self.SetStatusText(self.last_search_summary, 0)
        if self.messages and focus_results:
            self.list_messages.SetFocus()

    def restore_current_folder_messages(self) -> None:
        """Restore full message list for current folder."""
        self._active_search = ""
        if self.txt_search.GetValue():
            self.txt_search.ChangeValue("")  # no text event: nothing to search
        local = self._view_role in ("drafts", "outbox")
        self.messages = list(self.all_messages) if local else self.ordered_view(self.all_messages)
        self._populate_message_list()
        self.SetStatusText(f"Nalezeno zpráv: {len(self.messages)}", 0)

    def toggle_search_box(self, show: Optional[bool] = None, remember: bool = True) -> None:
        """Show or hide the search box over the message list (Zobrazit menu).
        Hiding it ends a search (the whole folder is shown) and moves focus
        out of it; the choice is remembered."""
        show = (not self.search_visible) if show is None else bool(show)
        if not show:
            if wx.Window.FindFocus() is self.txt_search:
                self.list_messages.SetFocus()
            if self._active_search or self.txt_search.GetValue():
                self.cancel_search()
        self.panel_messages.GetSizer().Show(self._search_sizer, show, recursive=True)
        self.panel_messages.Layout()
        self.search_visible = show
        if getattr(self, "menu_bar", None) is not None:
            self.menu_bar.refresh_checks()
        saved = self.save_setting("display.show_search", show) if remember else ""
        action = self.registry.get("edit.search_messages") if self.registry else None
        key = getattr(action, "current_shortcut", None)
        again = f"Znovu ho zobrazí {key} nebo Zobrazit, Zobrazit nebo skrýt pole pro vyhledávání." if key else             "Znovu ho zobrazí Zobrazit, Zobrazit nebo skrýt pole pro vyhledávání."
        text = "Pole pro vyhledávání zobrazeno." if show else f"Pole pro vyhledávání skryto. {again}"
        self.SetStatusText(text + saved, 0)

    def focus_search(self) -> None:
        """Focus the search box (Ctrl+Shift+F; shown first if hidden)."""
        if not self.search_visible:
            self.toggle_search_box(True)
        self.txt_search.SetFocus()
        self.txt_search.SelectAll()
        self.SetStatusText("Pole pro vyhledávání zpráv", 0)

    def quick_filter_by_term(self, term: str) -> None:
        self.txt_search.SetValue(term)
        t = term.lower().strip()
        self.messages = [
            m for m in self.all_messages
            if t in clean_header_text(m.get("subject", "")).lower()
            or t in clean_header_text(m.get("sender", "")).lower()
        ]
        self._populate_message_list()
        self.SetStatusText(f"Nalezeno zpráv: {len(self.messages)}", 0)
