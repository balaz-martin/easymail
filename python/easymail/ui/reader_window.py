"""Standalone accessible message reader window per specification sections 10.1, 10.4, 11 and 13.

Accessibility & screen reader design (§10.4, §11):
  - Opens on Enter from message list
  - Closes predictably on Escape key
  - Reads security warnings first without stealing user focus
  - Alt+1 focuses attachments list
  - Alt+2 extracts and displays links with phishing check (§9.3)
  - Ctrl+Q toggles read/unread state (Linux: Ctrl+Shift+M, ADR 0015)
  - Ctrl+R opens reply, Ctrl+Shift+R opens reply-all, Ctrl+L opens forward (§13)
"""

import email.header
import functools
import html
import json
import re
import shutil
import threading
from typing import Any, Dict, List, Optional
import wx

from easymail.actions.registry import get_default_registry
from easymail.ui.composer_window import extract_email_address, extract_email_addresses
from easymail.ui.message_tools import LinkListDialog, ReadOnlyTextDialog, TextFinder, extract_links, print_message
from easymail.ui.shortcuts import accelerator_entries


def clean_display_text(text_val: Any) -> str:
    """Normalize line breaks and decode HTML entities for natural screen reader readout."""
    if not text_val:
        return ""
    s = str(text_val)
    s = s.replace("\r\n", "\n").replace("\r", "\n")
    if "&" in s and ";" in s:
        s = html.unescape(s)
    return s


def clean_header_text(header_val: str) -> str:
    """Decode any raw RFC 2047 encoded words in header strings to clean UTF-8 text.

    Called for every header of every listed message (80,000 rows in a large
    inbox) and for every painted list cell, so results are cached and text
    that needs no cleaning is returned as it is (§10.5)."""
    if not header_val:
        return ""
    if not isinstance(header_val, str):
        header_val = str(header_val)
    return _clean_header_text_cached(header_val)


@functools.lru_cache(maxsize=65536)
def _clean_header_text_cached(header_val: str) -> str:
    raw_val = clean_display_text(header_val)
    if "=?" not in raw_val:
        # printable excludes tabs, line breaks, control characters and NBSP
        if raw_val.isprintable() and "  " not in raw_val and raw_val == raw_val.strip():
            return raw_val
        cleaned = re.sub(r"[\x00-\x1f\x7f-\x9f]+", " ", raw_val)
        return re.sub(r"[\s\u00a0]+", " ", cleaned).strip()

    try:
        decoded_chunks = email.header.decode_header(raw_val)
        parts: List[str] = []
        for bytes_or_str, encoding in decoded_chunks:
            if isinstance(bytes_or_str, bytes):
                enc = encoding or "utf-8"
                enc_l = enc.lower()
                if enc_l in ["iso-8859-2", "latin2", "latin-2"]:
                    enc = "iso-8859-2"
                elif enc_l in ["windows-1250", "cp1250", "win-1250"]:
                    enc = "cp1250"
                part_str = bytes_or_str.decode(enc, errors="replace")
            else:
                part_str = str(bytes_or_str)
            parts.append(part_str)

        res = "".join(parts) if all(p.startswith(" ") or p.endswith(" ") for p in parts[1:]) else " ".join(parts)
        res = re.sub(r"[\x00-\x1f\x7f-\x9f]+", " ", res)
        return re.sub(r"[\s\u00a0]+", " ", res).strip()
    except Exception:
        return re.sub(r"[\s\u00a0]+", " ", raw_val).strip()


class MessageReaderWindow(wx.Frame):
    """Accessible standalone message reader window for EasyMail."""

    def __init__(
        self,
        parent: Optional[wx.Window],
        message: Dict[str, Any],
        core: Optional[Any] = None,
        accounts: Optional[List[Dict[str, Any]]] = None,
        title: str = "Čtení zprávy",
    ):
        clean_subj = clean_header_text(message.get("subject", "(Bez předmětu)"))
        super().__init__(
            parent,
            title=f"{clean_subj} — {title}",
            size=(800, 600),
            style=wx.DEFAULT_FRAME_STYLE,
        )
        self.message = dict(message)
        self.message["subject"] = clean_subj
        self.message["sender"] = clean_header_text(self.message.get("sender", ""))
        self.message["date"] = clean_header_text(self.message.get("date", ""))

        self.core = core
        self.accounts = accounts or []
        self.SetName("Okno čtení e-mailové zprávy")

        self._init_ui()
        self._setup_shortcuts()
        self.CentreOnParent()
        self.load_html()

        # Load message body if not yet present (a message from a file has it already).
        existing_body = self.message.get("body")
        if not self.is_local_file and (not existing_body or not str(existing_body).strip()):
            self._request_body()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        panel.SetName("Hlavní panel čtečky zprávy")
        main_sizer = wx.BoxSizer(wx.VERTICAL)

        # 1. Header Information Box (§10.4)
        header_sizer = wx.FlexGridSizer(rows=4, cols=2, vgap=4, hgap=10)
        header_sizer.AddGrowableCol(1, 1)

        lbl_sender = wx.StaticText(panel, label="Odesílatel:")
        self.txt_sender = wx.TextCtrl(
            panel,
            value=self.message.get("sender", ""),
            style=wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_sender.SetName("Odesílatel zprávy")
        header_sizer.Add(lbl_sender, 0, wx.ALIGN_CENTER_VERTICAL)
        header_sizer.Add(self.txt_sender, 1, wx.EXPAND)

        lbl_subj = wx.StaticText(panel, label="Předmět:")
        self.txt_subject = wx.TextCtrl(
            panel,
            value=self.message.get("subject", ""),
            style=wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_subject.SetName("Předmět zprávy")
        header_sizer.Add(lbl_subj, 0, wx.ALIGN_CENTER_VERTICAL)
        header_sizer.Add(self.txt_subject, 1, wx.EXPAND)

        lbl_date = wx.StaticText(panel, label="Datum:")
        self.txt_date = wx.TextCtrl(
            panel,
            value=self.message.get("date", ""),
            style=wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_date.SetName("Datum doručení zprávy")
        header_sizer.Add(lbl_date, 0, wx.ALIGN_CENTER_VERTICAL)
        header_sizer.Add(self.txt_date, 1, wx.EXPAND)

        lbl_status = wx.StaticText(panel, label="Stav:")
        self.txt_status = wx.TextCtrl(
            panel,
            value="Nepřečteno" if self.message.get("is_read") is False else "Přečteno",
            style=wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_status.SetName("Stav přečtení zprávy")
        header_sizer.Add(lbl_status, 0, wx.ALIGN_CENTER_VERTICAL)
        header_sizer.Add(self.txt_status, 1, wx.EXPAND)

        main_sizer.Add(header_sizer, 0, wx.EXPAND | wx.ALL, 10)

        # 2. Security Summary banner (§10.4, §17)
        self.lbl_security = wx.StaticText(panel, label=self.security_text())
        self.lbl_security.SetName("Bezpečnostní informace o zprávě")
        main_sizer.Add(self.lbl_security, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 3. Attachments area (Alt+1)
        self.attachments: List[Dict[str, Any]] = self.message.get("attachments", [])
        self.box_attachments = wx.StaticBox(
            panel, label=f"Přílohy ({len(self.attachments)}) [Alt+1]"
        )
        self.box_attachments.SetName("Seznam příloh zprávy")
        att_sizer = wx.StaticBoxSizer(self.box_attachments, wx.HORIZONTAL)

        self.list_attachments = wx.ListBox(self.box_attachments, style=wx.LB_SINGLE)
        self.list_attachments.SetName("Přílohy zprávy")
        for att in self.attachments:
            fn = clean_header_text(att.get("filename", "priloha"))
            sz = att.get("size", 0)
            self.list_attachments.Append(f"{fn} ({sz} B)")

        att_sizer.Add(self.list_attachments, 1, wx.EXPAND)
        self.btn_save_att = wx.Button(self.box_attachments, label="Uložit přílohu...")
        self.btn_save_att.SetName("Uložit vybranou přílohu")
        self.btn_save_att.Bind(wx.EVT_BUTTON, self.on_save_attachment)
        att_sizer.Add(self.btn_save_att, 0, wx.LEFT, 6)

        if not self.attachments:
            self.box_attachments.Hide()
            self.list_attachments.Hide()
            self.btn_save_att.Hide()

        main_sizer.Add(att_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 4. Message Body (Plain text default §9.2)
        body_text = self.message.get("body")
        if not body_text or not str(body_text).strip():
            display_body = "Načítám text zprávy..."
        else:
            display_body = clean_display_text(body_text)

        self.txt_body = wx.TextCtrl(
            panel,
            value=display_body,
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_THEME,
        )
        self.txt_body.SetName("Text těla zprávy")
        self.txt_body.SetHelpText("Tělo zprávy v prostém textu. Pohyb šipkami.")
        main_sizer.Add(self.txt_body, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # Experimental HTML view (ADR 0010): only when switched on in the settings.
        self.html_view = None
        self.html_document: Optional[str] = None
        self.showing_html = False
        if self.html_enabled():
            from easymail.ui.html_view import create_html_view

            self.html_view = create_html_view(panel, self.open_link)
            if self.html_view is not None:
                main_sizer.Add(self.html_view.ctrl, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
                main_sizer.Hide(self.html_view.ctrl)

        # 5. Quick reply actions bar
        actions_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_reply = wx.Button(panel, label="Odpovědět [Ctrl+R]")
        self.btn_reply.SetName("Odpovědět odesílateli")
        self.btn_reply.Bind(wx.EVT_BUTTON, lambda _: self.on_reply(False))
        actions_sizer.Add(self.btn_reply, 0, wx.RIGHT, 6)

        self.btn_reply_all = wx.Button(panel, label="Odpovědět všem [Ctrl+Shift+R]")
        self.btn_reply_all.SetName("Odpovědět všem příjemcům")
        self.btn_reply_all.Bind(wx.EVT_BUTTON, lambda _: self.on_reply(True))
        actions_sizer.Add(self.btn_reply_all, 0, wx.RIGHT, 6)

        self.btn_forward = wx.Button(panel, label="Přeposlat [Ctrl+L]")
        self.btn_forward.SetName("Přeposlat zprávu")
        self.btn_forward.Bind(wx.EVT_BUTTON, lambda _: self.on_forward())
        actions_sizer.Add(self.btn_forward, 0)

        main_sizer.Add(actions_sizer, 0, wx.ALIGN_RIGHT | wx.RIGHT | wx.BOTTOM, 10)

        # Status line for results of reader actions (read by screen readers on focus).
        self.lbl_status = wx.StaticText(panel, label="")
        self.lbl_status.SetName("Stav okna čtení")
        main_sizer.Add(self.lbl_status, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        panel.SetSizer(main_sizer)

        wx.CallAfter(self.txt_body.SetFocus)

    def reader_action_handlers(self) -> Dict[str, Any]:
        """Reader actions (§13); shortcuts come from the Action Registry."""
        return {
            "msg.new": self.on_new_message,
            "msg.reply": lambda: self.on_reply(False),
            "msg.reply_all": lambda: self.on_reply(True),
            "msg.forward": self.on_forward,
            "msg.mark_read": self.toggle_read_state,
            "view.extract_attachments": self.focus_attachments,
            "view.extract_links": self.show_extracted_links,
            "view.raw_source": self.show_source,
            "file.save_as": self.save_as,
            "file.print": self.print_message,
            "view.toggle_html": self.toggle_html,
            "edit.find_in_msg": lambda: self._finder.find(self, self.txt_body, self.announce),
            "edit.find_next": lambda: self._finder.find_next(self.txt_body, self.announce),
        }

    def _setup_shortcuts(self) -> None:
        """Accelerators from the registry for the reader's actions, plus Escape to close."""
        self._finder = TextFinder()
        handlers = self.reader_action_handlers()
        ids: Dict[str, int] = {}

        def bind(action_id: str) -> int:
            ids[action_id] = wx.NewIdRef()
            self.Bind(wx.EVT_MENU, lambda _e, h=handlers[action_id]: h(), id=ids[action_id])
            return ids[action_id]

        registry = get_default_registry()
        entries = accelerator_entries(registry, list(handlers), bind)
        # The same shortcuts while focus is in the HTML page (the page keeps the keys otherwise).
        from easymail.ui.html_view import normalize_shortcut

        self._page_keys: Dict[str, Any] = {"ESCAPE": self.Close}
        for action_id, handler in handlers.items():
            action = registry.get(action_id)
            key = normalize_shortcut(action.current_shortcut) if action and action.is_enabled else ""
            if key:
                self._page_keys[key] = handler
        if self.html_view is not None:
            self.html_view.set_keys(list(self._page_keys), self.on_page_key)
        close_id = wx.NewIdRef()
        self.Bind(wx.EVT_MENU, lambda _e: self.Close(), id=close_id)
        entries.append(wx.AcceleratorEntry(wx.ACCEL_NORMAL, wx.WXK_ESCAPE, close_id))
        self.SetAcceleratorTable(wx.AcceleratorTable(entries))

    def announce(self, text: str) -> None:
        self.lbl_status.SetLabel(text)

    # --- experimental HTML view (ADR 0010) ------------------------------------

    def html_enabled(self) -> bool:
        settings = getattr(self.GetParent(), "settings", None)
        try:
            return bool(settings is not None and settings.get("security.html_view")) and not self.is_local_file
        except Exception:
            return False

    def on_page_key(self, combo: str) -> None:
        """A window shortcut pressed while focus is in the HTML page."""
        handler = self._page_keys.get(combo)
        if handler is not None and self:
            handler()

    def open_link(self, url: str) -> None:
        """A link activated in the HTML view: the same check as the link list."""
        from easymail.ui.message_tools import analyse_link, open_link_safely

        if open_link_safely(self, url, analyse_link(self.core, url)):
            self.announce(f"Odkaz otevřen v prohlížeči: {url}")

    def load_html(self) -> None:
        """Ask the core for the sanitized page in the background; show it when
        the message has an HTML part, otherwise stay with plain text."""
        if self.html_view is None or not self.core or not hasattr(self.core, "get_message_html"):
            return
        msg_id = str(self.message.get("id") or "")

        def worker() -> None:
            try:
                doc, error = self.core.get_message_html(msg_id), None
            except Exception as e:
                doc, error = None, e
            wx.CallAfter(self._on_html, doc, error)

        threading.Thread(target=worker, daemon=True).start()

    def _on_html(self, document: Optional[str], error: Optional[Exception]) -> None:
        if not self or self.html_view is None:
            return
        if error is not None:
            self.announce("HTML podobu zprávy se nepodařilo načíst; zobrazen prostý text.")
            return
        if not document:
            self.announce("Zpráva nemá HTML podobu; zobrazen prostý text.")
            return
        self.html_document = document
        from easymail.ui.appearance import Look

        # The reader's font size and colours also in the page (our own style).
        css = Look(getattr(self.GetParent(), "settings", None)).css()
        if css:
            document = document.replace("</head>", f"<style>{css}</style></head>", 1)
        self.html_view.show(document)
        self.show_html(True)

    def show_html(self, on: bool) -> None:
        if self.html_view is None:
            return
        sizer = self.txt_body.GetContainingSizer()
        sizer.Show(self.html_view.ctrl, on)
        sizer.Show(self.txt_body, not on)
        sizer.Layout()
        self.showing_html = on
        (self.html_view.ctrl if on else self.txt_body).SetFocus()
        self.announce("Zobrazeno jako HTML (pokusná funkce). Ctrl+Shift+H přepne na prostý text." if on
                      else "Zobrazen prostý text. Ctrl+Shift+H přepne na HTML.")

    def toggle_html(self) -> None:
        if self.html_view is None:
            self.announce("HTML zobrazení je vypnuté (Nastavení, Soukromí a zabezpečení) nebo není k dispozici.")
            return
        if self.html_document is None:
            self.announce("HTML podoba zprávy není k dispozici.")
            return
        self.show_html(not self.showing_html)

    @property
    def is_local_file(self) -> bool:
        """Message opened from an .eml file: nothing is fetched from or changed on a server."""
        return bool(self.message.get("local_only"))

    def show_source(self) -> None:
        if self.is_local_file:
            try:
                with open(self.message["eml_path"], "rb") as f:
                    text = f.read(50 * 1024 * 1024).decode("utf-8", errors="replace")
            except OSError as e:
                self.announce(f"Soubor nelze přečíst: {e.strerror}")
                return
            self._show_text("Zdroj zprávy a hlavičky", text)
            return
        if not self.core:
            return
        msg_id = str(self.message.get("id") or "")
        self.announce("Načítám zdroj zprávy…")

        def worker() -> None:
            try:
                text = self.core.get_message_source(msg_id)
                wx.CallAfter(self._show_text, "Zdroj zprávy a hlavičky", text)
            except Exception as e:
                wx.CallAfter(self.announce, f"Zdroj zprávy se nepodařilo načíst ({getattr(e, 'message_key', e)}).")

        threading.Thread(target=worker, daemon=True).start()

    def _show_text(self, title: str, text: str) -> None:
        if not self:
            return  # window closed meanwhile (§3.2)
        dlg = ReadOnlyTextDialog(self, title, text, "Zdrojový text zprávy")
        try:
            dlg.ShowModal()
        finally:
            dlg.Destroy()

    def save_as(self) -> None:
        subject = re.sub(r'[\\/:*?"<>|\x00-\x1f]+', "_", str(self.message.get("subject") or "zprava")).strip(" ._")
        dlg = wx.FileDialog(self, "Uložit zprávu jako", defaultFile=f"{(subject or 'zprava')[:80]}.eml",
                            wildcard="Zpráva e-mailu (*.eml)|*.eml", style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT)
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return
            path = dlg.GetPath()
        finally:
            dlg.Destroy()
        if self.is_local_file:
            try:
                shutil.copyfile(self.message["eml_path"], path)
                self.announce(f"Zpráva byla uložena do souboru {path}.")
            except OSError as e:
                self.announce(f"Zprávu se nepodařilo uložit: {e.strerror}")
            return
        if not self.core:
            return
        msg_id = str(self.message.get("id") or "")

        def worker() -> None:
            try:
                self.core.save_message_source(msg_id, path)
                wx.CallAfter(self.announce, f"Zpráva byla uložena do souboru {path}.")
            except Exception as e:
                wx.CallAfter(self.announce, f"Zprávu se nepodařilo uložit ({getattr(e, 'message_key', e)}).")

        threading.Thread(target=worker, daemon=True).start()

    def print_message(self) -> None:
        headers = {
            "Od": str(self.message.get("sender") or ""),
            "Komu": str(self.message.get("recipients") or ""),
            "Datum": str(self.message.get("date") or ""),
            "Předmět": str(self.message.get("subject") or ""),
        }
        if not print_message(self, headers, self.txt_body.GetValue()):
            self.announce("Tisk byl zrušen nebo se nezdařil.")

    def on_new_message(self) -> None:
        parent = self.GetParent()
        if parent and hasattr(parent, "open_new_composer"):
            parent.open_new_composer()

    def on_reply(self, reply_all: bool = False) -> None:
        parent = self.GetParent()
        if parent and hasattr(parent, "open_new_composer"):
            sender = clean_header_text(self.message.get("sender", ""))
            subj = clean_header_text(self.message.get("subject", ""))
            date = clean_header_text(self.message.get("date", ""))
            body = self.txt_body.GetValue()
            msg_id = self.message.get("message_id")
            orig_refs = self.message.get("references")

            clean_subj = subj if subj.lower().startswith("re:") else f"Re: {subj}"
            quoted_body = f"\n\nDne {date}, {sender} napsal(a):\n"
            for line in body.splitlines():
                quoted_body += f"> {line}\n"

            clean_sender_email = extract_email_address(sender)
            to_list = [clean_sender_email] if clean_sender_email else ([sender] if sender else [])
            cc_list: List[str] = []

            if reply_all:
                raw_to = extract_email_addresses(self.message.get("to", []))
                raw_cc = extract_email_addresses(self.message.get("cc", []))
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
            parent.open_new_composer(initial_draft=draft, title=title)

    def on_forward(self) -> None:
        parent = self.GetParent()
        if parent and hasattr(parent, "open_new_composer"):
            sender = clean_header_text(self.message.get("sender", ""))
            subj = clean_header_text(self.message.get("subject", ""))
            date = clean_header_text(self.message.get("date", ""))
            body = self.txt_body.GetValue()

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
                "attachments": self.attachments,
            }
            parent.open_new_composer(initial_draft=draft, title="Přeposlat zprávu")

    def _request_body(self) -> None:
        """Body from the local cache at once, otherwise one asynchronous backend
        request; the result arrives as `message.body_loaded` (§3.2)."""
        msg_id = str(self.message.get("id") or self.message.get("uid") or "")
        if not self.core:
            return
        if hasattr(self.core, "get_cached_message_body"):
            try:
                cached = self.core.get_cached_message_body(msg_id)
            except Exception:
                cached = None
            if cached:
                self.update_body_content(cached, None)
                return
        params = {
            "message_id": msg_id,
            "account_id": self.message.get("account_id", ""),
            "uid": self.message.get("uid", 0),
            "folder": self.message.get("folder", ""),
        }
        try:
            self.core.execute("message.get_body", json.dumps(params))
        except Exception as ex:
            self.set_body_error(f"Chyba při načítání textu zprávy: {ex}")

    def update_body_content(self, body_text: str, attachments: Optional[List[Dict[str, Any]]] = None) -> None:
        """Update window text when body is loaded from backend event or direct thread."""
        clean_text = clean_display_text(body_text)
        self.message["body"] = clean_text
        self.message["body_loaded"] = True
        self.txt_body.SetValue(clean_text)
        if attachments is not None:
            self.attachments = attachments
            self.list_attachments.Clear()
            for att in attachments:
                fn = clean_header_text(att.get("filename", "priloha"))
                sz = att.get("size", 0)
                self.list_attachments.Append(f"{fn} ({sz} B)")
            if self.attachments:
                self.box_attachments.Show()
                self.list_attachments.Show()
                self.btn_save_att.Show()
            else:
                self.box_attachments.Hide()
                self.list_attachments.Hide()
                self.btn_save_att.Hide()
            self.Layout()

    def set_body_error(self, error_message: str) -> None:
        """Display error message in body view when body fetching fails."""
        self.txt_body.SetValue(error_message)

    def focus_attachments(self) -> None:
        if self.attachments and self.list_attachments.IsShown():
            self.list_attachments.SetFocus()
        else:
            wx.Bell()

    def show_extracted_links(self) -> None:
        """Links with their real destinations and a phishing check (§9.3, Alt+2)."""
        links = extract_links(self.txt_body.GetValue())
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

    def toggle_read_state(self) -> None:
        if self.is_local_file:
            self.announce("Zpráva ze souboru nemá stav přečtení na serveru.")
            return
        if not self.core or not self.message.get("id") or not hasattr(self.core, "change_message_flag"):
            return
        new_read = self.message.get("is_read") is False
        parent = self.GetParent()
        if parent is not None and hasattr(parent, "change_flag"):
            # The list and this window share the row: both change at once.
            parent.change_flag(self.message, "seen", new_read, quiet=True)
            self.announce("Označeno jako přečtené." if new_read else "Označeno jako nepřečtené.")
            return
        msg_id = str(self.message.get("id"))
        self.announce("Měním stav přečtení…")

        def worker() -> None:
            try:
                status, error = self.core.change_message_flag(msg_id, "seen", new_read), None
            except Exception as e:
                status, error = None, e
            wx.CallAfter(self._on_read_changed, new_read, status, error)

        threading.Thread(target=worker, daemon=True).start()

    def security_text(self) -> str:
        """Banner: how the message arrived and what is known about its sender
        (SPF / DKIM / DMARC from the account's provider, §9.3)."""
        if self.message.get("local_only"):
            return "Zabezpečení: zpráva otevřená ze souboru; odesílatel nebyl ověřen. Vzdálený obsah se nenačítá."
        auth = self.message.get("authentication")
        if not isinstance(auth, dict) and self.core and hasattr(self.core, "get_message_authentication"):
            try:
                raw = self.core.get_message_authentication(str(self.message.get("id") or ""))
                auth = json.loads(raw) if raw else None
                if isinstance(auth, dict):
                    self.message["authentication"] = auth
            except Exception:
                auth = None
        base = "Zabezpečení: zpráva stažena přes ověřené šifrované spojení. Vzdálený obsah se nenačítá."
        if isinstance(auth, dict) and auth.get("text_cs"):
            return f"{auth['text_cs']} {base}"
        return base

    def show_authentication(self) -> None:
        """The sender authentication became known (body fetched)."""
        if self:
            self.lbl_security.SetLabel(self.security_text())
            self.lbl_security.Wrap(max(self.GetClientSize().width - 30, 300))
            self.Layout()

    def show_read_state(self) -> None:
        """The shared row changed (here, in the list or on the server)."""
        if self:
            self.txt_status.SetValue("Nepřečteno" if self.message.get("is_read") is False else "Přečteno")

    def _on_read_changed(self, new_read: bool, status: Optional[str], error: Optional[Exception]) -> None:
        """The state shown only changes after the server confirmed it (or offline: pending)."""
        if not self:
            return
        if error is not None:
            self.announce(f"Stav přečtení se nepodařilo změnit ({getattr(error, 'code', error)}).")
            return
        self.txt_status.SetValue("Přečteno" if new_read else "Nepřečteno")
        self.announce("Změna se odešle po připojení." if status == "pending" else
                      ("Označeno jako přečtené." if new_read else "Označeno jako nepřečtené."))

    def on_save_attachment(self, _event: wx.CommandEvent) -> None:
        sel = self.list_attachments.GetSelection()
        if sel == wx.NOT_FOUND:
            wx.MessageBox("Vyberte prosím přílohu k uložení.", "Uložit přílohu", wx.OK | wx.ICON_INFORMATION, self)
            return
        att = self.attachments[sel]
        filename = clean_header_text(att.get("filename", "priloha.dat"))
        att_idx = att.get("index", sel)
        msg_id = str(self.message.get("id") or self.message.get("uid") or "")

        dlg = wx.FileDialog(
            self,
            message="Uložit přílohu jako...",
            defaultFile=filename,
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                if self.is_local_file and self.core and hasattr(self.core, "save_eml_attachment"):
                    eml_path = self.message["eml_path"]

                    def _save_eml_worker(idx=att_idx, target=path, name=filename) -> None:
                        try:
                            saved = self.core.save_eml_attachment(eml_path, idx, target)
                            wx.CallAfter(self.announce, f"Příloha '{name}' byla uložena do {saved}.")
                        except Exception as err:
                            wx.CallAfter(self.announce, f"Přílohu '{name}' se nepodařilo uložit ({getattr(err, 'message_key', err)}).")

                    threading.Thread(target=_save_eml_worker, daemon=True).start()
                elif self.core and hasattr(self.core, "save_message_attachment"):
                    # May download from the server: never on the GUI thread (§3.2).
                    def _save_worker(m_id=msg_id, idx=att_idx, target=path, name=filename) -> None:
                        try:
                            self.core.save_message_attachment(m_id, idx, target)
                            wx.CallAfter(
                                wx.MessageBox,
                                f"Příloha '{name}' byla bezpečně uložena do:\n{target}",
                                "Příloha uložena",
                                wx.OK | wx.ICON_INFORMATION,
                                self,
                            )
                        except Exception as err:
                            wx.CallAfter(
                                wx.MessageBox,
                                f"Přílohu '{name}' se nepodařilo uložit:\n{err}",
                                "Chyba při ukládání přílohy",
                                wx.OK | wx.ICON_ERROR,
                                self,
                            )

                    threading.Thread(target=_save_worker, daemon=True).start()
                else:
                    # Never claim a save that did not happen.
                    self.announce("Přílohu nelze uložit: jádro aplikace neběží.")
        finally:
            dlg.Destroy()
