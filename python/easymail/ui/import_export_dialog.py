"""Import and export dialog per specification sections 2.2, 15 and 26.1.

* EML: the exact message bytes from the server (Save as).
* MBOX export: exact server copies of the folder's messages, mboxrd format.
* MBOX import: explicit variant, analysis and summary first, then the messages
  are stored in a chosen server folder; malformed entries are skipped.
* VCF export / import: contacts of the encrypted address book; the import
  preview shows new, unchanged and changed contacts and never overwrites
  without confirmation.
* Account settings export / import (ADR 0012): see account_transfer.py.

Exports are unencrypted files: the dialog says so and shows where it writes.
All file and server work runs off the GUI thread.
"""

import json
import os
import threading
from typing import Any, Callable, Dict, List, Optional
import wx

from easymail.ui.account_transfer import run_account_export, run_account_import
from easymail.ui.move_dialog import MoveMessageDialog

UNENCRYPTED_WARNING = (
    "Upozornění: exportované soubory (.eml, .mbox, .vcf, nastavení účtů) nejsou šifrované. Kdokoli "
    "s přístupem k souboru může zprávy, kontakty či nastavení účtů přečíst. Ukládejte je jen na zabezpečené "
    "místo. Nastavení účtů neobsahuje hesla ani přihlašovací tokeny."
)


def default_export_dir() -> str:
    docs = os.path.join(os.path.expanduser("~"), "Documents")
    return docs if os.path.isdir(docs) else os.path.expanduser("~")


class ImportExportDialog(wx.Dialog):
    """Accessible import and export dialog."""

    OPERATIONS = [
        ("eml_export", "Exportovat vybranou zprávu jako soubor .EML"),
        ("mbox_export", "Exportovat zprávy aktuální složky do archivu .MBOX"),
        ("mbox_import", "Importovat zprávy ze souboru .MBOX do složky na serveru"),
        ("vcf_export", "Exportovat kontakty adresáře do souboru .VCF (vCard)"),
        ("vcf_import", "Importovat kontakty ze souboru .VCF (vCard)"),
        ("accounts_export", "Exportovat nastavení účtů do souboru (bez hesel)"),
        ("accounts_import", "Importovat účty ze souboru s nastavením účtů EasyMailu"),
    ]

    def __init__(
        self,
        parent: Optional[wx.Window],
        core: Optional[Any] = None,
        current_message: Optional[Dict[str, Any]] = None,
        current_messages: Optional[List[Dict[str, Any]]] = None,
        accounts: Optional[List[Dict[str, Any]]] = None,
    ):
        super().__init__(parent, title="Import a export zpráv, kontaktů a účtů", size=(640, 560),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.core = core
        self.current_message = current_message
        self.current_messages = [m for m in (current_messages or [])
                                 if "draft" not in m and "outbox" not in m and not m.get("local_only")]
        self.accounts = accounts or []
        self.export_dir = default_export_dir()
        self.SetName("Průvodce importem a exportem")
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        sizer.Add(wx.StaticText(panel, label="Vyberte operaci:"), 0, wx.ALL, 10)
        self.radio_box = wx.RadioBox(panel, label="Dostupné operace", choices=[t for _k, t in self.OPERATIONS],
                                     majorDimension=1, style=wx.RA_SPECIFY_COLS)
        self.radio_box.SetName("Výběr operace importu a exportu")
        self.radio_box.SetSelection(0)
        sizer.Add(self.radio_box, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        self.lbl_warning = wx.StaticText(panel, label=UNENCRYPTED_WARNING)
        self.lbl_warning.Wrap(580)
        self.lbl_warning.SetName("Bezpečnostní upozornění pro export")
        sizer.Add(self.lbl_warning, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.lbl_dir = wx.StaticText(panel, label=f"Výchozí složka pro export: {self.export_dir}")
        self.lbl_dir.SetName("Výchozí složka pro export")
        sizer.Add(self.lbl_dir, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        self.lbl_status = wx.StaticText(panel, label="")
        self.lbl_status.SetName("Stav importu a exportu")
        sizer.Add(self.lbl_status, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        row = wx.BoxSizer(wx.HORIZONTAL)
        row.AddStretchSpacer(1)
        self.btn_next = wx.Button(panel, label="&Pokračovat…")
        self.btn_next.SetName("Pokračovat v operaci")
        self.btn_next.SetDefault()
        self.btn_next.Bind(wx.EVT_BUTTON, self.on_proceed)
        row.Add(self.btn_next, 0, wx.RIGHT, 6)
        self.btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        self.btn_cancel.SetName("Zavřít průvodce")
        row.Add(self.btn_cancel, 0)
        sizer.Add(row, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)

    # --- helpers -----------------------------------------------------------------

    def status(self, text: str) -> None:
        self.lbl_status.SetLabel(text)
        self.lbl_status.Wrap(580)

    def _error_text(self, error: Exception) -> str:
        key = str(getattr(error, "message_key", "") or "")
        return {
            "import.too_large": "Soubor je příliš velký.",
            "import.not_found": "Soubor nebyl nalezen.",
            "app.offline": "Aplikace pracuje offline; zprávy ze serveru nelze stáhnout.",
            "imap.result_unknown": "Spojení se přerušilo; není jisté, které zprávy server přijal.",
        }.get(key, f"Operace se nezdařila ({getattr(error, 'code', '')} {key or error}).")

    def _run(self, work: Callable[[], Any], done: Callable[[Any], None], progress: str) -> None:
        self.btn_next.Disable()
        self.status(progress)

        def worker() -> None:
            try:
                result, error = work(), None
            except Exception as e:
                result, error = None, e
            wx.CallAfter(self._finish, result, error, done)

        threading.Thread(target=worker, daemon=True).start()

    def _finish(self, result: Any, error: Optional[Exception], done: Callable[[Any], None]) -> None:
        if not self:
            return  # dialog closed meanwhile (§3.2)
        self.btn_next.Enable()
        if error is not None:
            text = self._error_text(error)
            self.status(text)
            wx.MessageBox(text, "Import a export", wx.OK | wx.ICON_WARNING, self)
            return
        done(result)

    def _save_path(self, title: str, default: str, wildcard: str) -> Optional[str]:
        dlg = wx.FileDialog(self, title, defaultDir=self.export_dir, defaultFile=default, wildcard=wildcard,
                            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT)
        try:
            return dlg.GetPath() if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def _open_path(self, title: str, wildcard: str) -> Optional[str]:
        dlg = wx.FileDialog(self, title, wildcard=wildcard, style=wx.FD_OPEN | wx.FD_FILE_MUST_EXIST)
        try:
            return dlg.GetPath() if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    # --- operations ---------------------------------------------------------------

    def on_proceed(self, _event: Optional[wx.CommandEvent]) -> None:
        if not self.core:
            self.status("Jádro aplikace neběží; import ani export nejsou možné.")
            return
        key = self.OPERATIONS[self.radio_box.GetSelection()][0]
        getattr(self, f"_{key}")()

    def _eml_export(self) -> None:
        msg = self.current_message
        if not msg or "draft" in msg or "outbox" in msg or msg.get("local_only"):
            self.status("Vyberte v seznamu zprávu ze serveru, kterou chcete exportovat.")
            return
        name = "".join(c for c in str(msg.get("subject") or "zprava") if c.isalnum() or c in " -_").strip() or "zprava"
        path = self._save_path("Uložit zprávu jako .eml", f"{name[:80]}.eml", "Zpráva e-mailu (*.eml)|*.eml")
        if not path:
            return
        msg_id = str(msg.get("id") or "")
        self._run(lambda: self.core.save_message_source(msg_id, path),
                  lambda _n: self.status(f"Zpráva byla uložena do souboru {path}."), "Ukládám zprávu…")

    def _mbox_export(self) -> None:
        if not self.current_messages:
            self.status("Aktuální složka neobsahuje žádné zprávy k exportu.")
            return
        path = self._save_path("Exportovat zprávy do .mbox", "posta.mbox", "Archiv schránky MBOX (*.mbox)|*.mbox")
        if not path:
            return
        ids = [str(m.get("id") or "") for m in self.current_messages]

        def done(raw: str) -> None:
            report = json.loads(raw)
            failed = len(report.get("failed_ids") or [])
            if report.get("exported"):
                text = f"Do souboru {path} bylo exportováno {report['exported']} zpráv (formát mboxrd)."
            else:
                text = "Žádnou zprávu se nepodařilo stáhnout; soubor nebyl vytvořen."
            if failed:
                text += f" Přeskočeno {failed} zpráv, které se nepodařilo stáhnout."
            self.status(text)

        self._run(lambda: self.core.export_mbox(ids, path), done,
                  f"Stahuji a exportuji {len(ids)} zpráv ze serveru… Může to chvíli trvat.")

    def _choose_variant(self) -> Optional[str]:
        dlg = wx.SingleChoiceDialog(
            self, "Vyberte variantu formátu MBOX souboru (pokud si nejste jisti, zvolte mboxrd):",
            "Varianta MBOX", ["mboxrd (Thunderbird, většina nástrojů)", "mboxo (starší nástroje)"])
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return None
            return ["mboxrd", "mboxo"][dlg.GetSelection()]
        finally:
            dlg.Destroy()

    def _choose_target_folder(self) -> Optional[tuple]:
        if not self.accounts:
            self.status("Nejdříve přidejte e-mailový účet.")
            return None
        account = self.accounts[0]
        if len(self.accounts) > 1:
            dlg = wx.SingleChoiceDialog(self, "Do kterého účtu zprávy importovat?", "Cílový účet",
                                        [str(a.get("email_address")) for a in self.accounts])
            try:
                if dlg.ShowModal() != wx.ID_OK:
                    return None
                account = self.accounts[dlg.GetSelection()]
            finally:
                dlg.Destroy()
        try:
            folders = json.loads(self.core.list_folders(str(account.get("id"))))
        except Exception:
            folders = []
        dlg = MoveMessageDialog(self, is_copy=True, folders=folders)
        dlg.SetTitle("Cílová složka importu")
        try:
            if dlg.ShowModal() != wx.ID_OK or not dlg.selected_folder:
                return None
            return str(account.get("id")), dlg.selected_folder, dlg.selected_label or dlg.selected_folder
        finally:
            dlg.Destroy()

    def _mbox_import(self) -> None:
        path = self._open_path("Importovat soubor .mbox", "Archiv schránky MBOX (*.mbox;*.mbx)|*.mbox;*.mbx|Všechny soubory|*.*")
        if not path:
            return
        variant = self._choose_variant()
        if not variant:
            return

        def analysed(raw: str) -> None:
            a = json.loads(raw)
            if not a.get("messages"):
                self.status(f"Soubor neobsahuje žádné zprávy k importu (chybných položek: {a.get('malformed', 0)}).")
                return
            target = self._choose_target_folder()
            if not target:
                return
            account_id, folder, label = target
            summary = (f"Soubor obsahuje {a['messages']} zpráv k importu"
                       + (f", {a['malformed']} chybných položek bude přeskočeno" if a.get("malformed") else "")
                       + (f", {a['oversized']} příliš velkých zpráv bude přeskočeno" if a.get("oversized") else "")
                       + f". Zprávy budou uloženy do složky {label} na serveru. Pokračovat?")
            if wx.MessageBox(summary, "Souhrn importu", wx.YES_NO | wx.ICON_QUESTION, self) != wx.YES:
                self.status("Import zrušen; nic nebylo změněno.")
                return
            self._run(lambda: self.core.import_mbox(path, variant, account_id, folder), imported,
                      f"Importuji {a['messages']} zpráv…")

        def imported(raw: str) -> None:
            r = json.loads(raw)
            text = f"Importováno {r.get('imported', 0)} zpráv."
            if r.get("failed"):
                text += f" Server odmítl {r['failed']} zpráv."
            if r.get("malformed") or r.get("oversized"):
                text += f" Přeskočeno chybných nebo příliš velkých: {r.get('malformed', 0) + r.get('oversized', 0)}."
            if r.get("aborted"):
                text += " Spojení se přerušilo; zbývající zprávy nebyly importovány."
            self.status(text + " Zprávy se zobrazí po synchronizaci složky.")

        self._run(lambda: self.core.analyze_mbox(path, variant), analysed, "Analyzuji soubor…")

    def _vcf_export(self) -> None:
        path = self._save_path("Exportovat kontakty do .vcf", "kontakty.vcf", "Kontakty vCard (*.vcf)|*.vcf")
        if not path:
            return
        self._run(lambda: self.core.export_vcf(path),
                  lambda n: self.status(f"Do souboru {path} bylo exportováno {n} kontaktů."), "Exportuji kontakty…")

    def _vcf_import(self) -> None:
        path = self._open_path("Importovat kontakty z .vcf", "Kontakty vCard (*.vcf)|*.vcf|Všechny soubory|*.*")
        if not path:
            return

        def analysed(raw: str) -> None:
            a = json.loads(raw)
            rows = a.get("contacts") or []
            new = [r for r in rows if r["status"] == "new"]
            changed = [r for r in rows if r["status"] == "changed"]
            same = len(rows) - len(new) - len(changed)
            if not new and not changed:
                self.status(f"Soubor neobsahuje nové kontakty (shodných: {same}, neplatných: {a.get('invalid', 0)}).")
                return
            preview = "\n".join(f"  nový: {r['name']} <{r['email']}>" for r in new[:15])
            if len(new) > 15:
                preview += f"\n  … a dalších {len(new) - 15}"
            text = (f"Nové kontakty: {len(new)}. Změněné existující: {len(changed)}. Shodné: {same}. "
                    f"Neplatné záznamy: {a.get('invalid', 0)}.\n\n{preview}\n\nImportovat nové kontakty?")
            if wx.MessageBox(text, "Náhled importu kontaktů", wx.YES_NO | wx.ICON_QUESTION, self) != wx.YES:
                self.status("Import zrušen; adresář se nezměnil.")
                return
            update = False
            if changed:
                update = wx.MessageBox(
                    f"{len(changed)} existujících kontaktů má v souboru jiné jméno nebo poznámku. Přepsat je údaji "
                    "ze souboru? (Ne = ponechat stávající údaje.)", "Existující kontakty",
                    wx.YES_NO | wx.NO_DEFAULT | wx.ICON_QUESTION, self) == wx.YES
            self._run(lambda: self.core.import_vcf(path, update), imported, "Importuji kontakty…")

        def imported(raw: str) -> None:
            r = json.loads(raw)
            self.status(f"Přidáno {r['added']} kontaktů, aktualizováno {r['updated']}, ponecháno {r['skipped']}.")

        self._run(lambda: self.core.analyze_vcf(path), analysed, "Analyzuji soubor…")

    def _accounts_export(self) -> None:
        run_account_export(self, self.core, self.status)

    def _accounts_import(self) -> None:
        run_account_import(self, self.core, self.status)
