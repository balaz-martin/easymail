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
        for b in (self.btn_backup, self.btn_restore, self.btn_delete):
            buttons.Add(b, 0, wx.RIGHT, 6)
        self.btn_backup.Bind(wx.EVT_BUTTON, lambda _e: self.backup_now())
        self.btn_restore.Bind(wx.EVT_BUTTON, lambda _e: self.restore_selected())
        self.btn_delete.Bind(wx.EVT_BUTTON, lambda _e: self.delete_selected())
        sizer.Add(buttons, 0, wx.ALL, 10)

        note = wx.StaticText(self, label=(
            "Zálohy jsou šifrované stejným klíčem jako databáze a každá se po vytvoření ověří. Obsahují místní "
            "data: uložené zprávy, koncepty, kontakty, pravidla a nastavení; pošta na serveru se zálohou nemění. "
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
        if pending:
            self.say("Obnova zálohy je naplánovaná a proběhne při příštím spuštění aplikace.")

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
                self.say(f"Zálohu nelze obnovit: je poškozená nebo nečitelná ({getattr(error, 'code', error)}).")
                return
            self.refresh()
            self.say("Záloha ověřena. Obnova proběhne při příštím spuštění aplikace; restartujte EasyMail.")

        name = str(b.get("name"))
        self._run(lambda: self.core.schedule_restore(name), done)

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
