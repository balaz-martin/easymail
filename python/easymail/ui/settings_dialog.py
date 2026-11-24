"""Settings dialog per specification section 27.4, generated from the settings schema.

Each category is a notebook page; each setting shows its label, a control and
its description (with "vyžaduje restart" where it applies). Locked settings are
shown disabled with the reason. Turning off a protective setting asks for an
explicit confirmation; moving focus alone never changes anything.
"""

from typing import Any, Dict, List, Optional
import wx

from easymail.settings import BY_KEY, CATEGORIES, SETTINGS, Settings


class SettingsDialog(wx.Dialog):
    """Accessible, persistent settings dialog."""

    def __init__(
        self,
        parent: Optional[wx.Window],
        title: str = "Nastavení",
        settings: Optional[Settings] = None,
        accounts: Optional[List[Dict[str, Any]]] = None,
        core: Any = None,
    ):
        super().__init__(parent, title=title, size=(720, 560), style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName(title)
        self.original = settings or Settings()
        self.accounts = accounts or []
        self.core = core  # Úložiště: backups and restore run through the core
        self.controls: Dict[str, wx.Window] = {}
        self.signatures: Dict[str, str] = dict(self.original.get("composer.signatures"))
        self.result: Optional[Settings] = None
        self._init_ui()
        self.Bind(wx.EVT_CHAR_HOOK, self._on_char_hook)
        self.CentreOnParent()

    def _init_ui(self) -> None:
        main = wx.BoxSizer(wx.VERTICAL)
        self.notebook = wx.Notebook(self)
        self.notebook.SetName("Kategorie nastavení")
        for cat, label in CATEGORIES:
            page = self._build_page(cat, label)
            self.notebook.AddPage(page, label)
        main.Add(self.notebook, 1, wx.EXPAND | wx.ALL, 10)

        buttons = wx.StdDialogButtonSizer()
        self.btn_ok = wx.Button(self, wx.ID_OK, label="Uložit")
        self.btn_ok.SetName("Uložit změny nastavení")
        self.btn_ok.SetDefault()
        self.btn_ok.Bind(wx.EVT_BUTTON, self.on_save)
        self.btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit změny nastavení a zavřít dialog")
        buttons.AddButton(self.btn_ok)
        buttons.AddButton(self.btn_cancel)
        buttons.Realize()
        main.Add(buttons, 0, wx.ALIGN_RIGHT | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.SetSizer(main)

    def _description(self, spec) -> str:
        text = spec.description
        if spec.restart:
            text += " Změna se projeví po restartu aplikace."
        if spec.locked:
            text += " (Pevně nastaveno.)"
        return text

    def _build_page(self, category: str, label: str) -> wx.Panel:
        page = wx.ScrolledWindow(self.notebook)
        page.SetScrollRate(0, 10)
        page.SetName(f"Kategorie {label}")
        sizer = wx.BoxSizer(wx.VERTICAL)
        for spec in [s for s in SETTINGS if s.category == category]:
            value = self.original.get(spec.key)
            if spec.kind == "bool":
                ctrl = wx.CheckBox(page, label=spec.label)
                ctrl.SetValue(bool(value))
                sizer.Add(ctrl, 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
            elif spec.kind == "int":
                sizer.Add(wx.StaticText(page, label=f"{spec.label} ({spec.minimum}–{spec.maximum}):"), 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
                ctrl = wx.SpinCtrl(page, min=spec.minimum, max=spec.maximum, initial=int(value))
                sizer.Add(ctrl, 0, wx.LEFT | wx.RIGHT, 10)
            elif spec.kind in ("choice", "account"):
                sizer.Add(wx.StaticText(page, label=f"{spec.label}:"), 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
                options = list(spec.choices) if spec.kind == "choice" else [("", "První účet")] + [
                    (str(a.get("id")), f"{a.get('display_name') or ''} <{a.get('email_address')}>".strip())
                    for a in self.accounts
                ]
                ctrl = wx.Choice(page, choices=[lbl for _v, lbl in options])
                ctrl.options = options
                values = [v for v, _l in options]
                ctrl.SetSelection(values.index(value) if value in values else 0)
                sizer.Add(ctrl, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)
            elif spec.kind == "signatures":
                ctrl = self._build_signatures(page, sizer, spec)
            else:
                continue
            ctrl.SetName(spec.label)
            ctrl.SetHelpText(self._description(spec))
            if spec.locked:
                ctrl.Enable(False)
            self.controls[spec.key] = ctrl
            desc = wx.StaticText(page, label=self._description(spec))
            desc.Wrap(620)
            sizer.Add(desc, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        if category == "storage" and self.core is not None and hasattr(self.core, "storage_info"):
            from easymail.ui.storage_panel import StoragePanel

            self.storage_panel = StoragePanel(page, self.core, self.original)
            sizer.Add(self.storage_panel, 1, wx.EXPAND)
        page.SetSizer(sizer)
        return page

    def _build_signatures(self, page: wx.Window, sizer: wx.Sizer, spec) -> wx.Window:
        sizer.Add(wx.StaticText(page, label="Podpis pro účet:"), 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
        self.choice_sig_account = wx.Choice(
            page, choices=[f"{a.get('display_name') or ''} <{a.get('email_address')}>".strip() for a in self.accounts]
        )
        self.choice_sig_account.SetName("Účet podpisu")
        sizer.Add(self.choice_sig_account, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)
        sizer.Add(wx.StaticText(page, label="Text podpisu:"), 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
        self.txt_signature = wx.TextCtrl(page, style=wx.TE_MULTILINE, size=(-1, 90))
        sizer.Add(self.txt_signature, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)
        self._sig_account: Optional[str] = None
        if self.accounts:
            self.choice_sig_account.SetSelection(0)
            self._show_signature(0)
        else:
            self.choice_sig_account.Enable(False)
            self.txt_signature.Enable(False)
        self.choice_sig_account.Bind(wx.EVT_CHOICE, lambda e: self._show_signature(e.GetSelection()))
        return self.txt_signature

    def _show_signature(self, index: int) -> None:
        self._keep_signature()
        self._sig_account = str(self.accounts[index].get("id"))
        self.txt_signature.ChangeValue(self.signatures.get(self._sig_account, ""))

    def _keep_signature(self) -> None:
        if getattr(self, "_sig_account", None):
            text = self.txt_signature.GetValue().rstrip()
            if text:
                self.signatures[self._sig_account] = text
            else:
                self.signatures.pop(self._sig_account, None)

    def collect(self) -> Settings:
        values = dict(self.original.values)
        for key, ctrl in self.controls.items():
            spec = BY_KEY[key]
            if spec.locked:
                continue
            if spec.kind == "bool":
                values[key] = ctrl.GetValue()
            elif spec.kind == "int":
                values[key] = ctrl.GetValue()
            elif spec.kind in ("choice", "account"):
                sel = ctrl.GetSelection()
                values[key] = ctrl.options[sel][0] if sel != wx.NOT_FOUND else spec.default
            elif spec.kind == "signatures":
                self._keep_signature()
                values[key] = dict(self.signatures)
        updated = Settings(values)
        updated.extra = dict(self.original.extra)
        return updated

    def confirm_sensitive(self, updated: Settings) -> bool:
        for key in updated.changed_keys(self.original):
            spec = BY_KEY[key]
            # A sensitive setting moved away from its safe default needs a "yes".
            if spec.sensitive and updated.get(key) != spec.default:
                if spec.default is False:
                    text = (f"Zapnout „{spec.label}“? Pokusná funkce zvětšuje rozsah zpracovávaného obsahu "
                            "zprávy a neprošla nezávislým bezpečnostním auditem.")
                else:
                    text = f"Vypnutím volby „{spec.label}“ snížíte ochranu před podvodnými odkazy. Opravdu vypnout?"
                answer = wx.MessageBox(text, "Potvrzení změny zabezpečení",
                                       wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self)
                if answer != wx.YES:
                    return False
        return True

    def on_save(self, _event: Optional[wx.CommandEvent]) -> None:
        updated = self.collect()
        if not self.confirm_sensitive(updated):
            return
        self.result = updated
        self.EndModal(wx.ID_OK)

    def _on_char_hook(self, event: wx.KeyEvent) -> None:
        if event.GetKeyCode() == wx.WXK_ESCAPE:
            self.EndModal(wx.ID_CANCEL)
        else:
            event.Skip()
