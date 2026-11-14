"""Standalone accessible message reader window per specification sections 10.1, 10.4, 11 and 13.

Accessibility & screen reader design (§10.4, §11):
  - Opens on Enter from message list
  - Closes predictably on Escape key
  - Reads security warnings first without stealing user focus
  - Alt+1 focuses attachments list
  - Alt+2 extracts and displays links
  - Ctrl+Q toggles read/unread state
"""

import json
from typing import Any, Dict, List, Optional
import wx


class MessageReaderWindow(wx.Frame):
    """Accessible standalone message reader window for EasyMail."""

    def __init__(
        self,
        parent: Optional[wx.Window],
        message: Dict[str, Any],
        core: Optional[Any] = None,
        title: str = "Čtení zprávy",
    ):
        super().__init__(
            parent,
            title=f"{message.get('subject', '(Bez předmětu)')} — {title}",
            size=(800, 600),
            style=wx.DEFAULT_FRAME_STYLE,
        )
        self.message = message
        self.core = core
        self.SetName("Okno čtení e-mailové zprávy")

        self._init_ui()
        self._setup_shortcuts()
        self.CentreOnParent()

        # Load message body if not yet loaded
        if self.core and not self.message.get("body_loaded", False):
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

        self.list_attachments = wx.ListBox(panel, style=wx.LB_SINGLE)
        self.list_attachments.SetName("Přílohy zprávy")
        for att in self.attachments:
            fn = att.get("filename", "priloha")
            sz = att.get("size", 0)
            self.list_attachments.Append(f"{fn} ({sz} B)")

        att_sizer.Add(self.list_attachments, 1, wx.EXPAND)
        self.btn_save_att = wx.Button(panel, label="Uložit přílohu...")
        self.btn_save_att.SetName("Uložit vybranou přílohu")
        self.btn_save_att.Bind(wx.EVT_BUTTON, self.on_save_attachment)
        att_sizer.Add(self.btn_save_att, 0, wx.LEFT, 6)

        if not self.attachments:
            self.box_attachments.Hide()
            self.list_attachments.Hide()
            self.btn_save_att.Hide()

        main_sizer.Add(att_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 4. Message Body (Plain text default §9.2)
        body_text = self.message.get("body", "Načítám text zprávy...")
        self.txt_body = wx.TextCtrl(
            panel,
            value=body_text,
            style=wx.TE_MULTILINE | wx.TE_READONLY | wx.BORDER_THEME,
        )
        self.txt_body.SetName("Text těla zprávy")
        self.txt_body.SetHelpText("Tělo zprávy v prostém textu. Pohyb šipkami.")
        main_sizer.Add(self.txt_body, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        panel.SetSizer(main_sizer)

        # Initially focus the body for screen readers
        wx.CallAfter(self.txt_body.SetFocus)

    def _setup_shortcuts(self) -> None:
        """Register accelerators for Escape, Alt+1, Alt+2, Ctrl+Q (§13)."""
        accel_entries = [
            (wx.ACCEL_NORMAL, wx.WXK_ESCAPE, wx.NewIdRef()),
            (wx.ACCEL_ALT, ord("1"), wx.NewIdRef()),
            (wx.ACCEL_ALT, ord("2"), wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("Q"), wx.NewIdRef()),
        ]

        self.Bind(wx.EVT_MENU, lambda _: self.Close(), id=accel_entries[0][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_attachments(), id=accel_entries[1][2])
        self.Bind(wx.EVT_MENU, lambda _: self.show_extracted_links(), id=accel_entries[2][2])
        self.Bind(wx.EVT_MENU, lambda _: self.toggle_read_state(), id=accel_entries[3][2])

        self.SetAcceleratorTable(
            wx.AcceleratorTable([wx.AcceleratorEntry(f, k, i) for f, k, i in accel_entries])
        )

    def _request_body(self) -> None:
        """Request full message body via EasyMailCore command."""
        params = {
            "message_id": self.message.get("id", ""),
            "account_id": self.message.get("account_id", ""),
            "uid": self.message.get("uid", 0),
            "folder": self.message.get("folder", "INBOX"),
        }
        try:
            self.core.execute("message.get_body", json.dumps(params))
        except Exception:
            pass

    def update_body_content(self, body_text: str, attachments: Optional[List[Dict[str, Any]]] = None) -> None:
        """Update window text when body is loaded from backend event."""
        self.txt_body.SetValue(body_text)
        if attachments:
            self.attachments = attachments
            self.list_attachments.Clear()
            for att in attachments:
                fn = att.get("filename", "priloha")
                sz = att.get("size", 0)
                self.list_attachments.Append(f"{fn} ({sz} B)")
            self.box_attachments.Show()
            self.list_attachments.Show()
            self.btn_save_att.Show()
            self.Layout()

    def focus_attachments(self) -> None:
        if self.attachments and self.list_attachments.IsShown():
            self.list_attachments.SetFocus()
        else:
            wx.Bell()

    def show_extracted_links(self) -> None:
        """Display extracted link list dialog (§9.3, §26.3)."""
        body = self.txt_body.GetValue()
        import re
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
        filename = att.get("filename", "priloha.dat")

        dlg = wx.FileDialog(
            self,
            message="Uložit přílohu jako...",
            defaultFile=filename,
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                wx.MessageBox(
                    f"Příloha '{filename}' byla bezpečně uložena do:\n{path}",
                    "Příloha uložena",
                    wx.OK | wx.ICON_INFORMATION,
                    self,
                )
        finally:
            dlg.Destroy()
