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
    """Return standard persistent database path (%LOCALAPPDATA%\\EasyMail\\easymail.db).

    ``EASYMAIL_DATA_DIR`` overrides the directory (same rule as the Rust core).
    """
    custom = os.environ.get("EASYMAIL_DATA_DIR")
    appdata = os.environ.get("LOCALAPPDATA")
    if custom:
        db_dir = custom
    elif appdata:
        db_dir = os.path.join(appdata, "EasyMail")
    else:
        db_dir = os.path.join(os.path.expanduser("~"), ".easymail")
    os.makedirs(db_dir, exist_ok=True)
    return os.path.join(db_dir, "easymail.db")


#: Czech explanations for startup failures, keyed by stable message keys (§3.5).
STARTUP_ERROR_MESSAGES = {
    "crypto.os_store_unavailable": (
        "Úložiště přihlašovacích údajů systému není dostupné "
        "(Správce přihlašovacích údajů Windows nebo Secret Service v Linuxu). "
        "EasyMail v něm uchovává klíč šifrované databáze a hesla účtů a bez něj "
        "nemůže bezpečně pokračovat. Hesla ani klíč se nikdy neukládají do běžného souboru."
    ),
    "crypto.os_store_failed": (
        "Úložiště přihlašovacích údajů systému vrátilo chybu. Zkuste aplikaci spustit znovu."
    ),
    "crypto.os_store_verify_failed": (
        "Tajemství se nepodařilo ověřit v úložišti přihlašovacích údajů systému. "
        "Původní data zůstala zachována."
    ),
    "crypto.legacy_file_remove_failed": (
        "Starý soubor s přihlašovacími údaji se nepodařilo odstranit. "
        "Údaje již jsou v úložišti systému; zkontrolujte oprávnění ke složce EasyMail."
    ),
    "crypto.master_key_invalid": (
        "Klíč šifrované databáze v úložišti přihlašovacích údajů je poškozený. "
        "Bez platného klíče nelze místní mezipaměť otevřít."
    ),
}


def describe_startup_error(error: Exception) -> str:
    """Return a Czech, screen-reader friendly description of a backend start failure."""
    key = getattr(error, "message_key", "") or ""
    code = getattr(error, "code", "") or ""
    text = STARTUP_ERROR_MESSAGES.get(key)
    if text is None:
        if code in ("STORAGE_CORRUPT", "STORAGE_LOCKED", "MIGRATION_FAILED"):
            text = (
                "Šifrovanou databázi EasyMail se nepodařilo otevřít nebo aktualizovat. "
                "Data nebyla změněna."
            )
        else:
            text = "Jádro EasyMail se nepodařilo spustit."
    detail = f"{code}: {key}" if (code or key) else str(error)
    return f"{text}\n\nKód chyby: {detail}"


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
                    describe_startup_error(e),
                    "Kritická chyba",
                    wx.OK | wx.ICON_ERROR,
                )
                # Never continue with a half-initialised backend (§5.1).
                if self.core is not None:
                    try:
                        self.core.shutdown(1000)
                    except Exception:
                        pass
                self.core = None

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
