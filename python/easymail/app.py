"""EasyMail main entry point (Stage 1)."""

import pathlib
import sys
from typing import Optional

# Zajistí, že adresář s balíčkem je v sys.path i při přímém spuštění `python python/easymail/app.py`
_python_root = pathlib.Path(__file__).resolve().parent.parent
if str(_python_root) not in sys.path:
    sys.path.insert(0, str(_python_root))

try:
    import wx
except ImportError:
    print(
        "Chyba: Knihovna wxPython nebyla nalezena.\n"
        "Ujistěte se, že spouštíte skript z aktivovaného virtuálního prostředí (.venv),\n"
        "nebo nainstalujte závislosti příkazem:\n"
        "    pip install wxPython",
        file=sys.stderr,
    )
    sys.exit(1)

from easymail.ui.main_window import EasyMailMainWindow

try:
    import easymail_python as em
except ImportError:
    em = None


class EasyMailApp(wx.App):
    def __init__(self, *args, **kwargs):
        self.core: Optional[object] = None
        super().__init__(*args, **kwargs)

    def OnInit(self) -> bool:
        if em is not None:
            try:
                self.core = em.EasyMailCorePy()
                self.core.start()
            except Exception as e:
                wx.MessageBox(
                    f"Chyba při inicializaci jádra EasyMail:\n{e}",
                    "Chyba spuštění",
                    wx.OK | wx.ICON_ERROR,
                )
                return False

        self.frame = EasyMailMainWindow(core=self.core, title="EasyMail 3.0")
        self.SetTopWindow(self.frame)
        self.frame.Show(True)
        return True

    def OnExit(self) -> int:
        if self.core is not None:
            try:
                self.core.shutdown(5000)
            except Exception:
                pass
            self.core = None
        return super().OnExit()


def main() -> None:
    app = EasyMailApp(False)
    app.MainLoop()


if __name__ == "__main__":
    main()
