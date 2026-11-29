"""Message Composer window and draft management per specification sections 7.1, 7.2, 9.4, 12, 13 and 28.

Field order per specification §12:
  1. Z účtu / Odesílatel (From account)
  2. Komu (To - contact autocomplete / address validation)
  3. Kopie (Cc)
  4. Skrytá kopie (Bcc - toggled via button or Ctrl+Shift+B)
  5. Předmět (Subject)
  6. Přílohy (Attachments - Ctrl+Shift+A)
  7. Tělo zprávy (Body - plain text)
  8. Tlačítko Odeslat (Send - Ctrl+Enter) / Uložit koncept (Ctrl+S)

Mandatory rules:
  - Accessible names and roles on all controls (§11.1)
  - Missing subject prompts for confirmation without hard-blocking sending (§12)
  - Forgotten-attachment detector is advisory only (§12)
  - Contact autocomplete announces name and address (§12)
  - Autosave debounce after 30 seconds of inactivity (§12, §28)
  - Closing with unsaved changes offers Save, Discard, and Continue editing (§12)
  - Delayed send / Undo-send window (§7.2)
"""

import base64
import json
import os
import re
import threading
import uuid
from typing import Any, Dict, List, Optional
import wx

from easymail.actions.registry import ActionRegistry, get_default_registry

# Draft autosave after this much inactivity (§12, §28).
AUTOSAVE_INACTIVITY_MS = 30_000
# Default undo-send delay in seconds (§7.2, §28).
DEFAULT_SEND_DELAY_SECONDS = 5


def extract_email_address(raw_str: str) -> str:
    """Extract clean email address from string like 'Name <user@domain.tld>'."""
    if not raw_str:
        return ""
    s = raw_str.strip()
    match = re.search(r"<([^>]+)>", s)
    if match:
        candidate = match.group(1).strip()
        if candidate:
            return candidate.strip("\"'<> \t\r\n")
    # If no angle brackets, strip quotes or angle brackets and clean whitespace
    cleaned = s.strip("\"'<> \t\r\n")
    # Check if a plain email pattern is present in the token
    email_match = re.search(r"[a-zA-Z0-9_.+-]+@[a-zA-Z0-9-]+\.[a-zA-Z0-9-.]+", cleaned)
    if email_match:
        return email_match.group(0).strip()
    return cleaned


def extract_email_addresses(raw: Any) -> List[str]:
    """Split comma/semicolon-separated recipient strings and extract pure email addresses."""
    if not raw:
        return []
    items: List[str] = []
    if isinstance(raw, str):
        items = re.split(r"[,;]", raw)
    elif isinstance(raw, (list, tuple)):
        for entry in raw:
            if isinstance(entry, str):
                items.extend(re.split(r"[,;]", entry))
            else:
                items.append(str(entry))
    else:
        items = [str(raw)]

    result: List[str] = []
    for item in items:
        clean = extract_email_address(item)
        if clean and clean not in result:
            result.append(clean)
    return result


ATTACHMENT_KEYWORDS = [
    "příloh",
    "priloh",
    "přikládám",
    "prikladam",
    "v příloze",
    "v priloze",
    "attachment",
    "attached",
]


class MessageComposerWindow(wx.Frame):
    """Accessible message composer window for EasyMail."""

    def __init__(
        self,
        parent: Optional[wx.Window],
        core: Optional[Any] = None,
        registry: Optional[ActionRegistry] = None,
        accounts: Optional[List[Dict[str, Any]]] = None,
        initial_draft: Optional[Dict[str, Any]] = None,
        title: str = "Nová zpráva",
        settings: Optional[Any] = None,
    ):
        super().__init__(
            parent,
            title=title,
            size=(820, 680),
            style=wx.DEFAULT_FRAME_STYLE,
        )
        self.core = core
        self.registry = registry or get_default_registry()
        self.accounts = accounts or []
        self.draft_id: Optional[str] = None
        self.revision: int = 1
        # Settings (§27.4); without them the §28 defaults apply.
        get = (lambda k, d: settings.get(k)) if settings is not None else (lambda k, d: d)
        self.send_delay_seconds: int = int(get("composer.send_delay", DEFAULT_SEND_DELAY_SECONDS))
        self.autosave_ms: int = int(get("composer.autosave_seconds", AUTOSAVE_INACTIVITY_MS // 1000)) * 1000
        self.attachment_reminder: bool = bool(get("composer.attachment_reminder", True))
        self.signatures: Dict[str, str] = dict(get("composer.signatures", {}) or {})
        self.default_account_id: str = str(get("composer.default_account", "") or "")
        self._signature_block: Optional[str] = None
        self.is_dirty: bool = False
        self.in_reply_to: Optional[str] = None
        self.references: Optional[str] = None

        self.attachments: List[Dict[str, Any]] = []
        self.contacts_cache: List[Dict[str, Any]] = []

        self.SetName("Editor zprávy")
        self._load_contacts_for_autocomplete()
        self._init_ui()
        self._setup_shortcuts()
        self._setup_autosave_timer()

        self._select_default_account(initial_draft)
        if initial_draft:
            self._load_draft_data(initial_draft)
        if not (initial_draft and initial_draft.get("id")):
            # New message, reply or forward; a reopened draft already has its signature.
            self._insert_signature(at_end=not (initial_draft and initial_draft.get("body")))
            self.is_dirty = False

        self.Bind(wx.EVT_CLOSE, self.on_close)
        self.CentreOnParent()

    def _load_contacts_for_autocomplete(self) -> None:
        """Fetch contacts for accessible autocomplete (§12)."""
        if self.core:
            try:
                res = self.core.query("contact.list", json.dumps({}))
                self.contacts_cache = json.loads(res) if isinstance(res, str) else res
            except Exception:
                self.contacts_cache = []

    def _init_ui(self) -> None:
        self.panel = wx.Panel(self)
        self.panel.SetName("Hlavní panel editoru zprávy")
        main_sizer = wx.BoxSizer(wx.VERTICAL)

        # Form fields grid
        form_sizer = wx.FlexGridSizer(rows=6, cols=2, vgap=6, hgap=10)
        form_sizer.AddGrowableCol(1, 1)

        # 1. From account
        lbl_from = wx.StaticText(self.panel, label="Od (účet):")
        account_choices = [
            f"{a.get('display_name', '')} <{a.get('email_address', '')}>"
            if a.get("display_name")
            else a.get("email_address", "")
            for a in self.accounts
        ]
        if not account_choices:
            account_choices = ["Výchozí účet"]

        self.choice_account = wx.Choice(self.panel, choices=account_choices)
        self.choice_account.SetSelection(0)
        self.choice_account.SetName("Účet odesílatele")
        self.choice_account.SetHelpText("Vyberte poštovní účet, ze kterého bude zpráva odeslána.")
        form_sizer.Add(lbl_from, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.choice_account, 1, wx.EXPAND)

        # 2. To recipient with accessible autocomplete
        lbl_to = wx.StaticText(self.panel, label="Komu (*):")
        self.txt_to = wx.TextCtrl(self.panel)
        self.txt_to.SetName("Příjemce komu")
        self.txt_to.SetHelpText("Zadejte e-mailové adresy příjemců oddělené čárkou. Při psaní nabízí kontakty z adresáře.")
        self.txt_to.Bind(wx.EVT_TEXT, self._on_to_text_changed)
        form_sizer.Add(lbl_to, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_to, 1, wx.EXPAND)

        # 3. Cc recipient
        lbl_cc = wx.StaticText(self.panel, label="Kopie (Cc):")
        self.txt_cc = wx.TextCtrl(self.panel)
        self.txt_cc.SetName("Příjemci v kopii")
        self.txt_cc.SetHelpText("Zadejte adresy příjemců v kopii oddělené čárkou.")
        self.txt_cc.Bind(wx.EVT_TEXT, self._on_field_changed)
        form_sizer.Add(lbl_cc, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_cc, 1, wx.EXPAND)

        # 4. Bcc recipient (hidden by default)
        self.lbl_bcc = wx.StaticText(self.panel, label="Skrytá (Bcc):")
        self.txt_bcc = wx.TextCtrl(self.panel)
        self.txt_bcc.SetName("Příjemci ve skryté kopii")
        self.txt_bcc.SetHelpText("Zadejte adresy skrytých příjemců oddělené čárkou.")
        self.txt_bcc.Bind(wx.EVT_TEXT, self._on_field_changed)

        self.lbl_bcc.Hide()
        self.txt_bcc.Hide()
        form_sizer.Add(self.lbl_bcc, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_bcc, 1, wx.EXPAND)

        # 5. Subject
        lbl_subject = wx.StaticText(self.panel, label="Předmět:")
        self.txt_subject = wx.TextCtrl(self.panel)
        self.txt_subject.SetName("Předmět zprávy")
        self.txt_subject.SetHelpText("Předmět e-mailové zprávy.")
        self.txt_subject.Bind(wx.EVT_TEXT, self._on_field_changed)
        form_sizer.Add(lbl_subject, 0, wx.ALIGN_CENTER_VERTICAL)
        form_sizer.Add(self.txt_subject, 1, wx.EXPAND)

        main_sizer.Add(form_sizer, 0, wx.EXPAND | wx.ALL, 10)

        # Toolbar / controls row: Bcc toggle & Attachments
        tools_sizer = wx.BoxSizer(wx.HORIZONTAL)

        self.btn_toggle_bcc = wx.Button(self.panel, label="Zobrazit Bcc [Ctrl+Shift+B]")
        self.btn_toggle_bcc.SetName("Přepnout zobrazení pole Skrytá kopie")
        self.btn_toggle_bcc.Bind(wx.EVT_BUTTON, lambda _: self.toggle_bcc())
        tools_sizer.Add(self.btn_toggle_bcc, 0, wx.RIGHT, 6)

        self.btn_attach = wx.Button(self.panel, label="Připojit soubor... [Ctrl+Shift+A]")
        self.btn_attach.SetName("Připojit přílohu k rozepsané zprávě")
        self.btn_attach.Bind(wx.EVT_BUTTON, self.on_attach_file)
        tools_sizer.Add(self.btn_attach, 0, wx.RIGHT, 6)

        self.btn_remove_attach = wx.Button(self.panel, label="Odebrat vybranou přílohu")
        self.btn_remove_attach.SetName("Odebrat vybranou přílohu")
        self.btn_remove_attach.Bind(wx.EVT_BUTTON, self.on_remove_attachment)
        self.btn_remove_attach.Disable()
        tools_sizer.Add(self.btn_remove_attach, 0, wx.RIGHT, 6)

        main_sizer.Add(tools_sizer, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # Attachments List (Alt+1)
        self.box_attachments = wx.StaticBox(self.panel, label="Připojené soubory (0)")
        self.box_attachments.SetName("Seznam připojených souborů")
        att_box_sizer = wx.StaticBoxSizer(self.box_attachments, wx.HORIZONTAL)

        self.list_attachments = wx.ListBox(self.box_attachments, style=wx.LB_SINGLE)
        self.list_attachments.SetName("Připojené přílohy zprávy")
        self.list_attachments.Bind(wx.EVT_LISTBOX, self._on_attachment_selected)
        att_box_sizer.Add(self.list_attachments, 1, wx.EXPAND)

        self.box_attachments.Hide()
        self.list_attachments.Hide()
        self.btn_remove_attach.Hide()
        main_sizer.Add(att_box_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # 6. Message Body
        lbl_body = wx.StaticText(self.panel, label="Text zprávy (prostý text):")
        lbl_body.SetName("Návěští textu zprávy")
        main_sizer.Add(lbl_body, 0, wx.LEFT | wx.RIGHT, 10)

        self.txt_body = wx.TextCtrl(
            self.panel,
            style=wx.TE_MULTILINE | wx.BORDER_THEME,
        )
        self.txt_body.SetName("Text těla zprávy")
        self.txt_body.SetHelpText("Zde napište text zprávy. Bude odeslán jako bezpečný prostý text.")
        self.txt_body.Bind(wx.EVT_TEXT, self._on_field_changed)
        main_sizer.Add(self.txt_body, 1, wx.EXPAND | wx.ALL, 10)

        # Status row
        status_sizer = wx.BoxSizer(wx.HORIZONTAL)
        self.lbl_status = wx.StaticText(self.panel, label="Koncept připraven.")
        self.lbl_status.SetName("Stav editoru zprávy")
        status_sizer.Add(self.lbl_status, 1, wx.ALIGN_CENTER_VERTICAL | wx.LEFT, 10)

        # Action Buttons
        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)

        self.btn_save_draft = wx.Button(self.panel, label="Uložit koncept [Ctrl+S]")
        self.btn_save_draft.SetName("Uložit koncept rozepsané zprávy")
        self.btn_save_draft.Bind(wx.EVT_BUTTON, lambda _: self.save_draft(manual=True))
        btn_sizer.Add(self.btn_save_draft, 0, wx.RIGHT, 6)

        self.btn_send = wx.Button(self.panel, wx.ID_OK, label="Odeslat [Ctrl+Enter]")
        self.btn_send.SetName("Odeslat e-mailovou zprávu")
        self.btn_send.SetDefault()
        self.btn_send.Bind(wx.EVT_BUTTON, self.on_send)
        btn_sizer.Add(self.btn_send, 0, wx.RIGHT, 6)

        self.btn_cancel = wx.Button(self.panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_cancel.SetName("Zavřít editor zprávy")
        self.btn_cancel.Bind(wx.EVT_BUTTON, lambda _: self.Close())
        btn_sizer.Add(self.btn_cancel, 0)

        status_sizer.Add(btn_sizer, 0, wx.RIGHT, 10)
        main_sizer.Add(status_sizer, 0, wx.EXPAND | wx.BOTTOM, 10)

        self.panel.SetSizer(main_sizer)

        frame_sizer = wx.BoxSizer(wx.VERTICAL)
        frame_sizer.Add(self.panel, 1, wx.EXPAND)
        self.SetSizer(frame_sizer)

        # Initial focus
        wx.CallAfter(self.txt_to.SetFocus)

    def _setup_shortcuts(self) -> None:
        """Register keyboard shortcuts per section 13."""
        accel_entries = [
            (wx.ACCEL_CTRL, wx.WXK_RETURN, wx.NewIdRef()),
            (wx.ACCEL_CTRL, ord("S"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("A"), wx.NewIdRef()),
            (wx.ACCEL_CTRL | wx.ACCEL_SHIFT, ord("B"), wx.NewIdRef()),
            (wx.ACCEL_ALT, ord("1"), wx.NewIdRef()),
            (wx.ACCEL_NORMAL, wx.WXK_ESCAPE, wx.NewIdRef()),
        ]

        self.Bind(wx.EVT_MENU, lambda _: self.on_send(None), id=accel_entries[0][2])
        self.Bind(wx.EVT_MENU, lambda _: self.save_draft(manual=True), id=accel_entries[1][2])
        self.Bind(wx.EVT_MENU, lambda _: self.on_attach_file(None), id=accel_entries[2][2])
        self.Bind(wx.EVT_MENU, lambda _: self.toggle_bcc(), id=accel_entries[3][2])
        self.Bind(wx.EVT_MENU, lambda _: self.focus_attachments(), id=accel_entries[4][2])
        self.Bind(wx.EVT_MENU, lambda _: self.Close(), id=accel_entries[5][2])

        self.SetAcceleratorTable(
            wx.AcceleratorTable([wx.AcceleratorEntry(f, k, i) for f, k, i in accel_entries])
        )

    def _setup_autosave_timer(self) -> None:
        """Autosave after 30 seconds of inactivity (§12, §28).

        One-shot timer restarted by every edit (debounce), so an idle editor
        does not save repeatedly and typing never saves mid-word.
        """
        self.autosave_timer = wx.Timer(self)
        self.Bind(wx.EVT_TIMER, self._on_autosave_timer, self.autosave_timer)
        # wx.Timer keeps a raw pointer to its owner: one firing after the window
        # is destroyed (not only closed) crashes the process on GTK.
        self.Bind(wx.EVT_WINDOW_DESTROY, self._on_destroy_stop_autosave)

    def _on_destroy_stop_autosave(self, event: wx.WindowDestroyEvent) -> None:
        if not self or event.GetEventObject() is self:  # GTK: `self` already counts as deleted
            self.autosave_timer.Stop()
        event.Skip()

    def _mark_dirty(self) -> None:
        self.is_dirty = True
        if hasattr(self, "autosave_timer"):
            self.autosave_timer.StartOnce(self.autosave_ms)

    def _on_to_text_changed(self, event: wx.CommandEvent) -> None:
        self._mark_dirty()
        val = self.txt_to.GetValue().strip()
        last_token = val.split(",")[-1].strip().lower()

        if len(last_token) >= 2 and self.contacts_cache:
            for c in self.contacts_cache:
                name = c.get("display_name", "")
                email = c.get("email_address", "")
                if last_token in name.lower() or last_token in email.lower():
                    # Announce suggestion clearly to assistive technology (§12)
                    self.lbl_status.SetLabel(f"Doporučený kontakt: {name} <{email}>")
                    break

        event.Skip()

    def _on_field_changed(self, event: wx.CommandEvent) -> None:
        self._mark_dirty()
        event.Skip()

    def _on_autosave_timer(self, _event: wx.TimerEvent) -> None:
        if self.is_dirty:
            self.save_draft(manual=False)

    def add_recipient(self, address: str) -> None:
        """Add recipient cleanly to the To field."""
        clean = extract_email_address(address)
        if not clean:
            return
        current = self.txt_to.GetValue().strip()
        existing = extract_email_addresses(current)
        if clean not in existing:
            if current:
                self.txt_to.SetValue(f"{current}, {clean}")
            else:
                self.txt_to.SetValue(clean)
            self.is_dirty = True
        self.txt_to.SetFocus()

    def toggle_bcc(self) -> None:
        is_shown = self.txt_bcc.IsShown()
        if is_shown:
            self.lbl_bcc.Hide()
            self.txt_bcc.Hide()
            self.btn_toggle_bcc.SetLabel("Zobrazit Bcc [Ctrl+Shift+B]")
            self.lbl_status.SetLabel("Pole Skrytá kopie skryto.")
        else:
            self.lbl_bcc.Show()
            self.txt_bcc.Show()
            self.btn_toggle_bcc.SetLabel("Skrýt Bcc [Ctrl+Shift+B]")
            self.lbl_status.SetLabel("Pole Skrytá kopie zobrazeno.")
            self.txt_bcc.SetFocus()

        self.panel.Layout()
        self.Layout()

    def focus_attachments(self) -> None:
        if self.attachments and self.list_attachments.IsShown():
            self.list_attachments.SetFocus()
        else:
            self.lbl_status.SetLabel("Ve zprávě nejsou žádné připojené soubory.")
            wx.Bell()

    def on_attach_file(self, _event: Optional[wx.CommandEvent]) -> None:
        dlg = wx.FileDialog(
            self,
            message="Vyberte soubor k připojení",
            style=wx.FD_OPEN | wx.FD_FILE_MUST_EXIST,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                filename = os.path.basename(path)
                size = os.path.getsize(path)

                if size > 25 * 1024 * 1024:
                    confirm = wx.MessageBox(
                        f"Příloha '{filename}' má velikost {size // (1024 * 1024)} MB. "
                        "Mnoho poštovních serverů odmítá zprávy větší než 25 MB.\n\n"
                        "Přejete si soubor přesto připojit?",
                        "Velká příloha",
                        wx.YES_NO | wx.ICON_WARNING,
                        self,
                    )
                    if confirm != wx.YES:
                        return

                with open(path, "rb") as f:
                    data_b64 = base64.b64encode(f.read()).decode("ascii")

                att_item = {
                    "id": f"att-{len(self.attachments) + 1}",
                    "filename": filename,
                    "file_path": path,
                    "content_type": "application/octet-stream",
                    "size": size,
                    "data_base64": data_b64,
                }
                self.attachments.append(att_item)
                self.is_dirty = True
                self._refresh_attachments_ui()
                self.lbl_status.SetLabel(f"Příloha '{filename}' byla připojena.")
        finally:
            dlg.Destroy()

    def on_remove_attachment(self, _event: wx.CommandEvent) -> None:
        sel = self.list_attachments.GetSelection()
        if sel != wx.NOT_FOUND and 0 <= sel < len(self.attachments):
            removed = self.attachments.pop(sel)
            self.is_dirty = True
            self._refresh_attachments_ui()
            self.lbl_status.SetLabel(f"Příloha '{removed.get('filename')}' byla odebrána.")

    def _on_attachment_selected(self, _event: wx.CommandEvent) -> None:
        sel = self.list_attachments.GetSelection()
        self.btn_remove_attach.Enable(sel != wx.NOT_FOUND)

    def _refresh_attachments_ui(self) -> None:
        self.list_attachments.Clear()
        count = len(self.attachments)
        for att in self.attachments:
            fn = att.get("filename", "soubor")
            sz = att.get("size", 0)
            self.list_attachments.Append(f"{fn} ({sz} B)")

        if count > 0:
            self.box_attachments.SetLabel(f"Připojené soubory ({count}) [Alt+1]")
            self.box_attachments.Show()
            self.list_attachments.Show()
            self.btn_remove_attach.Show()
            self.btn_remove_attach.Disable()
        else:
            self.box_attachments.Hide()
            self.list_attachments.Hide()
            self.btn_remove_attach.Hide()

        self.panel.Layout()
        self.Layout()

    def _load_draft_data(self, draft: Dict[str, Any]) -> None:
        self.draft_id = draft.get("id")
        self.revision = draft.get("revision", 1)

        to_list = draft.get("to", [])
        cc_list = draft.get("cc", [])
        bcc_list = draft.get("bcc", [])

        self.txt_to.SetValue(", ".join(to_list) if isinstance(to_list, list) else str(to_list))
        self.txt_cc.SetValue(", ".join(cc_list) if isinstance(cc_list, list) else str(cc_list))

        if bcc_list:
            self.txt_bcc.SetValue(", ".join(bcc_list) if isinstance(bcc_list, list) else str(bcc_list))
            self.lbl_bcc.Show()
            self.txt_bcc.Show()
            self.btn_toggle_bcc.SetLabel("Skrýt Bcc [Ctrl+Shift+B]")

        self.txt_subject.SetValue(draft.get("subject", ""))
        self.txt_body.SetValue(draft.get("body", ""))

        self.in_reply_to = draft.get("in_reply_to")
        self.references = draft.get("references")

        raw_attachments = draft.get("attachments", [])
        if raw_attachments:
            self.attachments = list(raw_attachments)
            self._refresh_attachments_ui()

        self.is_dirty = False
        if self.autosave_timer.IsRunning():
            self.autosave_timer.Stop()
        self.lbl_status.SetLabel("Koncept načten.")

    # --- signatures (§12) --------------------------------------------------------

    def _select_default_account(self, draft: Optional[Dict[str, Any]]) -> None:
        wanted = str((draft or {}).get("account_id") or self.default_account_id or "")
        for i, a in enumerate(self.accounts):
            if str(a.get("id")) == wanted:
                self.choice_account.SetSelection(i)
                break
        self.choice_account.Bind(wx.EVT_CHOICE, self._on_account_changed)

    def signature_block(self) -> Optional[str]:
        acct = self.get_selected_account()
        text = self.signatures.get(str(acct.get("id"))) if acct else None
        return f"-- \n{text.strip()}" if text and text.strip() else None

    def _insert_signature(self, at_end: bool) -> None:
        """New message: signature at the end; reply/forward: above the quoted text."""
        block = self.signature_block()
        self._signature_block = block
        if not block:
            return
        body = self.txt_body.GetValue()
        if at_end:
            self.txt_body.ChangeValue((body.rstrip("\n") + "\n\n" if body.strip() else "\n\n") + block)
            self.txt_body.SetInsertionPoint(0)
        else:
            self.txt_body.ChangeValue("\n\n" + block + "\n" + body.lstrip("\n"))
            self.txt_body.SetInsertionPoint(0)

    def _on_account_changed(self, event: wx.CommandEvent) -> None:
        """Switching accounts swaps the signature; it is never duplicated (§12)."""
        new_block = self.signature_block()
        body = self.txt_body.GetValue()
        old = self._signature_block
        if old and old in body:
            body = body.replace(old, new_block or "", 1)
            if not new_block:
                body = body.rstrip() + "\n"
            self.txt_body.ChangeValue(body)
            self._signature_block = new_block
        elif not old and new_block:
            self.txt_body.ChangeValue(body.rstrip("\n") + "\n\n" + new_block)
            self._signature_block = new_block
        # An edited signature is left alone rather than duplicated.
        self._mark_dirty()
        event.Skip()

    def get_selected_account(self) -> Optional[Dict[str, Any]]:
        idx = self.choice_account.GetSelection()
        if 0 <= idx < len(self.accounts):
            return self.accounts[idx]
        return None

    def _report_draft_not_saved(self, message: str, manual: bool) -> bool:
        self.lbl_status.SetLabel(message)
        if manual:
            wx.MessageBox(message, "Chyba uložení", wx.OK | wx.ICON_ERROR, self)
        return False

    def save_draft(self, manual: bool = False) -> bool:
        """Store the draft in the encrypted database; return whether it was saved.

        The draft id is fixed on the first save, so later manual saves and
        autosaves update that draft instead of creating copies (§12).
        """
        if not self.core:
            return self._report_draft_not_saved("Koncept nelze uložit: jádro aplikace neběží.", manual)
        acct = self.get_selected_account()
        if not acct or not acct.get("id"):
            return self._report_draft_not_saved("Koncept nelze uložit: nejdříve přidejte e-mailový účet.", manual)
        acct_id = acct["id"]
        if not self.draft_id:
            self.draft_id = str(uuid.uuid4())

        to_addrs = extract_email_addresses(self.txt_to.GetValue())
        cc_addrs = extract_email_addresses(self.txt_cc.GetValue())
        bcc_addrs = extract_email_addresses(self.txt_bcc.GetValue())
        subj = self.txt_subject.GetValue().strip()
        body = self.txt_body.GetValue()

        params = {
            "draft_id": self.draft_id,
            "account_id": acct_id,
            "to": to_addrs,
            "cc": cc_addrs,
            "bcc": bcc_addrs,
            "subject": subj,
            "body": body,
            "attachments": self.attachments,
            "in_reply_to": self.in_reply_to,
            "references": self.references,
        }

        try:
            # The backend writes the draft to the encrypted database before
            # returning, so success here means it is stored on disk.
            self.core.execute("composer.save_draft", json.dumps(params))
        except Exception as e:
            return self._report_draft_not_saved(f"Chyba při ukládání konceptu: {e}", manual)

        self.is_dirty = False
        if self.autosave_timer.IsRunning():
            self.autosave_timer.Stop()
        msg = "Koncept byl uložen." if manual else "Koncept byl automaticky uložen."
        self.lbl_status.SetLabel(msg)
        if manual:
            wx.MessageBox(msg, "Uložení konceptu", wx.OK | wx.ICON_INFORMATION, self)
        return True

    def on_send(self, _event: Optional[wx.CommandEvent]) -> None:
        to_raw = self.txt_to.GetValue().strip()
        if not to_raw:
            self.lbl_status.SetLabel("Chyba: Zadejte alespoň jednoho příjemce.")
            self.txt_to.SetFocus()
            wx.Bell()
            return

        to_addrs = extract_email_addresses(to_raw)
        if not to_addrs:
            self.lbl_status.SetLabel("Chyba: Zadejte alespoň jednu platnou e-mailovou adresu příjemce.")
            self.txt_to.SetFocus()
            wx.Bell()
            return
        cc_addrs = extract_email_addresses(self.txt_cc.GetValue())
        bcc_addrs = extract_email_addresses(self.txt_bcc.GetValue())

        # Clean recipient inputs before sending so they only contain pure addresses
        self.txt_to.ChangeValue(", ".join(to_addrs))
        if cc_addrs:
            self.txt_cc.ChangeValue(", ".join(cc_addrs))
        if bcc_addrs:
            self.txt_bcc.ChangeValue(", ".join(bcc_addrs))
        subject = self.txt_subject.GetValue().strip()
        body = self.txt_body.GetValue()

        if not subject:
            confirm = wx.MessageBox(
                "Tato zpráva nemá vyplněný předmět.\n\nPřejete si ji přesto odeslat?",
                "Chybí předmět zprávy",
                wx.YES_NO | wx.ICON_QUESTION,
                self,
            )
            if confirm != wx.YES:
                self.txt_subject.SetFocus()
                return

        if not self.attachments and self.attachment_reminder:
            body_lower = body.lower()
            subject_lower = subject.lower()
            combined = f"{subject_lower} {body_lower}"
            if any(kw in combined for kw in ATTACHMENT_KEYWORDS):
                confirm_att = wx.MessageBox(
                    "V textu zprávy zmiňujete přílohu, ale žádný soubor nebyl připojen.\n\n"
                    "Přejete si zprávu odeslat bez přílohy?",
                    "Upozornění na zapomenutou přílohu",
                    wx.YES_NO | wx.ICON_WARNING,
                    self,
                )
                if confirm_att != wx.YES:
                    self.on_attach_file(None)
                    return

        # The draft is stored first: it is the user's copy until the server
        # confirms the message (it is removed only when the message is SENT),
        # so a cancelled, failed or ambiguous send never loses the text.
        if not self.save_draft(manual=False):
            wx.MessageBox(
                f"Zprávu nelze zařadit k odeslání.\n{self.lbl_status.GetLabel()}",
                "Zpráva nebyla odeslána",
                wx.OK | wx.ICON_ERROR,
                self,
            )
            return

        acct = self.get_selected_account() or {}
        enqueue_params = {
            "account_id": acct.get("id"),
            "draft_id": self.draft_id,
            "to": to_addrs,
            "cc": cc_addrs,
            "bcc": bcc_addrs,
            "subject": subject,
            "body": body,
            "in_reply_to": self.in_reply_to,
            "references": self.references,
            "attachments": self.attachments,
            "send_delay_seconds": self.send_delay_seconds,
        }

        self.btn_send.Disable()
        self.lbl_status.SetLabel("Ukládám zprávu do fronty k odeslání…")

        def _enqueue_worker() -> None:
            # Reads attachments and writes the encrypted database: off the GUI thread.
            try:
                result = json.loads(self.core.enqueue_outbox(json.dumps(enqueue_params)))
            except Exception as ex:
                wx.CallAfter(self._on_send_error, str(ex))
                return
            wx.CallAfter(self._on_enqueued, result, subject)

        threading.Thread(target=_enqueue_worker, daemon=True).start()

    def _on_enqueued(self, result: Dict[str, Any], subject: str) -> None:
        """The message is safely in the outbox; hand over to the main window."""
        self.is_dirty = False
        if self.autosave_timer.IsRunning():
            self.autosave_timer.Stop()
        parent = self.GetParent()
        if parent is not None and hasattr(parent, "on_message_enqueued"):
            parent.on_message_enqueued(
                str(result.get("outbox_id") or ""),
                subject,
                int(result.get("send_delay_seconds") or 0),
            )
        self.Destroy()

    def _on_send_error(self, err_msg: str) -> None:
        self.btn_send.Enable()
        self.lbl_status.SetLabel(f"Zpráva nebyla zařazena k odeslání: {err_msg}")
        wx.MessageBox(
            "Zprávu se nepodařilo zařadit k odeslání; nic nebylo odesláno.\n"
            f"Koncept zůstává uložen.\n\n{err_msg}",
            "Zpráva nebyla odeslána",
            wx.OK | wx.ICON_ERROR,
            self,
        )

    def on_close(self, event: wx.CloseEvent) -> None:
        if self.is_dirty:
            dlg = wx.MessageDialog(
                self,
                "Zpráva obsahuje neuložené změny.\nPřejete si rozpracovaný koncept uložit?",
                "Neuložený koncept",
                wx.YES_NO | wx.CANCEL | wx.ICON_QUESTION,
            )
            dlg.SetYesNoCancelLabels("Uložit", "Zahodit", "Pokračovat v úpravách")
            res = dlg.ShowModal()
            dlg.Destroy()

            if res == wx.ID_YES:
                if not self.save_draft(manual=True):
                    # Keep the editor open rather than lose the text (§12).
                    event.Veto()
                    return
            elif res == wx.ID_CANCEL:
                event.Veto()
                return

        if hasattr(self, "autosave_timer") and self.autosave_timer.IsRunning():
            self.autosave_timer.Stop()

        event.Skip()
