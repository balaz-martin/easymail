"""EasyMail main entry point (Stage 1)."""

import sys
import wx

from easymail.ui.main_window import EasyMailMainWindow


class EasyMailApp(wx.App):
    def OnInit(self) -> bool:
        self.frame = EasyMailMainWindow(title="EasyMail 3.0")
        self.SetTopWindow(self.frame)
        self.frame.Show(True)
        return True


def main() -> None:
    app = EasyMailApp(False)
    app.MainLoop()


if __name__ == "__main__":
    main()
