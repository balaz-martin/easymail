"""Message preview of the main window (§10, §11): body loading, attachments
and the read / star flags of the selected message.

Mixed into :class:`EasyMailMainWindow`. Bodies come from the local cache
first and from the server only when the selection rests (§10.5).
"""

import json
import threading
from typing import Any, Dict, List, Optional
import wx


from easymail.ui.main_actions import (
    is_starred,
    is_unread,
    set_read_state,
    set_star_state,
    set_attachment_state,
    take_flag_state,
)
from easymail.ui.reader_window import clean_display_text, clean_header_text
from easymail.ui.main_support import remote_error_text


class MessagePreviewMixin:
    """Preview pane content and per-message flags."""

    def _request_message_body(self, msg: Dict[str, Any], wait_for_rest: bool = False) -> None:
        """Show the body from the local encrypted cache at once; otherwise ask the
        backend once, asynchronously. The GUI thread never waits for the network
        nor for the database (§3.2, §10.5): when another thread holds it, the
        cache is read by a worker. `wait_for_rest`: a body that has to come from
        the server is fetched only once the selection rests (arrowing past
        messages downloads nothing)."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        peek = getattr(self.core, "peek_cached_message", None)
        raw = None
        if callable(peek):
            try:
                raw = peek(msg_id)
            except Exception:
                raw = None
        if isinstance(raw, str):
            try:
                info = json.loads(raw)
            except ValueError:
                info = {}
            if info.get("busy"):
                self._load_cached_body_in_background(msg, wait_for_rest)
            elif not self._show_cached_body(msg, info):
                self._fetch_body_from_server(msg, wait_for_rest)
            return

        # Older core (and test doubles): blocking cache calls.
        if hasattr(self.core, "get_cached_message_body"):
            try:
                cached = self.core.get_cached_message_body(msg_id)
            except Exception:
                cached = None
            if cached:
                if "authentication" not in msg and hasattr(self.core, "get_message_authentication"):
                    try:
                        raw_auth = self.core.get_message_authentication(msg_id)
                        if raw_auth:
                            self._set_authentication(msg, json.loads(raw_auth))
                    except Exception:
                        pass
                self._on_body_fetched_direct(msg_id, cached, None)
                return
        self._fetch_body_from_server(msg)

    def _show_cached_body(self, msg: Dict[str, Any], info: Dict[str, Any]) -> bool:
        """Apply a cache result (`peek_cached_message`); False when nothing is stored."""
        body = info.get("body")
        if not isinstance(body, str) or not body.strip():
            return False
        auth = info.get("authentication")
        if isinstance(auth, dict) and "authentication" not in msg:
            self._set_authentication(msg, auth)
        self._on_body_fetched_direct(str(msg.get("id") or msg.get("uid") or ""), body, None)
        return True

    def _load_cached_body_in_background(self, msg: Dict[str, Any], wait_for_rest: bool) -> None:
        """The database is busy: read the cache in a worker (GIL released while
        it waits) and show the result only if the message is still selected."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        load = getattr(self.core, "load_cached_message", None)
        if not callable(load):
            self._fetch_body_from_server(msg, wait_for_rest)
            return

        def done(raw: Any) -> None:
            if not self or self._current_selected_msg_id != msg_id:
                return  # the user moved on
            try:
                info = json.loads(raw) if isinstance(raw, str) else {}
            except ValueError:
                info = {}
            if not self._show_cached_body(msg, info):
                self._fetch_body_from_server(msg, wait_for_rest)

        def work() -> None:
            try:
                raw = load(msg_id)
            except Exception:
                raw = None
            wx.CallAfter(done, raw)

        threading.Thread(target=work, daemon=True).start()

    def _fetch_body_from_server(self, msg: Dict[str, Any], wait_for_rest: bool = False) -> None:
        """Ask the core for a body that is not stored locally."""
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        if wait_for_rest and self.BODY_FETCH_DELAY_MS > 0:
            if self._body_fetch_timer is not None:
                self._body_fetch_timer.Stop()

            def due() -> None:
                if self and self._current_selected_msg_id == msg_id:
                    self._fetch_body_from_server(msg)

            self._body_fetch_timer = wx.CallLater(self.BODY_FETCH_DELAY_MS, due)
            return
        # Re-selecting the same message (e.g. list refresh during sync) must not
        # download the same body again while a request is still running.
        if msg_id in self._body_requests_in_flight:
            return
        self._body_requests_in_flight.add(msg_id)

        params = {
            "message_id": msg_id,
            "account_id": msg.get("account_id", ""),
            "uid": msg.get("uid", 0),
            "folder": msg.get("folder", ""),
        }
        try:
            self.core.execute("message.get_body", json.dumps(params))
        except Exception as ex:
            self._body_requests_in_flight.discard(msg_id)
            self._on_body_fetched_direct(msg_id, f"Chyba při načítání textu zprávy: {ex}", [])

    def _show_preview_headers(self, msg: Dict[str, Any]) -> None:
        """Header line of the preview, with the sender authentication when known."""
        info = (f"Od: {clean_header_text(msg.get('sender', ''))} | Předmět: {clean_header_text(msg.get('subject', ''))}"
                f" | Datum: {clean_header_text(msg.get('date', ''))}")
        auth = msg.get("authentication") or {}
        if auth.get("short_cs"):
            info += f" | {auth['short_cs']}"
        self.txt_preview_headers.SetLabel(info)

    def _set_authentication(self, msg: Dict[str, Any], auth: Dict[str, Any]) -> None:
        """SPF / DKIM / DMARC result of a message (§9.3): in the preview header
        and open reading windows; a failure is also announced."""
        msg["authentication"] = auth
        selected = self._get_selected_message()
        if selected is msg:
            self._show_preview_headers(msg)
            if auth.get("verdict") == "fail" and auth.get("text_cs"):
                self.announce(str(auth["text_cs"]))
        for reader in list(getattr(self, "open_readers", [])):
            if getattr(reader, "message", None) is msg and hasattr(reader, "show_authentication"):
                reader.show_authentication()

    def _message_index(self, msg_id: str) -> Optional[int]:
        """Row of a message in the list. The selected row is checked first (it
        is the usual case: body of the message the user is on), so moving
        through a 100,000-row folder never scans the whole list (§10.5)."""
        def matches(m: Dict[str, Any]) -> bool:
            return str(m.get("id", "")) == msg_id or str(m.get("uid", "")) == msg_id

        sel = self.list_messages.GetFirstSelected()
        if 0 <= sel < len(self.messages) and matches(self.messages[sel]):
            return sel
        return next((i for i, m in enumerate(self.messages) if matches(m)), None)

    def _on_body_fetched_direct(self, msg_id: str, body_text: Optional[str], attachments: Optional[List[Dict[str, Any]]]) -> None:
        """Update message list cache and preview if the selection still matches."""
        idx = self._message_index(msg_id)
        if idx is not None:
            m = self.messages[idx]
            if body_text is not None:
                m["body"] = body_text
                m["body_loaded"] = True
            if attachments is not None:
                m["attachments"] = attachments
                if set_attachment_state(m, attachments):
                    self.list_messages.RefreshItem(idx)
            self.list_messages.RefreshItem(idx)

        if self._current_selected_msg_id == msg_id:
            if body_text is not None:
                self.txt_preview.SetValue(clean_display_text(body_text))
            if attachments is not None:
                self._update_preview_attachments(attachments)

    def _on_attachment_saved(self, filename: str, path: str, err: Optional[Exception]) -> None:
        """Result of a background attachment save (GUI thread)."""
        if err is None:
            self.SetStatusText(f"Příloha '{filename}' byla uložena", 0)
            wx.MessageBox(
                f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                "Příloha uložena",
                wx.OK | wx.ICON_INFORMATION,
                self,
            )
        else:
            self.SetStatusText("Chyba při ukládání přílohy", 0)
            wx.MessageBox(
                f"Přílohu '{filename}' se nepodařilo uložit:\n{err}",
                "Chyba při ukládání přílohy",
                wx.OK | wx.ICON_ERROR,
                self,
            )

    def _update_preview_attachments(self, attachments: List[Dict[str, Any]] | None) -> None:
        """Show or hide attachment box in preview pane with Czech labels."""
        if not attachments and not self.preview_attachments and not self.list_preview_att.IsShown():
            return  # nothing shown, nothing to show: no relayout per row (§10.5)
        self.preview_attachments = attachments or []
        self.list_preview_att.Clear()
        count = len(self.preview_attachments)
        for att in self.preview_attachments:
            fn = clean_header_text(att.get("filename", "priloha"))
            sz = att.get("size", 0)
            self.list_preview_att.Append(f"{fn} ({sz} B)")

        if count > 0:
            self.lbl_preview_att_header.Show()
            self.box_preview_att.SetLabel(f"Přílohy ({count})")
            self.box_preview_att.Show()
            self.list_preview_att.Show()
            self.btn_preview_save_att.Show()
        else:
            self.lbl_preview_att_header.Hide()
            self.box_preview_att.Hide()
            self.list_preview_att.Hide()
            self.btn_preview_save_att.Hide()
        self.preview_panel.Layout()

    def on_save_preview_attachment(self, _event: wx.CommandEvent) -> None:
        """Save attachment from Reading Pane preview."""
        sel = self.list_preview_att.GetSelection()
        if sel == wx.NOT_FOUND:
            wx.MessageBox("Vyberte prosím přílohu k uložení.", "Uložit přílohu", wx.OK | wx.ICON_INFORMATION, self)
            return

        att = self.preview_attachments[sel]
        filename = clean_header_text(att.get("filename", "priloha.dat"))
        att_idx = att.get("index", sel)
        msg_id = self._current_selected_msg_id or ""

        dlg = wx.FileDialog(
            self,
            message="Uložit přílohu jako...",
            defaultFile=filename,
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                if self.core and hasattr(self.core, "save_message_attachment"):
                    # May download from the server: never on the GUI thread (§3.2).
                    self.SetStatusText(f"Ukládám přílohu '{filename}'…", 0)

                    def _save_worker(m_id=msg_id, idx=att_idx, target=path, name=filename) -> None:
                        try:
                            self.core.save_message_attachment(m_id, idx, target)
                            wx.CallAfter(self._on_attachment_saved, name, target, None)
                        except Exception as err:
                            wx.CallAfter(self._on_attachment_saved, name, target, err)

                    threading.Thread(target=_save_worker, daemon=True).start()
                else:
                    self.SetStatusText(f"Příloha '{filename}' byla uložena", 0)
                    wx.MessageBox(
                        f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                        "Příloha uložena",
                        wx.OK | wx.ICON_INFORMATION,
                        self,
                    )
        finally:
            dlg.Destroy()

    def toggle_current_read_state(self) -> None:
        msg = self._get_selected_message()
        if msg is not None:
            read_now = not is_unread(msg)
            self.change_flag(msg, "seen", not read_now)

    def toggle_current_flagged_state(self) -> None:
        """Add or remove the star of the selected message."""
        msg = self._get_selected_message()
        if msg is not None:
            self.change_flag(msg, "flagged", not is_starred(msg))

    def change_flag(self, msg: Dict[str, Any], flag: str, value: bool, quiet: bool = False) -> None:
        """Read / star change (§6.2, §6.4): shown in the list at once, then
        sent to the server in the background. Until the server confirms it the
        row says so; offline it waits for the connection; a refusal puts the
        old state back and is announced. `quiet`: no status text on success
        (marking read on display)."""
        if not self.core or not hasattr(self.core, "change_message_flag"):
            self.SetStatusText("Stav zprávy nelze změnit: jádro aplikace neběží.", 0)
            return
        msg_id = str(msg.get("id") or msg.get("uid") or "")
        label = {("seen", True): "přečtenou", ("seen", False): "nepřečtenou",
                 ("flagged", True): "s hvězdičkou", ("flagged", False): "bez hvězdičky"}[(flag, value)]
        before = not is_unread(msg) if flag == "seen" else is_starred(msg)
        (set_read_state if flag == "seen" else set_star_state)(msg, value)
        msg["flag_unconfirmed"] = True
        self.refresh_message_row(msg)
        if not quiet:
            self.SetStatusText(f"Zpráva označena jako {label}.", 0)
        self._in_background(
            lambda: self.core.change_message_flag(msg_id, flag, value),
            lambda status, error: self._on_flag_changed(msg, flag, before, label, status, error, quiet),
        )

    def _on_flag_changed(self, msg: Dict[str, Any], flag: str, before: bool, label: str,
                         status: Optional[str], error: Optional[Exception], quiet: bool = False) -> None:
        msg.pop("flag_unconfirmed", None)
        if error is not None:
            (set_read_state if flag == "seen" else set_star_state)(msg, before)
            self.refresh_message_row(msg)
            text = f"Zprávu se nepodařilo označit jako {label}: {remote_error_text(error)}"
            self.SetStatusText(text, 0)
            self.announce(text)
            return
        msg["pending_flags"] = status == "pending"
        self.refresh_message_row(msg)
        if status == "pending" and not quiet:
            self.SetStatusText(f"Zpráva je označena jako {label}; změna se na server odešle po připojení.", 0)

    def refresh_message_row(self, msg: Dict[str, Any]) -> None:
        """Redraw the row of this message (and the reader windows showing it)."""
        for idx, m in enumerate(self.messages):
            if m is msg:
                self.list_messages.RefreshItem(idx)
                break
        for reader in list(getattr(self, "open_readers", [])):
            if getattr(reader, "message", None) is msg and hasattr(reader, "show_read_state"):
                reader.show_read_state()

    def on_server_flags_updated(self, payload: Dict[str, Any]) -> None:
        """Read / star changes and removals made by another program or device,
        found by the sync (§6.3 syncing_flags): applied to the open list at once."""
        changed = {str(c.get("id")): c for c in payload.get("changed") or [] if isinstance(c, dict)}
        removed = {str(r) for r in payload.get("removed") or []}
        if not changed and not removed:
            return
        touched = False
        for m in self.all_messages:
            c = changed.get(str(m.get("id")))
            if c is not None and not m.get("flag_unconfirmed"):
                touched |= take_flag_state(m, {"is_read": c.get("is_read"), "is_flagged": c.get("is_flagged")})
        if removed and any(str(m.get("id")) in removed for m in self.all_messages):
            index = self.list_messages.GetFirstSelected()
            self.all_messages = [m for m in self.all_messages if str(m.get("id")) not in removed]
            self.messages = self.ordered_view(self.all_messages)
            # The neighbour takes the place of a removed selected message.
            self._populate_message_list(preferred_index=max(index, 0))
            return
        if touched:
            sort_key, _desc, view_filter, _threads = self._order_state()
            if view_filter != "all" or sort_key == "read":
                self.messages = self.ordered_view(self.all_messages)  # filter / order by state
                self._populate_message_list()
            else:
                self.list_messages.Refresh()

    def prefetch_new_bodies(self, messages: List[Dict[str, Any]]) -> None:
        """Body prefetch (§1, opt-in): fetch bodies of newly synced messages."""
        if not self.core or not self.settings.get("sync.prefetch_bodies") or self._core_offline():
            return
        for m in messages[:50]:
            msg_id = str(m.get("id") or "")
            if not msg_id or msg_id in self._body_requests_in_flight:
                continue
            self._body_requests_in_flight.add(msg_id)
            try:
                self.core.execute("message.get_body", json.dumps({
                    "message_id": msg_id, "account_id": m.get("account_id", ""), "uid": m.get("uid", 0),
                    "folder": m.get("folder", ""), "prefetch": True,
                }))
            except Exception:
                self._body_requests_in_flight.discard(msg_id)
