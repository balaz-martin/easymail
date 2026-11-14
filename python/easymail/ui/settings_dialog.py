"""Settings and preferences dialog per specification sections 11, 27.4 and 28.

Categories per section 27.4:
  - Obecné (General)
  - Zobrazení (Display)
  - Přístupnost (Accessibility)
  - Synchronizace (Synchronization)
  - Soukromí a zabezpečení (Privacy and security)
  - Vytváření zpráv (Composition)
  - Úložiště (Storage)

Accessibility & keyboard:
  - Closes predictably on Escape key (wx.ID_CANCEL)
  - Tab navigation through all controls without traps
  - Associated labels and descriptive names for screen readers
"""

import wx


class SettingsDialog(wx.Dialog):
    """Accessible settings and preferences dialog."""

    def __init__(self, parent: wx.Window, title: str = "Předvolby a nastavení"):
        super().__init__(
            parent,
            title=title,
            size=(700, 520),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )

        self.SetName("Dialog Předvolby a nastavení")

        # Handle Escape key globally within the dialog
        self.Bind(wx.EVT_CHAR_HOOK, self._on_char_hook)

        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        main_sizer = wx.BoxSizer(wx.VERTICAL)

        # Notebook for categorized settings (§27.4)
        self.notebook = wx.Notebook(self, style=wx.NB_TOP)
        self.notebook.SetName("Kategorie nastavení")

        self.page_general = self._create_general_page(self.notebook)
        self.page_display = self._create_display_page(self.notebook)
        self.page_accessibility = self._create_accessibility_page(self.notebook)
        self.page_sync = self._create_sync_page(self.notebook)
        self.page_security = self._create_security_page(self.notebook)
        self.page_composer = self._create_composer_page(self.notebook)
        self.page_storage = self._create_storage_page(self.notebook)

        self.notebook.AddPage(self.page_general, "Obecné")
        self.notebook.AddPage(self.page_display, "Zobrazení")
        self.notebook.AddPage(self.page_accessibility, "Přístupnost")
        self.notebook.AddPage(self.page_sync, "Synchronizace")
        self.notebook.AddPage(self.page_security, "Soukromí a zabezpečení")
        self.notebook.AddPage(self.page_composer, "Vytváření zpráv")
        self.notebook.AddPage(self.page_storage, "Úložiště")

        main_sizer.Add(self.notebook, 1, wx.EXPAND | wx.ALL, 10)

        # Dialog standard buttons: OK (Uložit) and Cancel (Zrušit)
        btn_sizer = wx.StdDialogButtonSizer()

        self.btn_ok = wx.Button(self, wx.ID_OK, label="Uložit")
        self.btn_ok.SetName("Uložit změny nastavení")
        self.btn_ok.SetDefault()

        self.btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit změny nastavení a zavřít dialog")

        btn_sizer.AddButton(self.btn_ok)
        btn_sizer.AddButton(self.btn_cancel)
        btn_sizer.Realize()

        main_sizer.Add(btn_sizer, 0, wx.ALIGN_RIGHT | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.SetSizer(main_sizer)

    def _create_general_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Obecné")
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl_lang = wx.StaticText(panel, label="Jazyk aplikace:")
        self.choice_lang = wx.Choice(panel, choices=["Čeština (cs-CZ)"])
        self.choice_lang.SetSelection(0)
        self.choice_lang.SetName("Jazyk aplikace")

        self.chk_confirm_delete = wx.CheckBox(
            panel, label="Vždy vyžadovat potvrzení při trvalém mazání (§28)"
        )
        self.chk_confirm_delete.SetValue(True)
        self.chk_confirm_delete.Enable(False)  # Section 28: cannot be disabled
        self.chk_confirm_delete.SetName("Vždy vyžadovat potvrzení při trvalém mazání")

        sizer.Add(lbl_lang, 0, wx.TOP | wx.LEFT | wx.RIGHT, 10)
        sizer.Add(self.choice_lang, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        sizer.Add(self.chk_confirm_delete, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        return panel

    def _create_display_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Zobrazení")
        sizer = wx.BoxSizer(wx.VERTICAL)

        self.chk_preview = wx.CheckBox(panel, label="Zobrazit panel náhledu zprávy (F8)")
        self.chk_preview.SetValue(True)
        self.chk_preview.SetName("Zobrazit panel náhledu zprávy")

        self.chk_status_bar = wx.CheckBox(panel, label="Zobrazit stavový řádek")
        self.chk_status_bar.SetValue(True)
        self.chk_status_bar.SetName("Zobrazit stavový řádek")

        self.chk_braille_compact = wx.CheckBox(panel, label="Kompaktní braillský režim zobrazení")
        self.chk_braille_compact.SetValue(False)
        self.chk_braille_compact.SetName("Kompaktní braillský režim zobrazení")

        sizer.Add(self.chk_preview, 0, wx.ALL, 10)
        sizer.Add(self.chk_status_bar, 0, wx.ALL, 10)
        sizer.Add(self.chk_braille_compact, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        return panel

    def _create_accessibility_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Přístupnost")
        sizer = wx.BoxSizer(wx.VERTICAL)

        self.chk_safe_shortcuts = wx.CheckBox(
            panel, label="Bezpečný režim zkratek (jednopísmenné zkratky jsou vypnuté, §11.1)"
        )
        self.chk_safe_shortcuts.SetValue(True)
        self.chk_safe_shortcuts.SetName("Bezpečný režim zkratek")

        lbl_verbosity = wx.StaticText(panel, label="Hlášení odečítače obrazovky:")
        self.choice_verbosity = wx.Choice(
            panel, choices=["Standardní oznámení", "Stručná oznámení", "Podrobná oznámení"]
        )
        self.choice_verbosity.SetSelection(0)
        self.choice_verbosity.SetName("Úroveň hlášení odečítače obrazovky")

        sizer.Add(self.chk_safe_shortcuts, 0, wx.ALL, 10)
        sizer.Add(lbl_verbosity, 0, wx.TOP | wx.LEFT | wx.RIGHT, 10)
        sizer.Add(self.choice_verbosity, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        panel.SetSizer(sizer)
        return panel

    def _create_sync_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Synchronizace")
        sizer = wx.BoxSizer(wx.VERTICAL)

        self.chk_headers_auto = wx.CheckBox(
            panel, label="Stahovat hlavičky a obálky zpráv automaticky"
        )
        self.chk_headers_auto.SetValue(True)
        self.chk_headers_auto.SetName("Stahovat hlavičky a obálky zpráv automaticky")

        self.chk_body_on_open = wx.CheckBox(
            panel, label="Stahovat těla zpráv až při jejich otevření (§28)"
        )
        self.chk_body_on_open.SetValue(True)
        self.chk_body_on_open.SetName("Stahovat těla zpráv až při otevření")

        self.chk_prefetch = wx.CheckBox(
            panel, label="Povolit přednačítání těl zpráv na pozadí (ve výchozím stavu vypnuto)"
        )
        self.chk_prefetch.SetValue(False)
        self.chk_prefetch.SetName("Přednačítání těl zpráv")

        sizer.Add(self.chk_headers_auto, 0, wx.ALL, 10)
        sizer.Add(self.chk_body_on_open, 0, wx.ALL, 10)
        sizer.Add(self.chk_prefetch, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        return panel

    def _create_security_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Soukromí a zabezpečení")
        sizer = wx.BoxSizer(wx.VERTICAL)

        self.chk_block_remote = wx.CheckBox(
            panel, label="Vždy blokovat vzdálené obrázky a externí obsah (§9.2, §28)"
        )
        self.chk_block_remote.SetValue(True)
        self.chk_block_remote.Enable(False)  # Binding decision: remote images blocked
        self.chk_block_remote.SetName("Vždy blokovat vzdálené obrázky a externí obsah")

        self.chk_plain_text_default = wx.CheckBox(
            panel, label="Výchozí zobrazení těla zprávy pouze jako prostý text (§9.2)"
        )
        self.chk_plain_text_default.SetValue(True)
        self.chk_plain_text_default.SetName("Výchozí zobrazení pouze jako prostý text")

        self.chk_warn_links = wx.CheckBox(
            panel, label="Varovat při nesouladu textu odkazu se skutečným cílem (§9.3)"
        )
        self.chk_warn_links.SetValue(True)
        self.chk_warn_links.SetName("Varovat při podezřelých odkazech")

        sizer.Add(self.chk_block_remote, 0, wx.ALL, 10)
        sizer.Add(self.chk_plain_text_default, 0, wx.ALL, 10)
        sizer.Add(self.chk_warn_links, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        return panel

    def _create_composer_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Vytváření zpráv")
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl_delay = wx.StaticText(panel, label="Zpoždění odeslání pro vrácení zpět (sekund, 0–30):")
        self.spin_delay = wx.SpinCtrl(panel, min=0, max=30, initial=5)
        self.spin_delay.SetName("Zpoždění odeslání v sekundách")

        lbl_autosave = wx.StaticText(panel, label="Automatické ukládání konceptů (sekundy neaktivity):")
        self.spin_autosave = wx.SpinCtrl(panel, min=10, max=120, initial=30)
        self.spin_autosave.SetName("Interval automatického ukládání konceptu")

        self.chk_attachment_reminder = wx.CheckBox(
            panel, label="Upozornit na zapomenutou přílohu před odesláním (§12)"
        )
        self.chk_attachment_reminder.SetValue(True)
        self.chk_attachment_reminder.SetName("Upozornění na zapomenutou přílohu")

        sizer.Add(lbl_delay, 0, wx.TOP | wx.LEFT | wx.RIGHT, 10)
        sizer.Add(self.spin_delay, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        sizer.Add(lbl_autosave, 0, wx.TOP | wx.LEFT | wx.RIGHT, 10)
        sizer.Add(self.spin_autosave, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        sizer.Add(self.chk_attachment_reminder, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        return panel

    def _create_storage_page(self, parent: wx.Window) -> wx.Panel:
        panel = wx.Panel(parent)
        panel.SetName("Kategorie Úložiště")
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl_info = wx.StaticText(
            panel,
            label="Šifrování lokální databáze je povinné (SQLCipher, AES-256).\n"
                  "Šifrovací klíč je bezpečně uložen ve správci přihlašovacích údajů OS.",
        )
        lbl_info.SetName("Informace o šifrování úložiště")

        self.chk_log_messages = wx.CheckBox(
            panel, label="Zaznamenávat těla a předměty zpráv v protokolech (§16, §28)"
        )
        self.chk_log_messages.SetValue(False)
        self.chk_log_messages.Enable(False)  # Strictly prohibited by section 16 and 28
        self.chk_log_messages.SetName("Protokolování obsahu zpráv zakázáno")

        sizer.Add(lbl_info, 0, wx.ALL, 10)
        sizer.Add(self.chk_log_messages, 0, wx.ALL, 10)
        panel.SetSizer(sizer)
        return panel

    def _on_char_hook(self, event: wx.KeyEvent) -> None:
        """Handle Esc key to close/cancel dialog per specification §11.1."""
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.EndModal(wx.ID_CANCEL)
        else:
            event.Skip()
