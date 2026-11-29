"""Main wxPython application lifecycle and entry point for EasyMail."""

import json
import os
import pathlib
import sys
from typing import Optional
import wx

_python_root = pathlib.Path(__file__).resolve().parent.parent
if str(_python_root) not in sys.path:
    sys.path.insert(0, str(_python_root))

# The native core is `easymail.easymail_python` (pyproject: module-name), the
# same module the rest of the UI and the tests import. A second copy loaded
# under another name would have its own process state (e.g. the test secret
# store), so the top-level name is only a fallback for old builds.
try:
    from easymail.easymail_python import EasyMailCorePy
except ImportError:
    try:
        from easymail_python import EasyMailCorePy
    except ImportError:
        EasyMailCorePy = None

from easymail.actions.registry import get_default_registry
from easymail.ui.a11y_controls import gtk_accessibility_filter
from easymail.ui.alt_menu import ALT_TAP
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
        #: set by the main window; EasyMail starts again after a clean shutdown
        self.restart_requested = False
        super().__init__(*args, **kwargs)

    if wx.Platform == "__WXGTK__":
        def FilterEvent(self, event: wx.Event) -> int:
            """GTK: accessible names for Orca (wx's SetName does not reach
            AT-SPI); see easymail.ui.a11y_controls. Defined only on GTK, so
            other platforms do not pay for a Python call per event.
            Also: the left Alt alone opens the menu bar (easymail.ui.alt_menu)."""
            try:
                ALT_TAP.filter(event)
            except Exception:
                pass
            return gtk_accessibility_filter(event)

    def OnInit(self) -> bool:
        # Unhandled errors (also in event handlers and worker threads) are
        # logged without personal data and announced, never silently lost (§16).
        from easymail.crash_report import CrashReporter, show_on_gui_thread

        self.crash_reporter = CrashReporter(lambda: self.core, show_on_gui_thread)
        self.crash_reporter.install()
        self.SetAppName("EasyMail")
        self.SetAppDisplayName("EasyMail")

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
            title="EasyMail",
        )
        self.SetTopWindow(self.main_window)
        # Vzhled a čitelnost: every window gets the look when it is shown.
        from easymail.ui import appearance

        window = self.main_window

        def current_settings():
            try:
                return window.settings
            except RuntimeError:  # the main window is gone
                return None

        appearance.install(current_settings)
        self.main_window.Show(True)

        return True

    def OnExit(self) -> int:
        """Gracefully shut down backend tasks and close database (§3.2)."""
        from easymail.ui import appearance

        appearance.uninstall()
        reporter = getattr(self, "crash_reporter", None)
        if reporter is not None:
            reporter.uninstall()
        if self.core is not None:
            try:
                self.core.shutdown(timeout_ms=5000)
            except Exception:
                pass
            self.core = None
        if self.restart_requested:
            # Only after the core closed the database; the new instance also
            # waits until this process has exited (easymail.restart).
            from easymail import restart

            restart.relaunch()
        return super().OnExit()


def remove_local_data_command() -> int:
    """`EasyMail.exe --remove-local-data`, run by the uninstaller when the user
    chose to delete local data (§19): database, backups, logs and the secrets
    in the OS credential store. Mail on the servers is not touched.
    Exit code 0 when everything was removed, 1 otherwise."""
    try:
        try:
            from easymail.easymail_python import remove_local_data
        except ImportError:
            from easymail_python import remove_local_data
        report = json.loads(remove_local_data())
    except Exception:
        return 1
    return 0 if not report.get("errors") else 1


def main(argv: Optional[list] = None) -> None:
    args = sys.argv[1:] if argv is None else argv
    if "--remove-local-data" in args:
        sys.exit(remove_local_data_command())
    from easymail import restart

    restart.wait_for_previous_instance()
    app = EasyMailApp(False)
    app.MainLoop()


if __name__ == "__main__":
    main()
