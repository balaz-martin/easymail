"""Unexpected errors (§16): never silent, never with personal data.

An exception nobody handled (GUI thread, event handlers, worker threads) is
written to the application log through the core: the exception type and the
code locations (`file:line:function`) only. The exception text is left out,
because it can contain message data. The user gets one Czech message instead
of a program that quietly stops working; the record is part of Help →
Diagnostic information.
"""

import os
import sys
import threading
import time
import traceback
from typing import Any, Callable, List, Optional

MESSAGE = (
    "V aplikaci nastala neočekávaná chyba ({kind}). Poslední akce se možná nedokončila; "
    "data uložená v aplikaci nejsou dotčena.\n\n"
    "Záznam o chybě bez osobních údajů najdete v nabídce Nápověda → Diagnostické informace."
)
#: At most one message in this many seconds (a repeating error must not flood the screen reader).
MESSAGE_INTERVAL_S = 10.0


def error_frames(tb: Any, limit: int = 12) -> List[str]:
    """`file:line:function` of the innermost frames, file names without folders."""
    frames = traceback.extract_tb(tb)[-limit:]
    return [f"{os.path.basename(f.filename)}:{f.lineno}:{f.name}" for f in frames]


def error_type(exc_type: type) -> str:
    module = getattr(exc_type, "__module__", "") or ""
    name = getattr(exc_type, "__qualname__", "") or exc_type.__name__
    return name if module in ("builtins", "") else f"{module}.{name}"


class CrashReporter:
    """Installs the hooks; `core_getter` returns the running core or None."""

    def __init__(self, core_getter: Callable[[], Any], show: Optional[Callable[[str], None]] = None):
        self._core = core_getter
        self._show = show
        self._last_message = 0.0
        self.recorded = 0

    def install(self) -> None:
        self._previous = (sys.excepthook, threading.excepthook)
        sys.excepthook = self.handle
        threading.excepthook = self._thread_hook

    def uninstall(self) -> None:
        """Restore the previous hooks (application exit)."""
        previous = getattr(self, "_previous", None)
        if previous is not None:
            if sys.excepthook == self.handle:
                sys.excepthook = previous[0]
            if threading.excepthook == self._thread_hook:
                threading.excepthook = previous[1]
            self._previous = None

    def _thread_hook(self, args: Any) -> None:
        self.handle(args.exc_type, args.exc_value, args.exc_traceback)

    def handle(self, exc_type: type, exc: BaseException, tb: Any) -> None:
        if issubclass(exc_type, (KeyboardInterrupt, SystemExit)) or sys.is_finalizing():
            return
        kind = error_type(exc_type)
        self.recorded += 1
        try:
            core = self._core()
            if core is not None and hasattr(core, "log_ui_error"):
                core.log_ui_error(kind, error_frames(tb))
        except BaseException:
            pass  # reporting must never raise itself
        now = time.monotonic()
        if self._show is not None and now - self._last_message >= MESSAGE_INTERVAL_S:
            self._last_message = now
            try:
                self._show(MESSAGE.format(kind=kind.rsplit(".", 1)[-1]))
            except BaseException:
                pass


def show_on_gui_thread(text: str) -> None:
    """Czech error message on the GUI thread, also when called from a worker.

    Only while the application's main loop runs: during start-up, shutdown or
    after the application object is gone, calling into wx could itself crash
    the process; the error is in the log either way."""
    import wx

    app = wx.GetApp()
    if app is None or not app.IsMainLoopRunning():
        return

    def show() -> None:
        current = wx.GetApp()
        if current is not None and current.IsMainLoopRunning():
            wx.MessageBox(text, "Neočekávaná chyba", wx.OK | wx.ICON_ERROR, current.GetTopWindow())

    if threading.current_thread() is threading.main_thread():
        show()
    else:
        wx.CallAfter(show)
