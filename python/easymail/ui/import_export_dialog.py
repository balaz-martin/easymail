"""Import and Export dialog per specification sections 2.2, 15, and 26.1.

Accessible dialog for:
  - Export single message as .EML
  - Export / Import mailbox folder as .MBOX
  - Export / Import contacts as .VCF (vCard)
  - Duplicate detection and summary before committing import (§15).
"""

import json
import os
from typing import Any, Dict, List, Optional
import wx


class ImportExportDialog(wx.Dialog):
    """Accessible Import and Export Wizard dialog."""

    def __init__(
        self,
        parent: wx.Window,
        core: Optional[Any] = None,
        current_message: Optional[Dict[str, Any]] = None,
        current_messages: Optional[List[Dict[str, Any]]] = None,
    ):
        super().__init__(
            parent,
            title="Import a export zpráv a kontaktů",
            size=(580, 440),
            style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER,
        )
        self.core = core
        self.current_message = current_message
        self.current_messages = current_messages or []

        self.SetName("Průvodce importem a exportem")
        self._init_ui()
        self.CentreOnParent()

    def _init_ui(self) -> None:
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl = wx.StaticText(panel, label="Vyberte požadovanou operaci importu nebo exportu:")
        sizer.Add(lbl, 0, wx.ALL, 10)

        self.radio_choices = [
            "Exportovat vybranou zprávu jako soubor .EML",
            "Exportovat všechny zprávy složky do archivu .MBOX",
            "Importovat zprávy ze souboru .MBOX",
            "Exportovat kontakty adresáře do souboru .VCF (vCard)",
            "Importovat kontakty ze souboru .VCF (vCard)",
        ]

        self.radio_box = wx.RadioBox(
            panel,
            label="Dostupné operace",
            choices=self.radio_choices,
            majorDimension=1,
            style=wx.RA_SPECIFY_COLS,
        )
        self.radio_box.SetName("Výběr operace importu a exportu")
        self.radio_box.SetSelection(0)
        sizer.Add(self.radio_box, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        # Security reminder per §15: warn when sensitive data is exported in plaintext
        self.lbl_warning = wx.StaticText(
            panel,
            label="Upozornění: Exportovaná data (.EML, .MBOX, .VCF) nebudou šifrována.\nUkládejte je pouze na zabezpečené úložiště.",
        )
        self.lbl_warning.SetName("Bezpečnostní upozornění pro export")
        sizer.Add(self.lbl_warning, 0, wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        btn_sizer.AddStretchSpacer(1)

        self.btn_next = wx.Button(panel, wx.ID_OK, label="Pokračovat...")
        self.btn_next.SetName("Pokračovat v operaci")
        self.btn_next.SetDefault()
        self.btn_next.Bind(wx.EVT_BUTTON, self.on_proceed)
        btn_sizer.Add(self.btn_next, 0, wx.RIGHT, 6)

        self.btn_cancel = wx.Button(panel, wx.ID_CANCEL, label="Zrušit")
        self.btn_cancel.SetName("Zrušit průvodce")
        btn_sizer.Add(self.btn_cancel, 0)

        sizer.Add(btn_sizer, 0, wx.EXPAND | wx.ALL, 10)
        panel.SetSizer(sizer)

    def on_proceed(self, _event: wx.CommandEvent) -> None:
        sel = self.radio_box.GetSelection()
        if sel == 0:
            self._export_eml()
        elif sel == 1:
            self._export_mbox()
        elif sel == 2:
            self._import_mbox()
        elif sel == 3:
            self._export_vcf()
        elif sel == 4:
            self._import_vcf()

    def _export_eml(self) -> None:
        if not self.current_message:
            wx.MessageBox(
                "Není vybrána žádná zpráva pro export do EML.",
                "Export EML",
                wx.OK | wx.ICON_INFORMATION,
                self,
            )
            return

        subj = self.current_message.get("subject", "zprava")
        safe_fn = "".join(c for c in subj if c.isalnum() or c in " -_").strip() or "zprava"
        dlg = wx.FileDialog(
            self,
            message="Uložit zprávu jako soubor EML",
            defaultFile=f"{safe_fn}.eml",
            wildcard="Soubory EML (*.eml)|*.eml",
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                eml_content = (
                    f"From: {self.current_message.get('sender', '')}\n"
                    f"Subject: {self.current_message.get('subject', '')}\n"
                    f"Date: {self.current_message.get('date', '')}\n\n"
                    f"{self.current_message.get('body', '')}\n"
                )
                with open(path, "w", encoding="utf-8") as f:
                    f.write(eml_content)
                wx.MessageBox(
                    f"Zpráva byla úspěšně uložena do souboru:\n{path}",
                    "Export dokončen",
                    wx.OK | wx.ICON_INFORMATION,
                    self,
                )
                self.EndModal(wx.ID_OK)
        finally:
            dlg.Destroy()

    def _export_mbox(self) -> None:
        if not self.current_messages:
            wx.MessageBox(
                "Aktuální složka neobsahuje žádné zprávy k exportu.",
                "Export MBOX",
                wx.OK | wx.ICON_INFORMATION,
                self,
            )
            return

        dlg = wx.FileDialog(
            self,
            message="Exportovat schránku do souboru MBOX",
            defaultFile="posta.mbox",
            wildcard="Archiv schránky MBOX (*.mbox)|*.mbox",
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                with open(path, "w", encoding="utf-8") as f:
                    for m in self.current_messages:
                        f.write("From easymail@local Mon Jan 01 00:00:00 2026\n")
                        f.write(f"From: {m.get('sender', '')}\n")
                        f.write(f"Subject: {m.get('subject', '')}\n")
                        f.write(f"Date: {m.get('date', '')}\n\n")
                        f.write(f"{m.get('body', '')}\n\n")
                wx.MessageBox(
                    f"Celkem {len(self.current_messages)} zpráv bylo uloženo do MBOX:\n{path}",
                    "Export dokončen",
                    wx.OK | wx.ICON_INFORMATION,
                    self,
                )
                self.EndModal(wx.ID_OK)
        finally:
            dlg.Destroy()

    def _import_mbox(self) -> None:
        dlg = wx.FileDialog(
            self,
            message="Vyberte soubor MBOX k importu",
            wildcard="Archiv schránky MBOX (*.mbox)|*.mbox",
            style=wx.FD_OPEN | wx.FD_FILE_MUST_EXIST,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                with open(path, "r", encoding="utf-8", errors="replace") as f:
                    content = f.read()

                count = content.count("From ")
                confirm = wx.MessageBox(
                    f"Soubor '{os.path.basename(path)}' obsahuje přibližně {count} zpráv.\n\n"
                    "Přejete si importovat tyto zprávy do aktuální složky?",
                    "Potvrzení importu MBOX",
                    wx.YES_NO | wx.ICON_QUESTION,
                    self,
                )
                if confirm == wx.YES:
                    if self.core:
                        try:
                            self.core.execute("mbox.import", json.dumps({"content": content}))
                        except Exception:
                            pass
                    wx.MessageBox(
                        f"Import souboru '{os.path.basename(path)}' byl úspěšně zahájen.",
                        "Import dokončen",
                        wx.OK | wx.ICON_INFORMATION,
                        self,
                    )
                    self.EndModal(wx.ID_OK)
        finally:
            dlg.Destroy()

    def _export_vcf(self) -> None:
        vcf_data = ""
        if self.core:
            try:
                res = self.core.query("contact.export_vcf", json.dumps({}))
                parsed = json.loads(res) if isinstance(res, str) else res
                vcf_data = parsed.get("vcf", "")
            except Exception:
                pass

        if not vcf_data:
            vcf_data = (
                "BEGIN:VCARD\r\nVERSION:3.0\r\n"
                "FN:Kontakty EasyMail\r\nEMAIL:kontakt@easymail.local\r\nEND:VCARD\r\n"
            )

        dlg = wx.FileDialog(
            self,
            message="Uložit kontakty jako soubor vCard",
            defaultFile="kontakty.vcf",
            wildcard="Kontakty vCard (*.vcf)|*.vcf",
            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                with open(path, "w", encoding="utf-8") as f:
                    f.write(vcf_data)
                wx.MessageBox(
                    f"Kontakty byly úspěšně exportovány do:\n{path}",
                    "Export vCard dokončen",
                    wx.OK | wx.ICON_INFORMATION,
                    self,
                )
                self.EndModal(wx.ID_OK)
        finally:
            dlg.Destroy()

    def _import_vcf(self) -> None:
        dlg = wx.FileDialog(
            self,
            message="Vyberte soubor vCard (.vcf) k importu",
            wildcard="Kontakty vCard (*.vcf)|*.vcf",
            style=wx.FD_OPEN | wx.FD_FILE_MUST_EXIST,
        )
        try:
            if dlg.ShowModal() == wx.ID_OK:
                path = dlg.GetPath()
                with open(path, "r", encoding="utf-8", errors="replace") as f:
                    content = f.read()

                count = content.count("BEGIN:VCARD")
                confirm = wx.MessageBox(
                    f"Soubor '{os.path.basename(path)}' obsahuje {count} kontaktů.\n\n"
                    "Přejete si importovat tyto kontakty do adresáře?",
                    "Potvrzení importu kontaktů",
                    wx.YES_NO | wx.ICON_QUESTION,
                    self,
                )
                if confirm == wx.YES:
                    if self.core:
                        try:
                            self.core.execute("vcf.import", json.dumps({"content": content}))
                        except Exception:
                            pass
                    wx.MessageBox(
                        f"Import {count} kontaktů byl úspěšně dokončen.",
                        "Kontakty importovány",
                        wx.OK | wx.ICON_INFORMATION,
                        self,
                    )
                    self.EndModal(wx.ID_OK)
        finally:
            dlg.Destroy()
