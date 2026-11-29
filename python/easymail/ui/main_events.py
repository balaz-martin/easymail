"""Backend event handling of the main window (§9, §11).

Mixed into :class:`EasyMailMainWindow`. Events are polled from the core on a
wx timer, so every handler here runs on the GUI thread.
"""

import json
import time
from typing import Any, Dict
import wx


from easymail.ui import sounds
from easymail.ui.main_actions import account_label, set_read_state, set_star_state, set_attachment_state
from easymail.ui.reader_window import clean_display_text, clean_header_text
from easymail.ui.main_support import REMOTE_ERROR_TEXTS, pending_flags_text, remote_error_text


class BackendEventsMixin:
    """Polls core events and routes them to the views, listeners and notifications."""

    def on_rule_applied(self, payload: Dict[str, Any]) -> None:
        """A rule action finished on the server; the list follows only on success (§14)."""
        msg_id = str(payload.get("message_id") or "")
        msg = next((m for m in self.all_messages if str(m.get("id")) == msg_id), None)
        label = f"„{clean_header_text(msg.get('subject', ''))}“ " if msg else ""
        if not payload.get("ok"):
            self.SetStatusText(f"Pravidlo se u zprávy {label}nepodařilo provést ({payload.get('code') or 'chyba'}).", 0)
            return
        action = payload.get("action")
        if action == "move":
            self._remove_message_from_list_and_refocus(msg_id)
            self.SetStatusText(f"Pravidlo přesunulo zprávu {label}do jiné složky.", 0)
        elif msg is not None:
            if action == "mark_read":
                set_read_state(msg, True)
            elif action == "star":
                set_star_state(msg, True)
            self.list_messages.Refresh()
            self.SetStatusText(f"Pravidlo upravilo zprávu {label.strip()}.", 0)

    def on_poll_events(self, _event: wx.TimerEvent) -> None:
        """Poll backend events and dispatch UI updates on GUI thread."""
        if not self.core:
            return
        try:
            events = self.core.poll_events(max_items=50, timeout_ms=0)
            for evt in events:
                self.handle_backend_event(evt)
        except Exception:
            pass

    def add_request_listener(self, request_id: str, callback: Any) -> None:
        """Route events correlated to ``request_id`` to ``callback(event_type, payload)``.

        Used by dialogs (e.g. the OAuth dialog) that own a backend request while
        the main window keeps polling events on the GUI thread (§3.2, §27.2).
        """
        if not hasattr(self, "_request_listeners"):
            self._request_listeners: Dict[str, Any] = {}
        self._request_listeners[request_id] = callback

    def remove_request_listener(self, request_id: str) -> None:
        getattr(self, "_request_listeners", {}).pop(request_id, None)

    def handle_backend_event(self, evt: Any) -> None:
        """Handle incoming EventEnvelope."""
        event_type = getattr(evt, "event_type", "")
        payload_raw = getattr(evt, "payload", "{}")
        try:
            payload = json.loads(payload_raw) if isinstance(payload_raw, str) else payload_raw
        except Exception:
            payload = {}

        self.event_log.record(event_type, payload if isinstance(payload, dict) else {},
                              getattr(evt, "account_id", None))
        if isinstance(payload, dict):
            self._note_folder_changes(event_type, payload, getattr(evt, "account_id", None))

        request_id = getattr(evt, "request_id", None)
        listener = getattr(self, "_request_listeners", {}).get(request_id) if request_id else None
        if listener is not None:
            try:
                listener(event_type, payload if isinstance(payload, dict) else {})
            except Exception:
                pass
            return

        if event_type in ("draft.saved", "draft.deleted"):
            if self._view_role == "drafts":
                self._reload_drafts()
            return

        if event_type == "flags.pending_applied":
            self.SetStatusText(pending_flags_text(payload if isinstance(payload, dict) else {}), 0)
            for m in self.all_messages:
                m.pop("pending_flags", None)
            self.list_messages.Refresh()
            if (payload or {}).get("conflicts"):
                # Not overwritten silently (§6.4): the user hears which messages.
                self.announce(self.GetStatusBar().GetStatusText(0))
            return

        if event_type == "folders.renamed":
            self.on_folders_renamed(payload if isinstance(payload, dict) else {})
            return

        if event_type == "folders.removed":
            self.on_folders_removed(payload if isinstance(payload, dict) else {})
            return

        if event_type == "folders.updated":
            # Folders created or found on the server appear without a restart (§10.2).
            account_id = str(payload.get("account_id") or getattr(evt, "account_id", "") or "")
            if account_id:
                self.add_server_folders_to_tree(account_id)
            return

        if event_type == "rule.target_missing":
            names = ", ".join(f"„{r.get('name')}“" for r in payload.get("rules") or [] if isinstance(r, dict))
            self.SetStatusText(f"Pravidlo {names} se neprovedlo: jeho cílová složka už neexistuje. "
                               "Zvolte novou v nabídce Nástroje, Pravidla zpráv.", 0)
            return

        if event_type == "rule.applied":
            self.on_rule_applied(payload if isinstance(payload, dict) else {})
            return

        if event_type.startswith("outbox."):
            self.on_outbox_event(event_type, payload if isinstance(payload, dict) else {})
            return

        if event_type in ("folder.sent_found", "folder.sent_not_found"):
            account_id = str(payload.get("account_id") or getattr(evt, "account_id", "") or "")
            self.sent_folder_info[account_id] = dict(payload, found=(event_type == "folder.sent_found"))
            if event_type == "folder.sent_not_found":
                self.SetStatusText(self._sent_folder_explanation(account_id), 0)
            if self._view_role == "sent" and self._view_account_id == account_id and not self.messages:
                self.txt_preview_headers.SetLabel(self._sent_folder_explanation(account_id))
            return

        if event_type == "folder.sync_failed":
            # Never swallow a failed sync silently (§6.3 "failed" state).
            account_id = str(payload.get("account_id") or getattr(evt, "account_id", "") or "")
            code = payload.get("code") or "INTERNAL_ERROR"
            key = payload.get("message_key") or ""
            self.last_sync_error = {"account_id": account_id, "code": code, "message_key": key}
            text = self.sync_failure_text(account_id, payload)
            self.SetStatusText(text, 0)
            # The status bar is not announced: the first failure of each kind
            # per account is said in a dialog; repeats (periodic sync) are not.
            shown = self.__dict__.setdefault("_sync_errors_shown", set())
            if (account_id, code, key) not in shown:
                shown.add((account_id, code, key))
                wx.MessageBox(text, "Synchronizace se nezdařila", wx.OK | wx.ICON_ERROR, self)
            if self._view_role == "sent" and not self.messages:
                self.txt_preview_headers.SetLabel(self._sent_folder_explanation(self._view_account_id))
            return

        if event_type == "mail.new":
            self.on_new_mail(payload if isinstance(payload, dict) else {})
            return

        if event_type == "mailbox.changed":
            self.on_mailbox_changed(str(payload.get("account_id") or getattr(evt, "account_id", "") or ""))
            return

        if event_type in ("idle.unsupported", "idle.stopped"):
            # Recorded in the event log above; the user is told once why mail
            # now arrives only with the periodic sync.
            acct = next((a for a in self.accounts if str(a.get("id")) == str(payload.get("account_id"))), None)
            who = account_label(acct) if acct else "účtu"
            if event_type == "idle.unsupported":  # older cores; now the NOOP fallback is used
                text = (f"Server {who} nepodporuje okamžité oznámení nové pošty (IMAP IDLE); "
                        "pošta se synchronizuje podle intervalu a klávesou F5.")
            else:
                text = (f"Okamžité oznámení nové pošty pro {who} se zastavilo (přihlášení: "
                        f"{payload.get('code') or 'chyba'}); pošta se synchronizuje podle intervalu a klávesou F5.")
            self.SetStatusText(text, 0)
            return
        if event_type == "idle.started":
            return

        if event_type == "sync.completed":
            self.ensure_idle()
            if getattr(self, "last_sync_error", None):
                return  # keep the error visible
            self.__dict__.get("_sync_errors_shown", set()).clear()  # a later failure is said again
            parts = [f"Synchronizace dokončena. {self._view_label()}: {len(self.messages)} zpráv."]
            if self._view_role == "sent":
                parts.append(self._sent_folder_explanation(self._view_account_id))
            self.SetStatusText(" ".join(parts), 0)
            return

        if event_type == "account.reauth_required":
            account_id = payload.get("id") or getattr(evt, "account_id", "") or ""
            if not hasattr(self, "accounts_needing_reauth"):
                self.accounts_needing_reauth = set()
            already_known = account_id in self.accounts_needing_reauth
            self.accounts_needing_reauth.add(account_id)
            if not already_known:
                address = payload.get("email_address") or account_id
                self.SetStatusText(
                    f"Účet {address} vyžaduje nové přihlášení. "
                    f"Otevřete Správu účtů a zvolte Přihlásit znovu.",
                    0,
                )
            return

        if event_type == "account.created":
            email_addr = payload.get("email_address", "Nový účet")
            self._add_account_to_tree(payload)

            inbox_msgs = payload.get("messages", [])
            if inbox_msgs:
                self._merge_incoming_messages(inbox_msgs, payload.get("id") or getattr(evt, "account_id", None))
                msg_count = len(self.messages)
                self.SetStatusText(f"Počet zpráv: {msg_count}", 0)
            elif "folders" not in payload:
                # Created without contacting the server (no password yet, e.g. an imported account).
                if payload.get("auth_method") == "oauth2":
                    hint = "Přihlaste se ve Správě účtů tlačítkem Přihlásit znovu."
                else:
                    hint = "Heslo zadejte ve Správě účtů tlačítkem Upravit."
                self.SetStatusText(f"Účet {email_addr} byl přidán, ale zatím není připojen. {hint}", 0)
            else:
                self.SetStatusText(f"Účet {email_addr} byl úspěšně připojen a ověřen", 0)

        elif event_type in ("account.create_failed", "sync.failed", "sync.error"):
            from easymail.ui.account_wizard import TEST_FAILURE_MESSAGES

            key = str(payload.get("message_key") or "")
            reason = (
                TEST_FAILURE_MESSAGES.get(key)
                or REMOTE_ERROR_TEXTS.get(key)
                or payload.get("error")
                or payload.get("reason")
                or " ".join(str(v) for v in (payload.get("code"), key) if v)
                or payload.get("message")
                or "Neznámá chyba"
            )
            status_msg = f"Chyba přihlášení nebo synchronizace: {reason}"
            self.SetStatusText(status_msg, 0)
            wx.MessageBox(status_msg, "Chyba přihlášení nebo synchronizace", wx.OK | wx.ICON_ERROR, self)

        elif event_type == "folder.synced":
            synced_msgs = payload.get("messages", [])
            has_more = payload.get("has_more", False)
            before = {str(m.get("id")) for m in self.all_messages}
            if synced_msgs:
                self._merge_incoming_messages(
                    synced_msgs, payload.get("account_id") or getattr(evt, "account_id", None)
                )
                self.prefetch_new_bodies([m for m in self.all_messages if str(m.get("id")) not in before])

            msg_count = len(self.messages)
            if has_more:
                if self.settings.get("accessibility.announce_progress"):
                    self.SetStatusText(f"Synchronizuji poštu... Počet zpráv: {msg_count}", 0)
            else:
                self.SetStatusText(f"Synchronizace dokončena. Počet zpráv: {msg_count}", 0)

        elif event_type == "vcf.imported":
            count = payload.get("imported_count", 0)
            self.SetStatusText(f"Importováno {count} kontaktů z vCard", 0)

        elif event_type == "mbox.imported":
            count = payload.get("imported_count", 0)
            self.SetStatusText(f"Importováno {count} zpráv z MBOX", 0)

        elif event_type == "message.body_loaded":
            msg_id = payload.get("message_id", "")
            self._body_requests_in_flight.discard(str(msg_id))
            text_body = clean_display_text(payload.get("text_body", ""))
            attachments = payload.get("attachments", [])

            for idx, m in enumerate(self.messages):
                if str(m.get("uid", "")) == str(msg_id) or m.get("id") == msg_id:
                    m["body"] = text_body
                    m["attachments"] = attachments
                    m["body_loaded"] = True
                    if set_attachment_state(m, attachments):
                        self.list_messages.RefreshItem(idx)
                    if isinstance(payload.get("authentication"), dict):
                        self._set_authentication(m, payload["authentication"])

            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                selected_msg = self.messages[idx]
                if str(selected_msg.get("uid", "")) == str(msg_id) or selected_msg.get("id") == msg_id:
                    self.txt_preview.SetValue(text_body)
                    self._update_preview_attachments(attachments)

            for reader in self.open_readers:
                r_msg = reader.message
                if str(r_msg.get("uid", "")) == str(msg_id) or r_msg.get("id") == msg_id:
                    reader.update_body_content(text_body, attachments)

        elif event_type == "message.body_failed":
            msg_id = payload.get("message_id", "")
            self._body_requests_in_flight.discard(str(msg_id))
            err_msg = payload.get("error", "Chyba při stahování textu zprávy.")
            idx = self.list_messages.GetFirstSelected()
            if 0 <= idx < len(self.messages):
                selected_msg = self.messages[idx]
                if str(selected_msg.get("uid", "")) == str(msg_id) or selected_msg.get("id") == msg_id:
                    self.txt_preview.SetValue(err_msg)

        elif event_type == "message.flags_changed":
            msg_id = payload.get("message_id")
            for idx, m in enumerate(self.messages):
                if m.get("id") == msg_id or str(m.get("uid")) == str(msg_id):
                    if "is_read" in payload:
                        set_read_state(m, bool(payload["is_read"]))
                    if "is_flagged" in payload:
                        set_star_state(m, bool(payload["is_flagged"]))
                    self.list_messages.RefreshItem(idx)
                    break

        elif event_type == "messages.flags_updated":
            self.on_server_flags_updated(payload if isinstance(payload, dict) else {})

    def sync_failure_text(self, account_id: str, payload: Dict[str, Any]) -> str:
        """Czech text of a failed sync: which account and why (§3.5)."""
        from easymail.ui.account_wizard import TEST_FAILURE_MESSAGES

        key = str(payload.get("message_key") or "")
        code = str(payload.get("code") or "INTERNAL_ERROR")
        acct = next((a for a in self.accounts if str(a.get("id")) == str(account_id)), None)
        who = f" účtu {account_label(acct)}" if acct else ""
        why = TEST_FAILURE_MESSAGES.get(key) or REMOTE_ERROR_TEXTS.get(key)
        if why is None:
            fake = type("E", (Exception,), {})()
            fake.code, fake.message_key = code, key
            why = remote_error_text(fake)
        return f"Synchronizace{who} se nezdařila: {why} (kód chyby: {key or code})"

    def on_mailbox_changed(self, account_id: str) -> None:
        """The server reported a change of the inbox: sync that account soon
        (one sync for a burst of notifications)."""
        if not account_id or not self.core:
            return
        timers = self.__dict__.setdefault("_idle_sync_timers", {})
        timer = timers.get(account_id)
        if timer is not None and timer.IsRunning():
            timer.Restart(self.IDLE_SYNC_DELAY_MS)
            return
        timers[account_id] = wx.CallLater(self.IDLE_SYNC_DELAY_MS, self._sync_changed_account, account_id)

    def _sync_changed_account(self, account_id: str) -> None:
        if not self.core or self._core_offline():
            return
        try:
            self.core.execute("sync.account", json.dumps({"account_id": account_id}))
        except Exception:
            pass  # the next periodic sync catches up

    def on_new_mail(self, payload: Dict[str, Any]) -> None:
        """A sync finished and stored new unread inbox mail (the core reports
        it once per sync, after all of it): the sound from the settings."""
        count = int(payload.get("count") or 0)
        if count <= 0:
            return
        if not self.settings.get("general.new_mail_sound"):
            return
        now = time.monotonic()
        if now - getattr(self, "_last_new_mail_sound", -1e9) < self.NEW_MAIL_SOUND_GAP_S:
            return
        self._last_new_mail_sound = now
        sounds.play(str(self.settings.get("general.new_mail_sound_kind") or "mail"))
