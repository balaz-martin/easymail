"""EasyMail main entry point (Stage 1)."""

import sys
from typing import Optional
import wx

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
