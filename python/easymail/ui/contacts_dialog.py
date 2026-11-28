"""Contacts / Address Book manager dialog per specification sections 4.1, 15, and 26.5.

Accessible list of contacts, search filter, add contact, edit, favorite toggle, and delete.
"""

import json
import uuid
from typing import Any, Dict, List, Optional
import wx

from easymail.ui.a11y_controls import report_list_class

from easymail.ui.composer_window import extract_email_address


class ContactsDialog(wx.Dialog):
    """Accessible Contacts / Address Book dialog."""

    def __init__(self, parent: wx.Window, core: Optional[Any] = None):
        super().__init__(
            parent,
            title="Kontakty a adresář",
            size=(750, 520),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.core = core
        self.contacts: List[Dict[str, Any]] = []

        self.SetName("Správce kontaktů")
        self._init_ui()
        self._load_contacts()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        # Search / Filter
        filter_sizer = wx.BoxSizer(wx.HORIZONTAL)
        lbl_filter = wx.StaticText(panel, label="Hledat kontakt:")
        self.txt_filter = wx.TextCtrl(panel)
        self.txt_filter.SetName("Pole pro vyhledání v kontaktech")
        self.txt_filter.SetHelpText("Zadejte jméno nebo e-mail pro rychlé filtrování.")
        self.txt_filter.Bind(wx.EVT_TEXT, self.on_filter_changed)

        filter_sizer.Add(lbl_filter, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, 6)
        filter_sizer.Add(self.txt_filter, 1, wx.EXPAND)
        sizer.Add(filter_sizer, 0, wx.EXPAND | wx.ALL, 10)

        # Contacts list
        self.list_ctrl = report_list_class()(
            panel,
            style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME,
        )
        self.list_ctrl.SetName("Seznam kontaktů")
        self.list_ctrl.InsertColumn(0, "Jméno", width=220)
        self.list_ctrl.InsertColumn(1, "E-mail", width=260)
        self.list_ctrl.InsertColumn(2, "Oblíbený", width=80)
        self.list_ctrl.InsertColumn(3, "Zdroj", width=100)
        self.list_ctrl.Bind(wx.EVT_LIST_ITEM_SELECTED, self.on_selection_changed)
        sizer.Add(self.list_ctrl, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # Action Buttons
        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)

        self.btn_add = wx.Button(panel, label="Přidat kontakt...")
        self.btn_add.SetName("Přidat nový kontakt")
        self.btn_add.Bind(wx.EVT_BUTTON, self.on_add_contact)
        btn_sizer.Add(self.btn_add, 0, wx.RIGHT, 6)

        self.btn_delete = wx.Button(panel, label="Smazat kontakt")
        self.btn_delete.SetName("Smazat vybraný kontakt")
        self.btn_delete.Bind(wx.EVT_BUTTON, self.on_delete_contact)
        self.btn_delete.Disable()
        btn_sizer.Add(self.btn_delete, 0, wx.RIGHT, 6)

        self.btn_toggle_fav = wx.Button(panel, label="Označit jako oblíbený")
        self.btn_toggle_fav.SetName("Přepnout stav oblíbeného kontaktu")
        self.btn_toggle_fav.Bind(wx.EVT_BUTTON, self.on_toggle_favorite)
        self.btn_toggle_fav.Disable()
        btn_sizer.Add(self.btn_toggle_fav, 0, wx.RIGHT, 6)

        self.btn_compose_to = wx.Button(panel, label="Vložit do zprávy...")
        self.btn_compose_to.SetName("Vložit vybraný kontakt do rozepsané zprávy nebo vytvořit novou zprávu")
        self.btn_compose_to.Bind(wx.EVT_BUTTON, self.on_compose_to_contact)
        self.btn_compose_to.Disable()
        btn_sizer.Add(self.btn_compose_to, 0, wx.RIGHT, 10)

        btn_sizer.AddStretchSpacer(1)

        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít správce kontaktů")
        btn_sizer.Add(self.btn_close, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        panel.SetSizer(sizer)

    def _load_contacts(self) -> None:
        """Load contacts from the encrypted address book."""
        self.contacts = []
        if self.core:
            try:
                res = self.core.query("contact.list", json.dumps({}))
                self.contacts = json.loads(res) if isinstance(res, str) else res
            except Exception:
                pass
        self._populate_list(self.contacts)

    def _populate_list(self, items: List[Dict[str, Any]]) -> None:
        self.list_ctrl.DeleteAllItems()
        for idx, c in enumerate(items):
            index = self.list_ctrl.InsertItem(idx, c.get("display_name", ""))
            self.list_ctrl.SetItem(index, 1, c.get("email_address", ""))
            self.list_ctrl.SetItem(index, 2, "Ano" if c.get("is_favorite") else "Ne")
            self.list_ctrl.SetItem(index, 3, c.get("source", "ruční"))

        if items:
            self.list_ctrl.Select(0)
            self.list_ctrl.Focus(0)

    def on_filter_changed(self, _event: wx.CommandEvent) -> None:
        term = self.txt_filter.GetValue().lower().strip()
        if not term:
            self._populate_list(self.contacts)
            return

        filtered = [
            c for c in self.contacts
            if term in c.get("display_name", "").lower()
            or term in c.get("email_address", "").lower()
        ]
        self._populate_list(filtered)

    def on_selection_changed(self, _event: wx.ListEvent) -> None:
        idx = self.list_ctrl.GetFirstSelected()
        has_sel = (idx != wx.NOT_FOUND)
        self.btn_delete.Enable(has_sel)
        self.btn_toggle_fav.Enable(has_sel)
        if hasattr(self, "btn_compose_to"):
            self.btn_compose_to.Enable(has_sel)

    def on_compose_to_contact(self, _event: wx.CommandEvent) -> None:
        idx = self.list_ctrl.GetFirstSelected()
        if idx == wx.NOT_FOUND or idx >= len(self.contacts):
            return

        contact = self.contacts[idx]
        email_addr = contact.get("email_address", "").strip()
        if not email_addr:
            return

        parent = self.GetParent()
        # If open composers exist in main window, insert into the active one
        if hasattr(parent, "open_composers") and parent.open_composers:
            active_composer = parent.open_composers[-1]
            if hasattr(active_composer, "add_recipient"):
                active_composer.add_recipient(email_addr)
                wx.MessageBox(
                    f"Adresa {email_addr} byla vložena do otevřené zprávy.",
                    "Kontakt vložen",
                    wx.OK | wx.ICON_INFORMATION,
                    self,
                )
                self.Close()
                return

        # Otherwise open new composer addressed to this contact
        if hasattr(parent, "open_new_composer"):
            parent.open_new_composer(initial_draft={"to": [email_addr]})
            self.Close()

    def on_add_contact(self, _event: wx.CommandEvent) -> None:
        dlg = wx.TextEntryDialog(self, "Zadejte e-mailovou adresu nového kontaktu:", "Nový kontakt")
        dlg.SetName("Dialog zadání e-mailové adresy")
        try:
            if dlg.ShowModal() == wx.ID_OK:
                raw_input = dlg.GetValue().strip()
                email = extract_email_address(raw_input)
                if not email or "@" not in email:
                    wx.MessageBox("Zadejte platnou e-mailovou adresu.", "Neplatná adresa", wx.OK | wx.ICON_WARNING, self)
                    return

                name_dlg = wx.TextEntryDialog(self, "Zadejte jméno kontaktu (nepovinné):", "Jméno kontaktu", value=email)
                try:
                    name = name_dlg.GetValue().strip() if name_dlg.ShowModal() == wx.ID_OK else email
                finally:
                    name_dlg.Destroy()

                new_contact = {
                    "id": str(uuid.uuid4()),
                    "email_address": email,
                    "display_name": name or email,
                    "is_favorite": False,
                    "source": "manual",
                }

                if not self._store("contact.create", new_contact, "Kontakt se nepodařilo uložit."):
                    return
                self._load_contacts()
        finally:
            dlg.Destroy()

    def on_delete_contact(self, _event: wx.CommandEvent) -> None:
        idx = self.list_ctrl.GetFirstSelected()
        if idx == wx.NOT_FOUND or idx >= len(self.contacts):
            return

        contact = self.contacts[idx]
        confirm = wx.MessageBox(
            f"Opravdu si přejete smazat kontakt {contact.get('display_name')} ({contact.get('email_address')})?",
            "Smazat kontakt",
            wx.YES_NO | wx.ICON_QUESTION,
            self,
        )
        if confirm == wx.YES and self._store("contact.delete", {"id": contact.get("id")}, "Kontakt se nepodařilo smazat."):
            self._load_contacts()

    def on_toggle_favorite(self, _event: wx.CommandEvent) -> None:
        idx = self.list_ctrl.GetFirstSelected()
        if idx != wx.NOT_FOUND and idx < len(self.contacts):
            c = dict(self.contacts[idx])
            c["is_favorite"] = not c.get("is_favorite", False)
            if self._store("contact.create", c, "Změnu oblíbeného kontaktu se nepodařilo uložit."):
                self._load_contacts()
                for i, item in enumerate(self.contacts):
                    if item.get("email_address") == c.get("email_address"):
                        self.list_ctrl.Select(i)
                        self.list_ctrl.Focus(i)

    def _store(self, command: str, params: Dict[str, Any], failure: str) -> bool:
        """Write to the encrypted address book; the list changes only after it succeeded."""
        if not self.core:
            wx.MessageBox("Adresář není dostupný: jádro aplikace neběží.", "Kontakty", wx.OK | wx.ICON_ERROR, self)
            return False
        try:
            self.core.execute(command, json.dumps(params))
            return True
        except Exception as e:
            wx.MessageBox(f"{failure}\n{getattr(e, 'code', '')} {getattr(e, 'message_key', e)}", "Kontakty",
                          wx.OK | wx.ICON_ERROR, self)
            return False
