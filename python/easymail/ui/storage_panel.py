"""Nastavení, Úložiště (§27.4): where the data is, encrypted backups and
restoring one. Every action runs at once (the settings dialog's Uložit is not
needed) and is announced in the panel's status line."""

import os
import subprocess
import sys
import threading
from typing import Any, Callable, Dict, List, Optional

import wx

from easymail.settings import Settings


BACKUP_WILDCARD = "Záloha EasyMail (*.emback)|*.emback|Všechny soubory (*.*)|*.*"


class BackupPasswordDialog(wx.Dialog):
    """Password of a portable backup: twice when saving, once when restoring."""

    MIN_LENGTH = 8

    def __init__(self, parent: Optional[wx.Window], confirm: bool):
        title = "Heslo zálohy" if confirm else "Heslo zálohy pro obnovu"
        super().__init__(parent, title=title)
        self.SetName(title)
        self.confirm = confirm
        self.password: Optional[str] = None
        sizer = wx.BoxSizer(wx.VERTICAL)
        intro = wx.StaticText(self, label=(
            "Záloha se zašifruje tímto heslem. Bez něj ji nelze obnovit a nikdo, ani EasyMail, ji bez něj "
            "neotevře. Použijte heslo, které jinde nepoužíváte (ne heslo k poště), a uložte si ho bezpečně. "
            f"Nejméně {self.MIN_LENGTH} znaků." if confirm else
            "Zadejte heslo, kterým byla záloha při uložení zašifrována."))
        intro.Wrap(440)
        sizer.Add(intro, 0, wx.ALL, 10)
        sizer.Add(wx.StaticText(self, label="&Heslo zálohy:"), 0, wx.LEFT | wx.RIGHT, 10)
        self.txt_password = wx.TextCtrl(self, style=wx.TE_PASSWORD)
        self.txt_password.SetName("Heslo zálohy")
        sizer.Add(self.txt_password, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.txt_again: Optional[wx.TextCtrl] = None
        if confirm:
            sizer.Add(wx.StaticText(self, label="Heslo &znovu:"), 0, wx.LEFT | wx.RIGHT, 10)
            self.txt_again = wx.TextCtrl(self, style=wx.TE_PASSWORD)
            self.txt_again.SetName("Heslo zálohy znovu")
            sizer.Add(self.txt_again, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.BOTTOM, 10)
        self.lbl_error = wx.StaticText(self, label="")
        self.lbl_error.SetName("Chyba hesla")
        sizer.Add(self.lbl_error, 0, wx.LEFT | wx.RIGHT, 10)
        buttons = self.CreateStdDialogButtonSizer(wx.OK | wx.CANCEL)
        self.FindWindowById(wx.ID_OK).SetLabel("Pokračovat")
        self.FindWindowById(wx.ID_CANCEL).SetLabel("Zrušit")
        sizer.Add(buttons, 0, wx.EXPAND | wx.ALL, 10)
        self.Bind(wx.EVT_BUTTON, self._on_ok, id=wx.ID_OK)
        self.SetSizerAndFit(sizer)
        self.txt_password.SetFocus()

    def check(self) -> Optional[str]:
        """The error text, or None when the password can be used."""
        pwd = self.txt_password.GetValue()
        if len(pwd) < self.MIN_LENGTH:
            return f"Heslo musí mít aspoň {self.MIN_LENGTH} znaků."
        if self.txt_again is not None and self.txt_again.GetValue() != pwd:
            return "Hesla se neshodují."
        return None

    def _on_ok(self, event: wx.CommandEvent) -> None:
        error = self.check()
        if error:
            self.lbl_error.SetLabel(error)
            wx.Bell()
            self.txt_password.SetFocus()
            return
        self.password = self.txt_password.GetValue()
        event.Skip()


#: Czech texts for backup and restore failures, by the core's message key.
RESTORE_ERRORS = {
    "backup.wrong_password": "Heslo nesouhlasí, nebo soubor není záloha EasyMail.",
    "backup.newer_version": "Záloha pochází z novější verze EasyMail; nejdřív aplikaci aktualizujte.",
    "backup.not_found": "Soubor nebyl nalezen.",
    "backup.invalid_name": "Záloha v seznamu není platná.",
    "restore.schedule_failed": "Obnovu se nepodařilo naplánovat: do složky s daty nelze zapisovat.",
    "restore.keep_failed": ("Současnou databázi se nepodařilo odložit stranou; nejspíš ji měl otevřenou jiný "
                            "program nebo ještě běžící EasyMail."),
    "restore.copy_failed": "Zálohu se nepodařilo zkopírovat na místo databáze (plný disk?).",
}


def restore_error_text(error: Any, fallback: str) -> str:
    key = getattr(error, "message_key", "") if not isinstance(error, dict) else error.get("message_key", "")
    if key in RESTORE_ERRORS:
        return RESTORE_ERRORS[key]
    code = error.get("code") if isinstance(error, dict) else getattr(error, "code", error)
    return f"{fallback} ({code or 'chyba'})."


def human_size(n: int) -> str:
    for unit, size in (("GB", 1 << 30), ("MB", 1 << 20), ("kB", 1 << 10)):
        if n >= size:
            return f"{n / size:.1f} {unit}".replace(".", ",")
    return f"{n} B"


def backup_label(b: Dict[str, Any]) -> str:
    """`22. 11. 2026 10:05, 12,3 MB` (+ kind for copies kept before a restore)."""
    import datetime

    try:
        at = datetime.datetime.fromisoformat(str(b.get("modified"))).astimezone()
        when = f"{at.day}. {at.month}. {at.year} {at:%H:%M}"
    except (TypeError, ValueError):
        when = str(b.get("name"))
    kind = ", stav před obnovou" if str(b.get("name", "")).startswith("pre-restore-") else ""
    return f"{when}, {human_size(int(b.get('bytes') or 0))}{kind}"


class StoragePanel(wx.Panel):
    def __init__(self, parent: wx.Window, core: Any, settings: Optional[Settings] = None,
                 run: Optional[Callable[[Callable[[], Any], Callable[[Any, Optional[Exception]], None]], None]] = None):
        super().__init__(parent)
        self.SetName("Úložiště a zálohy")
        self.core = core
        self.settings = settings or Settings()
        self._run = run or self._in_background
        self.backups: List[Dict[str, Any]] = []
        sizer = wx.BoxSizer(wx.VERTICAL)

        sizer.Add(wx.StaticText(self, label="&Umístění dat:"), 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
        row = wx.BoxSizer(wx.HORIZONTAL)
        self.txt_location = wx.TextCtrl(self, style=wx.TE_READONLY)
        self.txt_location.SetName("Umístění dat")
        row.Add(self.txt_location, 1, wx.EXPAND | wx.RIGHT, 6)
        self.btn_open = wx.Button(self, label="&Otevřít složku")
        self.btn_open.Bind(wx.EVT_BUTTON, lambda _e: self.open_folder())
        row.Add(self.btn_open, 0)
        sizer.Add(row, 0, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)
        self.lbl_size = wx.StaticText(self, label="")
        self.lbl_size.SetName("Velikost databáze")
        sizer.Add(self.lbl_size, 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)

        sizer.Add(wx.StaticText(self, label="Šifrované &zálohy (nejnovější první):"), 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)
        self.list = wx.ListBox(self, style=wx.LB_SINGLE)
        self.list.SetName("Šifrované zálohy")
        sizer.Add(self.list, 1, wx.EXPAND | wx.LEFT | wx.RIGHT, 10)

        buttons = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_backup = wx.Button(self, label="&Zálohovat nyní")
        self.btn_restore = wx.Button(self, label="O&bnovit vybranou zálohu...")
        self.btn_delete = wx.Button(self, label="&Smazat vybranou zálohu...")
        self.btn_cancel_restore = wx.Button(self, label="Zrušit &naplánovanou obnovu")
        for b in (self.btn_backup, self.btn_restore, self.btn_delete, self.btn_cancel_restore):
            buttons.Add(b, 0, wx.RIGHT, 6)
        self.btn_backup.Bind(wx.EVT_BUTTON, lambda _e: self.backup_now())
        self.btn_restore.Bind(wx.EVT_BUTTON, lambda _e: self.restore_selected())
        self.btn_delete.Bind(wx.EVT_BUTTON, lambda _e: self.delete_selected())
        self.btn_cancel_restore.Bind(wx.EVT_BUTTON, lambda _e: self.cancel_restore())
        #: the user chose to restart now; the settings dialog closes and the
        #: main window restarts the application (the restore runs at start)
        self.restart_requested = False
        sizer.Add(buttons, 0, wx.LEFT | wx.RIGHT | wx.TOP, 10)

        # Portable backups: another disk, a USB drive, another computer.
        files = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_export = wx.Button(self, label="&Uložit zálohu do souboru...")
        self.btn_import = wx.Button(self, label="Obnovit ze &souboru...")
        for b in (self.btn_export, self.btn_import):
            files.Add(b, 0, wx.RIGHT, 6)
        self.btn_export.Bind(wx.EVT_BUTTON, lambda _e: self.export_to_file())
        self.btn_import.Bind(wx.EVT_BUTTON, lambda _e: self.import_from_file())
        sizer.Add(files, 0, wx.ALL, 10)

        note = wx.StaticText(self, label=(
            "Zálohy v seznamu jsou šifrované klíčem tohoto počítače a leží ve složce s daty. Pro jiný disk nebo "
            "jiný počítač použijte Uložit zálohu do souboru: soubor se zašifruje vaším heslem zálohy a obnovíte "
            "ho i po přeinstalaci. Každá záloha se po vytvoření ověří. Obsahují místní data: uložené zprávy, "
            "koncepty, kontakty, pravidla a nastavení; hesla k účtům v nich nejsou a pošta na serveru se nemění. "
            "Obnova proběhne při příštím spuštění aplikace a současná databáze se přitom uloží jako záloha."))
        note.Wrap(620)
        sizer.Add(note, 0, wx.LEFT | wx.RIGHT, 10)
        self.lbl_status = wx.StaticText(self, label="")
        self.lbl_status.SetName("Stav zálohování")
        sizer.Add(self.lbl_status, 0, wx.ALL, 10)
        self.SetSizer(sizer)
        self.refresh()

    @staticmethod
    def _in_background(work: Callable[[], Any], done: Callable[[Any, Optional[Exception]], None]) -> None:
        def worker() -> None:
            try:
                result, error = work(), None
            except Exception as e:
                result, error = None, e
            wx.CallAfter(done, result, error)

        threading.Thread(target=worker, daemon=True).start()

    def say(self, text: str) -> None:
        if self:
            self.lbl_status.SetLabel(text)

    def refresh(self) -> None:
        import json

        try:
            info = json.loads(self.core.storage_info()) if self.core else {}
        except Exception:
            info = {}
        self.info = info
        self.txt_location.SetValue(str(info.get("data_dir") or "neznámé"))
        self.lbl_size.SetLabel(f"Velikost databáze: {human_size(int(info.get('database_bytes') or 0))}")
        self.backups = list(info.get("backups") or [])
        self.list.Set([backup_label(b) for b in self.backups] or ["Zatím žádná záloha."])
        if self.backups:
            self.list.SetSelection(0)
        has = bool(self.backups)
        self.btn_restore.Enable(has)
        self.btn_delete.Enable(has)
        pending = info.get("restore_pending")
        self.btn_cancel_restore.Enable(bool(pending))
        if pending:
            self.say(f"Obnova zálohy {self._pending_label(str(pending))} je naplánovaná a proběhne "
                     "při příštím spuštění aplikace.")

    def _pending_label(self, name: str) -> str:
        b = next((b for b in self.backups if b.get("name") == name), None)
        if b is not None:
            return f"z {backup_label(b)}"
        return "ze souboru" if name.startswith("imported-") else name

    def _selected(self) -> Optional[Dict[str, Any]]:
        i = self.list.GetSelection()
        return self.backups[i] if self.backups and 0 <= i < len(self.backups) else None

    def open_folder(self) -> None:
        path = self.txt_location.GetValue()
        if not os.path.isdir(path):
            self.say("Složka s daty neexistuje.")
            return
        try:
            if sys.platform == "win32":
                os.startfile(path)  # noqa: S606 - the user asked to open the folder
            else:
                subprocess.Popen(["xdg-open", path])
            self.say("Složka s daty otevřena v průzkumníku souborů.")
        except Exception:
            self.say("Složku se nepodařilo otevřít.")

    def backup_now(self) -> None:
        keep = int(self.settings.get("storage.backup_keep"))
        self.btn_backup.Disable()
        self.say("Zálohuji a ověřuji zálohu…")

        def done(raw: Any, error: Optional[Exception]) -> None:
            if not self:
                return
            self.btn_backup.Enable()
            if error is not None:
                self.say(f"Zálohu se nepodařilo vytvořit ({getattr(error, 'code', error)}); databáze zůstala beze změny.")
                return
            import json

            removed = len((json.loads(raw) or {}).get("removed") or [])
            self.refresh()
            self.say("Záloha vytvořena a ověřena." + (f" Odebráno starších záloh: {removed}." if removed else ""))

        self._run(lambda: self.core.backup_database(keep), done)

    def restore_selected(self) -> None:
        b = self._selected()
        if not b:
            return
        answer = wx.MessageBox(
            f"Obnovit zálohu z {backup_label(b)}?\n\n"
            "Obnova proběhne při příštím spuštění aplikace. Místní změny provedené od vytvoření zálohy "
            "(koncepty, kontakty, pravidla, nastavení) se tím vrátí do stavu zálohy; současná databáze se "
            "uloží jako záloha, takže o nic nepřijdete. Pošta na serveru se nemění.",
            "Obnovit zálohu", wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self)
        if answer != wx.YES:
            self.say("Obnova zrušena.")
            return
        self.say("Ověřuji zálohu…")

        def done(_r: Any, error: Optional[Exception]) -> None:
            if not self:
                return
            if error is not None:
                self.say(restore_error_text(error, "Zálohu nelze obnovit: je poškozená nebo nečitelná"))
                return
            self.refresh()
            self.offer_restart()

        name = str(b.get("name"))
        self._run(lambda: self.core.schedule_restore(name), done)

    def cancel_restore(self) -> None:
        try:
            self.core.cancel_restore()
        except Exception as e:
            self.say(f"Naplánovanou obnovu se nepodařilo zrušit ({getattr(e, 'code', e)}).")
            return
        self.refresh()
        self.say("Naplánovaná obnova zrušena; databáze zůstane, jak je.")

    def offer_restart(self) -> None:
        """A scheduled restore runs at the next start: offer to restart now."""
        answer = wx.MessageBox(
            "Záloha je ověřená a obnova je naplánovaná. Proběhne při spuštění aplikace.\n\n"
            "Restartovat EasyMail nyní? Otevřená okna se zavřou (u rozepsaných zpráv se zeptám na uložení konceptu) "
            "a neuložené změny v ostatních kategoriích nastavení se zahodí.",
            "Restartovat EasyMail", wx.YES_NO | wx.YES_DEFAULT | wx.ICON_QUESTION, self)
        if answer != wx.YES:
            self.say("Záloha ověřena. Obnova proběhne při příštím spuštění aplikace; "
                     "naplánovanou obnovu můžete ještě zrušit.")
            return
        self.restart_requested = True
        self.say("Restartuji EasyMail…")
        top = wx.GetTopLevelParent(self)
        if isinstance(top, wx.Dialog) and top.IsModal():
            top.EndModal(wx.ID_CANCEL)

    def delete_selected(self) -> None:
        b = self._selected()
        if not b:
            return
        if wx.MessageBox(f"Smazat zálohu z {backup_label(b)}? Smazání nelze vrátit.", "Smazat zálohu",
                         wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self) != wx.YES:
            self.say("Záloha nebyla smazána.")
            return
        try:
            self.core.delete_backup(str(b.get("name")))
        except Exception as e:
            self.say(f"Zálohu se nepodařilo smazat ({getattr(e, 'code', e)}).")
            return
        self.refresh()
        self.say("Záloha smazána.")

    # --- portable backups (a file the user chooses, with a backup password) ---

    def _ask_password(self, confirm: bool) -> Optional[str]:
        dlg = BackupPasswordDialog(self, confirm)
        try:
            return dlg.password if dlg.ShowModal() == wx.ID_OK else None
        finally:
            dlg.Destroy()

    def export_to_file(self) -> None:
        import datetime

        dlg = wx.FileDialog(self, "Uložit zálohu do souboru", wildcard=BACKUP_WILDCARD,
                            defaultFile=f"EasyMail-zaloha-{datetime.date.today():%Y-%m-%d}.emback",
                            style=wx.FD_SAVE | wx.FD_OVERWRITE_PROMPT)
        try:
            if dlg.ShowModal() != wx.ID_OK:
                self.say("Uložení zálohy zrušeno.")
                return
            path = dlg.GetPath()
        finally:
            dlg.Destroy()
        password = self._ask_password(confirm=True)
        if password is None:
            self.say("Uložení zálohy zrušeno.")
            return
        self.btn_export.Disable()
        self.say("Ukládám a ověřuji zálohu…")

        def done(_r: Any, error: Optional[Exception]) -> None:
            if not self:
                return
            self.btn_export.Enable()
            if error is not None:
                self.say(f"Zálohu se nepodařilo uložit ({getattr(error, 'code', error)}); nic se nezměnilo.")
                return
            self.say(f"Záloha uložena a ověřena: {path}. Bez hesla zálohy ji nelze obnovit, uložte si ho.")

        self._run(lambda: self.core.export_backup_file(path, password), done)

    def import_from_file(self) -> None:
        dlg = wx.FileDialog(self, "Obnovit ze souboru", wildcard=BACKUP_WILDCARD,
                            style=wx.FD_OPEN | wx.FD_FILE_MUST_EXIST)
        try:
            if dlg.ShowModal() != wx.ID_OK:
                self.say("Obnova zrušena.")
                return
            path = dlg.GetPath()
        finally:
            dlg.Destroy()
        password = self._ask_password(confirm=False)
        if password is None:
            self.say("Obnova zrušena.")
            return
        answer = wx.MessageBox(
            "Obnovit zálohu ze souboru?\n\nObnova proběhne při příštím spuštění aplikace. Místní data se vrátí "
            "do stavu zálohy; současná databáze se uloží jako záloha, takže o nic nepřijdete. Hesla k účtům "
            "záloha neobsahuje: na novém počítači se k účtům přihlásíte znovu. Pošta na serveru se nemění.",
            "Obnovit ze souboru", wx.YES_NO | wx.NO_DEFAULT | wx.ICON_WARNING, self)
        if answer != wx.YES:
            self.say("Obnova zrušena.")
            return
        self.say("Ověřuji zálohu…")

        def done(_r: Any, error: Optional[Exception]) -> None:
            if not self:
                return
            if error is not None:
                self.say(restore_error_text(error, "Zálohu nelze obnovit"))
                return
            self.refresh()
            self.offer_restart()

        self._run(lambda: self.core.import_backup_file(path, password), done)

