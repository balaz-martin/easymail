"""Contacts / address book dialog per specification sections 4.1, 15 and 26.5.

The encrypted database is the only contact store: every change is written
through the core first and the list is reloaded from it afterwards, so the
dialog never shows a contact that was not saved (or hides one that was not
deleted). Failures are reported to the user, never swallowed.
"""

import json
import uuid
from typing import Any, Callable, Dict, List, Optional

import wx

from easymail.ui.a11y_controls import report_list_class
from easymail.ui.composer_window import extract_email_address

#: Columns of the contacts list: (key, header, width).
COLUMNS = (
    ("display_name", "Jméno", 200),
    ("email_address", "E-mail", 240),
    ("user_notes", "Poznámka", 180),
    ("is_favorite", "Oblíbený", 80),
)


def contact_note(contact: Dict[str, Any]) -> str:
    """The user's note; the core reports it as ``user_notes``."""
    return str(contact.get("user_notes") or contact.get("notes") or "")


def contact_cell(contact: Dict[str, Any], key: str) -> str:
    if key == "is_favorite":
        return "Ano" if contact.get("is_favorite") else "Ne"
    if key == "user_notes":
        return contact_note(contact)
    return str(contact.get(key) or "")


def matches_filter(contact: Dict[str, Any], term: str) -> bool:
    term = term.strip().lower()
    if not term:
        return True
    return any(term in contact_cell(contact, key).lower() for key in ("display_name", "email_address", "user_notes"))


class ContactEditDialog(wx.Dialog):
    """Create or edit one contact: name, e-mail address and note in one form."""

    def __init__(self, parent: Optional[wx.Window], contact: Optional[Dict[str, Any]] = None):
        editing = bool(contact)
        super().__init__(parent, title="Upravit kontakt" if editing else "Nový kontakt", size=(480, 240))
        self.SetName("Úprava kontaktu" if editing else "Nový kontakt")
        contact = contact or {}
        self.result: Optional[Dict[str, str]] = None

        panel = wx.Panel(self)
        grid = wx.FlexGridSizer(cols=2, vgap=6, hgap=10)
        grid.AddGrowableCol(1, 1)

        def add(label: str, value: str) -> wx.TextCtrl:
            grid.Add(wx.StaticText(panel, label=label), 0, wx.ALIGN_CENTER_VERTICAL)
            ctrl = wx.TextCtrl(panel, value=value)
            ctrl.SetName(label.rstrip(":"))
            grid.Add(ctrl, 1, wx.EXPAND)
            return ctrl

        self.txt_name = add("Jméno:", str(contact.get("display_name") or ""))
        self.txt_email = add("E-mailová adresa:", str(contact.get("email_address") or ""))
        self.txt_note = add("Poznámka:", contact_note(contact))

        sizer = wx.BoxSizer(wx.VERTICAL)
        sizer.Add(grid, 1, wx.EXPAND | wx.ALL, 10)
        buttons = wx.StdDialogButtonSizer()
        ok = wx.Button(panel, wx.ID_OK, label="Uložit")
        ok.SetDefault()
        ok.Bind(wx.EVT_BUTTON, self.on_ok)
        buttons.AddButton(ok)
        buttons.AddButton(wx.Button(panel, wx.ID_CANCEL, label="Zrušit"))
        buttons.Realize()
        sizer.Add(buttons, 0, wx.ALIGN_RIGHT | wx.ALL, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        (self.txt_email if editing else self.txt_name).SetFocus()

    def on_ok(self, _event: Optional[wx.CommandEvent]) -> None:
        email = extract_email_address(self.txt_email.GetValue())
        if not email or "@" not in email:
            wx.MessageBox("Zadejte platnou e-mailovou adresu.", "Neplatná adresa", wx.OK | wx.ICON_WARNING, self)
            self.txt_email.SetFocus()
            return
        self.result = {
            "display_name": self.txt_name.GetValue().strip() or email,
            "email_address": email,
            "user_notes": self.txt_note.GetValue().strip(),
        }
        self.EndModal(wx.ID_OK)


class ContactsDialog(wx.Dialog):
    """Accessible contacts / address book dialog."""

    def __init__(
        self,
        parent: Optional[wx.Window],
        core: Optional[Any] = None,
        on_compose_to: Optional[Callable[[str], None]] = None,
        open_composers: Optional[Callable[[], List[Any]]] = None,
    ):
        super().__init__(
            parent,
            title="Adresář kontaktů",
            size=(760, 520),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.SetName("Správce kontaktů")
        self.core = core
        self.on_compose_to = on_compose_to
        self.open_composers = open_composers or (lambda: [])
        #: Every contact of the address book, as the core returned it.
        self.contacts: List[Dict[str, Any]] = []
        #: The contacts shown in the list (after the filter), row by row.
        self.visible: List[Dict[str, Any]] = []

        self._init_ui()
        self._load_contacts()
        self.CentreOnParent()

    # --- layout -----------------------------------------------------------------------------

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        filter_sizer = wx.BoxSizer(wx.HORIZONTAL)
        lbl_filter = wx.StaticText(panel, label="Hledat kontakt:")
        self.txt_filter = wx.TextCtrl(panel)
        self.txt_filter.SetName("Hledat kontakt")
        self.txt_filter.SetHelpText("Zadejte jméno, e-mail nebo poznámku pro rychlé filtrování.")
        self.txt_filter.Bind(wx.EVT_TEXT, self.on_filter_changed)
        filter_sizer.Add(lbl_filter, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, 6)
        filter_sizer.Add(self.txt_filter, 1, wx.EXPAND)
        sizer.Add(filter_sizer, 0, wx.EXPAND | wx.ALL, 10)

        self.list_ctrl = report_list_class()(panel, style=wx.LC_REPORT | wx.LC_SINGLE_SEL | wx.BORDER_THEME)
        self.list_ctrl.SetName("Seznam kontaktů")
        for col, (_key, header, width) in enumerate(COLUMNS):
            self.list_ctrl.InsertColumn(col, header, width=width)
        self.list_ctrl.Bind(wx.EVT_LIST_ITEM_ACTIVATED, self.on_compose_message)
        self.list_ctrl.Bind(wx.EVT_KEY_DOWN, self.on_list_key_down)
        sizer.Add(self.list_ctrl, 1, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)

        def button(label: str, name: str, handler: Callable[[Any], None]) -> wx.Button:
            btn = wx.Button(panel, label=label)
            btn.SetName(name)
            btn.Bind(wx.EVT_BUTTON, handler)
            btn_sizer.Add(btn, 0, wx.RIGHT, 6)
            return btn

        # Buttons stay enabled: with no contact selected they say so, which a
        # screen reader user hears, instead of being skipped by Tab.
        self.btn_add = button("Přidat kontakt...", "Přidat nový kontakt", self.on_add_contact)
        self.btn_edit = button("Upravit...", "Upravit vybraný kontakt", self.on_edit_contact)
        self.btn_delete = button("Smazat", "Smazat vybraný kontakt", self.on_delete_contact)
        self.btn_toggle_fav = button("Oblíbený", "Přepnout oblíbený kontakt", self.on_toggle_favorite)
        self.btn_compose = button("Napsat zprávu", "Napsat novou zprávu vybranému kontaktu", self.on_compose_message)
        self.btn_insert = button("Vložit do otevřené zprávy", "Vložit vybraný kontakt do otevřené zprávy",
                                 self.on_insert_into_composer)
        self.btn_insert.Show(bool(self.open_composers()))

        btn_sizer.AddStretchSpacer(1)
        self.btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_close.SetName("Zavřít adresář")
        btn_sizer.Add(self.btn_close, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)

    # --- data -------------------------------------------------------------------------------

    def _load_contacts(self, select_email: Optional[str] = None) -> None:
        """Reload the address book from the encrypted database."""
        self.contacts = []
        if self.core:
            try:
                res = self.core.query("contact.list", json.dumps({}))
                parsed = json.loads(res) if isinstance(res, str) else res
                self.contacts = [c for c in parsed or [] if isinstance(c, dict)]
            except Exception as e:
                self._report_error("Adresář se nepodařilo načíst.", e)
        self._populate_list(select_email)

    def _populate_list(self, select_email: Optional[str] = None) -> None:
        term = self.txt_filter.GetValue()
        self.visible = [c for c in self.contacts if matches_filter(c, term)]
        self.list_ctrl.DeleteAllItems()
        for idx, c in enumerate(self.visible):
            self.list_ctrl.InsertItem(idx, contact_cell(c, COLUMNS[0][0]))
            for col, (key, _header, _width) in enumerate(COLUMNS[1:], start=1):
                self.list_ctrl.SetItem(idx, col, contact_cell(c, key))
        if not self.visible:
            return
        row = 0
        if select_email:
            wanted = select_email.lower()
            row = next((i for i, c in enumerate(self.visible)
                        if str(c.get("email_address") or "").lower() == wanted), 0)
        self.list_ctrl.Select(row)
        self.list_ctrl.Focus(row)
        self.list_ctrl.EnsureVisible(row)

    def selected_contact(self) -> Optional[Dict[str, Any]]:
        idx = self.list_ctrl.GetFirstSelected()
        if 0 <= idx < len(self.visible):
            return self.visible[idx]
        return None

    def _require_selection(self, title: str) -> Optional[Dict[str, Any]]:
        contact = self.selected_contact()
        if contact is None:
            wx.MessageBox("Nejprve vyberte kontakt v seznamu.", title, wx.OK | wx.ICON_INFORMATION, self)
        return contact

    def _owner_of(self, email: str, except_id: Any = None) -> Optional[Dict[str, Any]]:
        """Another contact that already has this address (addresses are unique)."""
        wanted = email.lower()
        for c in self.contacts:
            if str(c.get("email_address") or "").lower() == wanted and c.get("id") != except_id:
                return c
        return None

    def _report_error(self, failure: str, error: Exception) -> None:
        detail = getattr(error, "message_key", None) or getattr(error, "code", None) or str(error)
        wx.MessageBox(f"{failure}\n{detail}", "Kontakty", wx.OK | wx.ICON_ERROR, self)

    def _store(self, command: str, params: Dict[str, Any], failure: str) -> bool:
        """Write to the encrypted address book; the list changes only after it succeeded."""
        if not self.core:
            wx.MessageBox("Adresář není dostupný: jádro aplikace neběží.", "Kontakty", wx.OK | wx.ICON_ERROR, self)
            return False
        try:
            self.core.execute(command, json.dumps(params))
            return True
        except Exception as e:
            self._report_error(failure, e)
            return False

    # --- handlers ---------------------------------------------------------------------------

    def on_filter_changed(self, _event: Optional[wx.CommandEvent]) -> None:
        self._populate_list()

    def on_list_key_down(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_DELETE and not event.HasAnyModifiers():
            self.on_delete_contact(None)
            return
        event.Skip()

    def _edit(self, contact: Optional[Dict[str, Any]]) -> Optional[Dict[str, str]]:
        dlg = ContactEditDialog(self, contact)
        try:
            return dlg.result if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def on_add_contact(self, _event: Optional[wx.CommandEvent]) -> None:
        values = self._edit(None)
        if values is None:
            return
        email = values["email_address"]
        if self._owner_of(email):
            wx.MessageBox(f"Kontakt s adresou {email} už v adresáři je. Upravte ho tlačítkem Upravit.",
                          "Kontakt už existuje", wx.OK | wx.ICON_WARNING, self)
            self._populate_list(email)
            return
        contact = {"id": str(uuid.uuid4()), **values, "is_favorite": False, "source": "manual"}
        if self._store("contact.create", contact, "Kontakt se nepodařilo uložit."):
            self._load_contacts(email)

    def on_edit_contact(self, _event: Optional[wx.CommandEvent]) -> None:
        contact = self._require_selection("Upravit kontakt")
        if contact is None:
            return
        values = self._edit(contact)
        if values is None:
            return
        old_email = str(contact.get("email_address") or "")
        new_email = values["email_address"]
        params = {**values, "id": contact.get("id"), "is_favorite": bool(contact.get("is_favorite"))}
        if new_email.lower() == old_email.lower():
            if self._store("contact.update", params, "Změny kontaktu se nepodařilo uložit."):
                self._load_contacts(new_email)
            return
        if self._owner_of(new_email, except_id=contact.get("id")):
            wx.MessageBox(f"Adresu {new_email} už má jiný kontakt v adresáři. Změna se neuložila.",
                          "Kontakt už existuje", wx.OK | wx.ICON_WARNING, self)
            return
        # The database keys contacts by address: a new address is saved as a
        # new contact first; the old one is removed only once that succeeded.
        params["id"] = str(uuid.uuid4())
        if not self._store("contact.create", params, "Změny kontaktu se nepodařilo uložit."):
            return
        self._store("contact.delete", {"id": contact.get("id")},
                    f"Kontakt s novou adresou je uložen, ale původní adresu {old_email} se nepodařilo odstranit.")
        self._load_contacts(new_email)

    def on_delete_contact(self, _event: Optional[wx.CommandEvent]) -> None:
        contact = self._require_selection("Smazat kontakt")
        if contact is None:
            return
        confirm = wx.MessageBox(
            f"Opravdu si přejete smazat kontakt {contact.get('display_name')} ({contact.get('email_address')})?",
            "Smazat kontakt",
            wx.YES_NO | wx.NO_DEFAULT | wx.ICON_QUESTION,
            self,
        )
        if confirm != wx.YES:
            return
        row = self.list_ctrl.GetFirstSelected()
        if self._store("contact.delete", {"id": contact.get("id")}, "Kontakt se nepodařilo smazat."):
            self._load_contacts()
            if self.visible:
                row = min(max(row, 0), len(self.visible) - 1)
                self.list_ctrl.Select(row)
                self.list_ctrl.Focus(row)

    def on_toggle_favorite(self, _event: Optional[wx.CommandEvent]) -> None:
        contact = self._require_selection("Oblíbený kontakt")
        if contact is None:
            return
        params = {
            "id": contact.get("id"),
            "display_name": contact.get("display_name") or "",
            "email_address": contact.get("email_address") or "",
            "user_notes": contact_note(contact),
            "is_favorite": not contact.get("is_favorite", False),
        }
        if self._store("contact.update", params, "Změnu oblíbeného kontaktu se nepodařilo uložit."):
            self._load_contacts(str(params["email_address"]))

    def on_compose_message(self, _event: Any) -> None:
        contact = self._require_selection("Napsat zprávu")
        if contact is None:
            return
        email = str(contact.get("email_address") or "")
        self.EndModal(wx.ID_OK)
        if self.on_compose_to:
            self.on_compose_to(email)

    def on_insert_into_composer(self, _event: Any) -> None:
        contact = self._require_selection("Vložit do zprávy")
        if contact is None:
            return
        composers = self.open_composers()
        if not composers:
            wx.MessageBox("Žádná zpráva není rozepsaná.", "Vložit do zprávy", wx.OK | wx.ICON_INFORMATION, self)
            return
        email = str(contact.get("email_address") or "")
        composers[-1].add_recipient(email)
        self.EndModal(wx.ID_OK)
        composers[-1].Raise()
