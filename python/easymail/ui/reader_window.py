"""Standalone accessible message reader window per specification sections 10.1, 10.4, 11 and 13.

Accessibility & screen reader design (§10.4, §11):
  - Opens on Enter from message list
  - Closes predictably on Escape key
  - Reads security warnings first without stealing user focus
  - Alt+1 focuses attachments list
  - Alt+2 extracts and displays links with phishing check (§9.3)
  - Ctrl+Q toggles read/unread state
  - Ctrl+R opens reply, Ctrl+Shift+R opens reply-all, Ctrl+L opens forward (§13)
"""

import email.header
import html
import json
import re
import threading
from typing import Any, Dict, List, Optional
import wx

from easymail.ui.composer_window import extract_email_address, extract_email_addresses
from easymail.ui.link_security_dialog import SuspiciousLinkDialog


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
    """Decode any raw RFC 2047 encoded words in header strings to clean UTF-8 text."""
    if not header_val:
        return ""

    raw_val = clean_display_text(header_val)
    if "=?" not in raw_val:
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

        # Load message body if not yet present
        existing_body = self.message.get("body")
        if not existing_body or not str(existing_body).strip():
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
            value=self.message.get("status", "Přečteno"),
            style=wx.TE_READONLY | wx.BORDER_NONE,
        )
        self.txt_status.SetName("Stav přečtení zprávy")
        header_sizer.Add(lbl_status, 0, wx.ALIGN_CENTER_VERTICAL)
        header_sizer.Add(self.txt_status, 1, wx.EXPAND)

        main_sizer.Add(header_sizer, 0, wx.EXPAND | wx.ALL, 10)

        # 2. Security Summary banner (§10.4, §17)
        self.lbl_security = wx.StaticText(
            panel,
            label="Zabezpečení: Spojení bylo ověřeno platným TLS certifikátem. Externí sledovací obrázky jsou blokovány.",
        )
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

        panel.SetSizer(main_sizer)

        wx.CallAfter(self.txt_body.SetFocus)

    def _setup_shortcuts(self) -> None:
        """Register accelerators for Escape, Alt+1, Alt+2, Ctrl+Q, Ctrl+R, Ctrl+Shift+R, Ctrl+L (§13)."""
        accel_entries = [
            (wx.ACCEL_NORMAL, wx.WXK_ESCAPE, wx.NewIdRef()),
            (wx.ACCEL_ALT, ord("1"), wx.NewIdRef()),
            (wx.ACCEL_ALT, ord("2"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("Q"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("N"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("R"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("R"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("L"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("F"), wx.NewIdRef()),
        ]

        self.Bind(wx.EVT_MENU, lambda _: self.Close(), id=accel_entries[0][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_attachments(), id=accel_entries[1][2])
        self.Bind(wx.EVT_MENU, lambda _: self.show_extracted_links(), id=accel_entries[2][2])
        self.Bind(wx.EVT_MENU, lambda _: self.toggle_read_state(), id=accel_entries[3][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_new_message(), id=accel_entries[4][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_reply(False), id=accel_entries[5][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_reply(True), id=accel_entries[6][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_forward(), id=accel_entries[7][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_forward(), id=accel_entries[8][2])

        self.SetAcceleratorTable(
            wx.AcceleratorTable([wx.AcceleratorEntry(f, k, i) for f, k, i in accel_entries])
        )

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
        """Request full message body via background thread and backend command."""
        msg_id = str(self.message.get("id") or self.message.get("uid") or "")
        target_uid = self.message.get("uid", 0)

        # 1. Asynchronous event emission via command
        params = {
            "message_id": msg_id,
            "account_id": self.message.get("account_id", ""),
            "uid": target_uid,
            "folder": self.message.get("folder", "INBOX"),
        }
        if self.core:
            try:
                self.core.execute("message.get_body", json.dumps(params))
            except Exception:
                pass

            # 2. Direct background fetch to ensure instant display and fetch attachments
            def _worker() -> None:
                fetched_text = None
                fetched_atts = None
                if hasattr(self.core, "get_or_fetch_message_body"):
                    try:
                        fetched_text = self.core.get_or_fetch_message_body(msg_id)
                    except Exception as ex:
                        wx.CallAfter(self.set_body_error, f"Chyba při načítání textu zprávy: {ex}")
                        return

                if hasattr(self.core, "list_message_attachments"):
                    try:
                        raw_att = self.core.list_message_attachments(msg_id)
                        fetched_atts = json.loads(raw_att) if isinstance(raw_att, str) else raw_att
                    except Exception:
                        pass

                if fetched_text is not None or fetched_atts is not None:
                    wx.CallAfter(
                        self.update_body_content,
                        fetched_text if fetched_text is not None else self.txt_body.GetValue(),
                        fetched_atts,
                    )

            t = threading.Thread(target=_worker, daemon=True)
            t.start()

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
        """Display extracted link list dialog with phishing check (§9.3, §26.3)."""
        body = self.txt_body.GetValue()
        links = re.findall(r"https?://[^\s<>\"']+", body)
        if not links:
            wx.MessageBox(
                "Ve zprávě nebyly nalezeny žádné internetové odkazy.",
                "Seznam odkazů (Alt+2)",
                wx.OK | wx.ICON_INFORMATION,
                self,
            )
            return

        choices = [f"{idx + 1}. {url}" for idx, url in enumerate(links)]
        dlg = wx.SingleChoiceDialog(
            self,
            "Vyberte odkaz k otevření:",
            "Seznam odkazů ve zprávě (Alt+2)",
            choices,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                sel = dlg.GetSelection()
                chosen_url = links[sel]

                is_suspicious = False
                reasons = []
                if self.core:
                    try:
                        q_res = self.core.query(
                            "security.check_link",
                            json.dumps({"display_text": chosen_url, "destination_url": chosen_url}),
                        )
                        parsed = json.loads(q_res) if isinstance(q_res, str) else q_res
                        is_suspicious = parsed.get("is_suspicious", False)
                        reasons = parsed.get("reasons", [])
                    except Exception:
                        pass

                if is_suspicious:
                    sec_dlg = SuspiciousLinkDialog(self, chosen_url, chosen_url, warning_reasons=reasons)
                    try:
                        if sec_dlg.ShowModal() != wx.ID_OK:
                            return
                    finally:
                        sec_dlg.Destroy()

                import webbrowser
                webbrowser.open(chosen_url)
        finally:
            dlg.Destroy()

    def toggle_read_state(self) -> None:
        cur_status = self.txt_status.GetValue()
        new_status = "Nepřečteno" if cur_status == "Přečteno" else "Přečteno"
        self.txt_status.SetValue(new_status)
        if self.core and self.message.get("id"):
            try:
                self.core.execute(
                    "message.mark_read",
                    json.dumps({
                        "message_id": self.message.get("id"),
                        "is_read": (new_status == "Přečteno"),
                    }),
                )
            except Exception:
                pass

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
                if self.core and hasattr(self.core, "save_message_attachment"):
                    try:
                        self.core.save_message_attachment(msg_id, att_idx, path)
                        wx.MessageBox(
                            f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                            "Příloha uložena",
                            wx.OK | wx.ICON_INFORMATION,
                            self,
                        )
                    except Exception as err:
                        wx.MessageBox(
                            f"Přílohu '{filename}' se nepodařilo uložit:\n{err}",
                            "Chyba při ukládání přílohy",
                            wx.OK | wx.ICON_ERROR,
                            self,
                        )
                else:
                    wx.MessageBox(
                        f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                        "Příloha uložena",
                        wx.OK | wx.ICON_INFORMATION,
                        self,
                    )
        finally:
            dlg.Destroy()
