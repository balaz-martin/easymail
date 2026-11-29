"""Drafts and outbox views of the main window (§12, §13).

Mixed into :class:`EasyMailMainWindow`. Outbox items in DELIVERY_UNKNOWN are
never resent automatically; the user decides after checking Sent (§13).
"""

import json
import threading
from typing import Any, Dict, List, Optional
import wx


from easymail.ui.main_support import czech_count, remote_error_text, format_local_timestamp


# Outbox states (§7.1) as shown to the user; never conveyed by icon or colour alone.
OUTBOX_STATE_LABELS = {
    "QUEUED": "Čeká na odeslání",
    "SENDING": "Odesílá se",
    "SENT": "Odesláno",
    "FAILED_RETRYABLE": "Chyba, zkusí se znovu",
    "FAILED_PERMANENT": "Neodesláno",
    "CANCELLED": "Odeslání zrušeno",
    "DELIVERY_UNKNOWN": "Nejisté doručení",
}


# Outbox states in which the message may still reach (or already reached) the server.
OUTBOX_ACTIVE_STATES = ("QUEUED", "SENDING", "FAILED_RETRYABLE", "DELIVERY_UNKNOWN")


def outbox_state_explanation(item: Dict[str, Any]) -> str:
    """What a queue state means for the user, including the last error (§7.1, §7.2)."""
    state = str(item.get("status") or "")
    error = str(item.get("last_error") or "").strip()
    texts = {
        "QUEUED": "Zpráva je uložena a čeká na odeslání. Dokud odesílání nezačne, lze ho zrušit.",
        "SENDING": "Zpráva se právě odesílá. Odeslání už nelze zrušit.",
        "SENT": "Server potvrdil přijetí zprávy.",
        "FAILED_RETRYABLE": "Odeslání se dočasně nezdařilo; aplikace to zkusí znovu automaticky"
        + (f" ({format_local_timestamp(item.get('next_retry_at') or '')})." if item.get("next_retry_at") else "."),
        "FAILED_PERMANENT": "Zprávu se nepodařilo odeslat a automaticky se již neodešle.",
        "CANCELLED": "Odeslání bylo zrušeno dříve, než začalo. Zpráva nebyla odeslána; text zůstal v Konceptech.",
        "DELIVERY_UNKNOWN": "Spojení se přerušilo po předání zprávy serveru. Server ji mohl přijmout, i když to "
        "nepotvrdil. Aplikace ji znovu neodešle sama: zkontrolujte složku Odeslaná pošta nebo se zeptejte "
        "příjemce, než ji odešlete znovu.",
    }
    text = texts.get(state, state)
    attempts = int(item.get("attempt_count") or 0)
    if attempts:
        text += f"\nPočet pokusů o odeslání: {attempts}."
    if error and state != "SENT":
        text += f"\nPoslední chyba: {error}"
    return text


class DraftsOutboxMixin:
    """Drafts folder, outbox folder and the user's decisions about queued mail."""

    @staticmethod
    def draft_list_item(draft: Dict[str, Any], queued_state: Optional[str] = None) -> Dict[str, Any]:
        """Message-list row for a locally stored draft; the draft itself rides along.

        `queued_state` is the outbox state of a message already sent from this
        draft (the draft is kept until the server confirms it, §7.1).
        """
        recipients = ", ".join(str(r) for r in (draft.get("to") or []) if r)
        status = "Koncept"
        if queued_state:
            status = f"Koncept, zpráva: {OUTBOX_STATE_LABELS.get(queued_state, queued_state).lower()}"
        return {
            "id": f"draft:{draft.get('id')}",
            "status": status,
            "queued_state": queued_state,
            "sender": f"Komu: {recipients}" if recipients else "Komu: (bez příjemce)",
            "subject": draft.get("subject") or "(bez předmětu)",
            "date": format_local_timestamp(draft.get("updated_at") or ""),
            "size": "",
            "body": draft.get("body") or "",
            "draft": draft,
        }

    def show_drafts_view(self, account_id: Optional[str] = None) -> None:
        """List the account's drafts from the encrypted database."""
        self._view_role = "drafts"
        self._view_account_id = account_id
        self._current_folder_id = None
        self._current_selected_msg_id = None
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.SetStatusText("Koncepty: načítám…", 0)
        self._reload_drafts()

    def _reload_drafts(self) -> None:
        if not self.core:
            self._on_drafts_loaded([], self._list_generation, "Koncepty nejsou dostupné: jádro aplikace neběží.")
            return
        generation = self._list_generation
        params = {"account_id": self._view_account_id} if self._view_account_id else {}

        def _worker() -> None:
            drafts: List[Dict[str, Any]] = []
            queued: Dict[str, str] = {}
            error: Optional[str] = None
            try:
                parsed = json.loads(self.core.query("draft.list", json.dumps(params)))
                drafts = parsed if isinstance(parsed, list) else []
                for item in self._query_outbox(self._view_account_id):
                    if item.get("draft_id") and item.get("status") in OUTBOX_ACTIVE_STATES:
                        queued[str(item["draft_id"])] = str(item["status"])
            except Exception as e:
                error = f"Koncepty se nepodařilo načíst: {e}"
            wx.CallAfter(self._on_drafts_loaded, drafts, generation, error, queued)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_drafts_loaded(
        self,
        drafts: List[Dict[str, Any]],
        generation: int,
        error: Optional[str] = None,
        queued: Optional[Dict[str, str]] = None,
    ) -> None:
        if generation != self._list_generation or self._view_role != "drafts":
            return  # the user has moved to another folder meanwhile
        queued = queued or {}
        items = [self.draft_list_item(d, queued.get(str(d.get("id")))) for d in drafts if isinstance(d, dict)]
        self.all_messages = items
        self.messages = list(items)
        self._populate_message_list()
        if error:
            summary = error
        elif items:
            summary = "Koncepty: " + czech_count(len(items), "koncept", "koncepty", "konceptů") + ". Enter koncept otevře."
        else:
            summary = "Žádné koncepty."
        if error or not items:
            self.txt_preview_headers.SetLabel(summary)
        self.SetStatusText(summary, 0)

    def open_selected_draft(self, msg: Dict[str, Any]) -> None:
        draft = msg.get("draft")
        if not isinstance(draft, dict):
            return
        state = msg.get("queued_state")
        if state:
            # Sending this draft again could deliver the message twice.
            answer = self._ask_choice(
                f"Zpráva z tohoto konceptu už byla zařazena k odeslání (stav: "
                f"{OUTBOX_STATE_LABELS.get(state, state).lower()}). Pokud ji odešlete znovu, "
                "příjemci ji mohou dostat dvakrát.\n\nOtevřít koncept přesto?",
                "Koncept již odeslané zprávy",
                ["Otevřít koncept", "Neotevírat"],
                warning=True,
            )
            if answer != "yes":
                return
        self.open_new_composer(initial_draft=draft, title="Koncept")

    def delete_selected_draft(self, msg: Dict[str, Any]) -> None:
        """Delete a local draft after confirmation (it never existed on the server)."""
        draft = msg.get("draft") or {}
        subject = draft.get("subject") or "(bez předmětu)"
        answer = wx.MessageBox(
            f"Opravdu smazat koncept „{subject}“? Tuto akci nelze vrátit.",
            "Smazat koncept",
            wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING,
            self,
        )
        if answer != wx.YES or not self.core:
            return
        try:
            self.core.execute("composer.delete_draft", json.dumps({"draft_id": draft.get("id")}))
        except Exception as e:
            wx.MessageBox(f"Koncept se nepodařilo smazat:\n{e}", "Smazat koncept", wx.OK | wx.ICON_ERROR, self)
            return
        self.SetStatusText(f"Koncept „{subject}“ byl smazán.", 0)
        self._reload_drafts()

    @staticmethod
    def outbox_list_item(item: Dict[str, Any]) -> Dict[str, Any]:
        recipients = ", ".join(str(r) for r in (item.get("recipients") or []) if r)
        state = str(item.get("status") or "")
        return {
            "id": f"outbox:{item.get('id')}",
            "status": OUTBOX_STATE_LABELS.get(state, state),
            "sender": f"Komu: {recipients}" if recipients else "Komu: (bez příjemce)",
            "subject": item.get("subject") or "(bez předmětu)",
            "date": format_local_timestamp(item.get("created_at") or ""),
            "size": "",
            "outbox": item,
        }

    def show_outbox_view(self, account_id: Optional[str] = None) -> None:
        self._view_role = "outbox"
        self._view_account_id = account_id
        self._current_folder_id = None
        self._current_selected_msg_id = None
        self._list_generation += 1
        self._reset_search()
        self.all_messages = []
        self.messages = []
        self.list_messages.set_items([])
        self.txt_preview.Clear()
        self._preview_msg = None
        self._update_preview_attachments([])
        self.SetStatusText("K odeslání: načítám…", 0)
        self._reload_outbox()

    def _query_outbox(self, account_id: Optional[str]) -> List[Dict[str, Any]]:
        params = {"account_id": account_id} if account_id else {}
        parsed = json.loads(self.core.query("outbox.list", json.dumps(params)))
        return parsed if isinstance(parsed, list) else []

    def _reload_outbox(self) -> None:
        if not self.core:
            return
        generation = self._list_generation
        account_id = self._view_account_id

        def _worker() -> None:
            items: List[Dict[str, Any]] = []
            error: Optional[str] = None
            try:
                items = self._query_outbox(account_id)
            except Exception as e:
                error = f"Frontu k odeslání se nepodařilo načíst: {e}"
            wx.CallAfter(self._on_outbox_loaded, items, generation, error)

        threading.Thread(target=_worker, daemon=True).start()

    def _on_outbox_loaded(self, items: List[Dict[str, Any]], generation: int, error: Optional[str] = None) -> None:
        if generation != self._list_generation or self._view_role != "outbox":
            return
        # Newest first, like the other folders.
        rows = [self.outbox_list_item(i) for i in reversed(items) if isinstance(i, dict)]
        self.all_messages = rows
        self.messages = list(rows)
        self._populate_message_list()
        if error:
            summary = error
        elif rows:
            summary = "K odeslání: " + czech_count(len(rows), "zpráva", "zprávy", "zpráv") + ". Enter otevře možnosti."
        else:
            summary = "Ve frontě k odeslání nejsou žádné zprávy."
        if error or not rows:
            self.txt_preview_headers.SetLabel(summary)
        self.SetStatusText(summary, 0)

    def _ask_choice(self, message: str, title: str, labels: List[str], warning: bool = False) -> str:
        """Modal choice with 2 or 3 labelled buttons; returns "yes", "no" or "cancel"."""
        style = (wx.YES_NO | wx.CANCEL if len(labels) == 3 else wx.YES_NO) | wx.NO_DEFAULT
        style |= wx.ICON_WARNING if warning else wx.ICON_QUESTION
        dlg = wx.MessageDialog(self, message, title, style)
        try:
            if len(labels) == 3:
                dlg.SetYesNoCancelLabels(*labels)
            else:
                dlg.SetYesNoLabels(*labels)
            result = dlg.ShowModal()
        finally:
            dlg.Destroy()
        return {wx.ID_YES: "yes", wx.ID_NO: "no"}.get(result, "cancel")

    def _pick(self, message: str, title: str, options: List[str]) -> Optional[int]:
        """Choose one of several actions; Escape / Cancel chooses none."""
        dlg = wx.SingleChoiceDialog(self, message, title, options)
        try:
            return dlg.GetSelection() if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def check_outbox_in_sent(self, outbox_id: str, subject: str) -> None:
        """Look for the message in Sent (§7.1). Found → sent; not found → unchanged."""
        if not self.core or not hasattr(self.core, "check_outbox_in_sent"):
            return
        self.SetStatusText(f"Hledám zprávu „{subject}“ ve složce Odeslaná pošta…", 0)

        def done(raw: Any, error: Optional[Exception]) -> None:
            if error is not None:
                key = getattr(error, "message_key", "")
                text = {"folder.sent_unknown": "Složka Odeslaná pošta tohoto účtu není známá; spusťte synchronizaci (F5).",
                        "message.no_message_id": "Zpráva nemá identifikátor Message-ID, podle kterého by šla najít."}.get(
                    key, remote_error_text(error))
                self.SetStatusText(text, 0)
                return
            if json.loads(raw).get("found"):
                self.SetStatusText(f"Zpráva „{subject}“ je ve složce Odeslaná pošta: server ji přijal. "
                                   "Je označena jako odeslaná.", 0)
            else:
                text = (f"Zpráva „{subject}“ ve složce Odeslaná pošta nalezena nebyla. To ještě neznamená, že nebyla "
                        "doručena: ne každý server ukládá odeslanou poštu. Stav zůstává nejistý.")
                self.SetStatusText(text, 0)
                wx.MessageBox(text, "Nejisté doručení", wx.OK | wx.ICON_INFORMATION, self)
            if self._view_role == "outbox":
                self._reload_outbox()

        self._in_background(lambda: self.core.check_outbox_in_sent(outbox_id), done)

    def _outbox_command(self, command: str, params: Dict[str, Any], failure: str) -> bool:
        try:
            self.core.execute(command, json.dumps(params))
            return True
        except Exception as e:
            wx.MessageBox(f"{failure}\n{e}", "Fronta k odeslání", wx.OK | wx.ICON_ERROR, self)
            return False

    def handle_outbox_item(self, item: Dict[str, Any]) -> None:
        """Offer the actions that are safe in the item's state (§7.1, §7.2)."""
        if not self.core:
            return
        state = str(item.get("status") or "")
        oid = item.get("id")
        subject = item.get("subject") or "(bez předmětu)"
        text = f"Zpráva „{subject}“: {OUTBOX_STATE_LABELS.get(state, state)}.\n\n{outbox_state_explanation(item)}"
        title = "Zpráva k odeslání"

        if state == "QUEUED":
            if self._ask_choice(text, title, ["Zrušit odeslání", "Zavřít"]) == "yes":
                self.cancel_outbox_message(str(oid), subject)
        elif state == "SENDING":
            wx.MessageBox(text, title, wx.OK | wx.ICON_INFORMATION, self)
        elif state in ("FAILED_RETRYABLE", "FAILED_PERMANENT"):
            choice = self._ask_choice(text, title, ["Zkusit odeslat znovu", "Odebrat z fronty", "Zavřít"])
            if choice == "yes":
                if self._outbox_command("outbox.retry", {"outbox_id": oid}, "Zprávu nelze znovu odeslat."):
                    self.SetStatusText(f"Zpráva „{subject}“ se znovu odesílá.", 0)
            elif choice == "no":
                self._discard_outbox_item(oid, subject)
        elif state == "DELIVERY_UNKNOWN":
            options = ["Zkontrolovat ve složce Odeslaná pošta", "Odeslat znovu…", "Odebrat z fronty"]
            picked = self._pick(text, title, options)
            if picked == 0:
                self.check_outbox_in_sent(str(oid), subject)
                return
            choice = {1: "yes", 2: "no"}.get(picked, "cancel")
            if choice == "yes":
                confirm = self._ask_choice(
                    "Server mohl zprávu už přijmout. Pokud ji odešlete znovu, příjemci ji mohou dostat dvakrát.\n\n"
                    "Opravdu odeslat znovu?",
                    "Možné dvojí doručení",
                    ["Odeslat znovu", "Neodesílat"],
                    warning=True,
                )
                if confirm == "yes" and self._outbox_command(
                    "outbox.retry",
                    {"outbox_id": oid, "confirm_possible_duplicate": True},
                    "Zprávu nelze znovu odeslat.",
                ):
                    self.SetStatusText(f"Zpráva „{subject}“ se znovu odesílá na vaši žádost.", 0)
            elif choice == "no":
                self._discard_outbox_item(oid, subject)
        else:  # SENT, CANCELLED
            if self._ask_choice(text, title, ["Odebrat ze seznamu", "Zavřít"]) == "yes":
                self._discard_outbox_item(oid, subject)
        if self._view_role == "outbox":
            self._reload_outbox()

    def _discard_outbox_item(self, oid: Any, subject: str) -> None:
        if self._outbox_command("outbox.discard", {"outbox_id": oid}, "Zprávu nelze odebrat z fronty."):
            self.SetStatusText(f"Zpráva „{subject}“ byla odebrána z fronty. Případný koncept zůstal v Konceptech.", 0)

    def cancel_outbox_message(self, outbox_id: str, subject: str = "") -> bool:
        """Undo-send (§7.2): succeeds only before transmission starts."""
        label = f"„{subject}“ " if subject else ""
        try:
            self.core.execute("outbox.cancel_send", json.dumps({"outbox_id": outbox_id}))
        except Exception:
            msg = (f"Zprávu {label}už nelze zrušit: odesílání začalo nebo skončilo. "
                   "Server ji mohl přijmout; stav najdete ve složce K odeslání.")
            self.SetStatusText(msg, 0)
            wx.MessageBox(msg, "Zrušit odeslání", wx.OK | wx.ICON_WARNING, self)
            return False
        if self._last_enqueued and self._last_enqueued[0] == outbox_id:
            self._last_enqueued = None
        self.SetStatusText(f"Odeslání zprávy {label}zrušeno. Zpráva nebyla odeslána; text zůstal v Konceptech.", 0)
        return True

    def undo_last_send(self) -> None:
        if not self.core or not self._last_enqueued:
            self.SetStatusText("Není žádná zpráva, jejíž odeslání by šlo zrušit.", 0)
            return
        outbox_id, subject = self._last_enqueued
        self.cancel_outbox_message(outbox_id, subject)

    def on_message_enqueued(self, outbox_id: str, subject: str, delay_seconds: int) -> None:
        """Called by the composer once the message is safely stored in the outbox."""
        self._last_enqueued = (outbox_id, subject)
        label = subject or "(bez předmětu)"
        self._outbox_subjects[outbox_id] = label
        if delay_seconds > 0:
            msg = (f"Zpráva „{label}“ je ve frontě a odešle se za {delay_seconds} s. "
                   "Odeslání zrušíte příkazem Zpráva, Zrušit odeslání.")
        else:
            msg = f"Zpráva „{label}“ je ve frontě a odesílá se."
        self.SetStatusText(msg, 0)
        if self._view_role == "outbox":
            self._reload_outbox()

    def send_pending_outbox(self) -> None:
        """Ctrl+M: send queued messages whose undo-send window is over, and due retries."""
        if not self.core:
            self.SetStatusText("Frontu nelze odeslat: jádro aplikace neběží.", 0)
            return
        if self._outbox_command("outbox.send_pending", {}, "Frontu k odeslání se nepodařilo odeslat."):
            self.SetStatusText("Odesílám zprávy čekající ve frontě…", 0)

    def on_outbox_event(self, event_type: str, payload: Dict[str, Any]) -> None:
        """Announce outbox progress; ambiguous and failed sends are critical (§11.3)."""
        oid = str(payload.get("outbox_id") or "")
        status = str(payload.get("status") or "")
        subject = self._outbox_subjects.get(oid, "")
        if self._last_enqueued and self._last_enqueued[0] == oid and status != "QUEUED":
            self._last_enqueued = None  # transmission started or ended: undo is no longer possible
        label = f"„{subject}“ " if subject else ""

        if event_type == "outbox.sent":
            self.SetStatusText(f"Zpráva {label}byla odeslána.", 0)
        elif event_type == "outbox.sending":
            self.SetStatusText(f"Odesílám zprávu {label}…", 0)
        elif event_type == "outbox.send_pending":
            count = int(payload.get("count") or 0)
            self.SetStatusText(
                "Odesílám " + czech_count(count, "zprávu", "zprávy", "zpráv") + " z fronty." if count
                else "Ve frontě nejsou žádné zprávy připravené k odeslání.", 0)
        elif event_type == "outbox.failed" and status == "FAILED_RETRYABLE":
            self.SetStatusText(f"Odeslání zprávy {label}se dočasně nezdařilo; zkusí se znovu automaticky.", 0)
        elif event_type in ("outbox.failed", "outbox.delivery_unknown"):
            if status == "DELIVERY_UNKNOWN" or event_type == "outbox.delivery_unknown":
                msg = (f"Nejisté doručení zprávy {label}: server ji mohl přijmout, i když to nepotvrdil. "
                       "Aplikace ji znovu neodešle sama. Zkontrolujte složku Odeslaná pošta; "
                       "možnosti najdete ve složce K odeslání.")
            else:
                msg = (f"Zprávu {label}se nepodařilo odeslat. Podrobnosti a možnost znovu odeslat "
                       "najdete ve složce K odeslání.")
            self.SetStatusText(msg, 0)
            # Data-loss-relevant state: allowed to interrupt (§11.3).
            wx.MessageBox(msg, "Odesílání zprávy", wx.OK | wx.ICON_WARNING, self)

        if self._view_role == "outbox":
            self._reload_outbox()
        elif self._view_role == "drafts" and event_type == "outbox.sent":
            self._reload_drafts()  # the sent message's draft is gone
