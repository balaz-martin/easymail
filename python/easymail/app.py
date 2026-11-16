"""Main wxPython application lifecycle and entry point for EasyMail 3.0."""

import os
import pathlib
import sys
from typing import Optional
import wx

_python_root = pathlib.Path(__file__).resolve().parent.parent
if str(_python_root) not in sys.path:
    sys.path.insert(0, str(_python_root))

try:
    from easymail_python import EasyMailCorePy
except ImportError:
    try:
        from easymail.easymail_python import EasyMailCorePy
    except ImportError:
        EasyMailCorePy = None

from easymail.actions.registry import get_default_registry
from easymail.ui.main_window import EasyMailMainWindow


def get_default_database_path() -> str:
    """Return standard persistent database path (%LOCALAPPDATA%\\EasyMail\\easymail.db)."""
    appdata = os.environ.get("LOCALAPPDATA")
    if appdata:
        db_dir = os.path.join(appdata, "EasyMail")
    else:
        db_dir = os.path.join(os.path.expanduser("~"), ".easymail")
    os.makedirs(db_dir, exist_ok=True)
    return os.path.join(db_dir, "easymail.db")


class EasyMailApp(wx.App):
    """EasyMail wxPython application instance managing backend lifecycle."""

    def __init__(self, *args, **kwargs):
        self.core: Optional[object] = None
        self.main_window: Optional[EasyMailMainWindow] = None
        super().__init__(*args, **kwargs)

    def OnInit(self) -> bool:
        self.SetAppName("EasyMail")
        self.SetAppDisplayName("EasyMail 3.0")

        # Start Rust Tokio core and encrypted SQLCipher database backend (§3.1, §3.2, §5)
        if EasyMailCorePy is not None:
            try:
                db_path = get_default_database_path()
                self.core = EasyMailCorePy(database_path=db_path)
                self.core.start()
            except Exception as e:
                wx.MessageBox(
                    f"Chyba při inicializaci jádra EasyMail:\n{e}",
                    "Kritická chyba",
                    wx.OK | wx.ICON_ERROR,
                )

        registry = get_default_registry()
        self.main_window = EasyMailMainWindow(
            core=self.core,
            registry=registry,
            title="EasyMail 3.0",
        )
        self.SetTopWindow(self.main_window)
        self.main_window.Show(True)

        return True

    def OnExit(self) -> int:
        """Gracefully shut down backend tasks and close database (§3.2)."""
        if self.core is not None:
            try:
                self.core.shutdown(timeout_ms=5000)
            except Exception:
                pass
            self.core = None
        return super().OnExit()


def main() -> None:
    app = EasyMailApp(False)
    app.MainLoop()


if __name__ == "__main__":
    main()
