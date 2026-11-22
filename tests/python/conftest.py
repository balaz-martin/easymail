"""Test isolation (specification section 18.1).

Runs before any test module is imported, so neither the Python UI nor the Rust
core can touch the user's real data directory or OS credential store:

* ``EASYMAIL_DATA_DIR`` points to a throwaway directory (database, session file).
* ``EASYMAIL_SECRET_STORE=memory`` makes the Rust core use an in-process store
  instead of Windows Credential Manager / Secret Service.

It also closes the windows each test module leaves behind (see
``_close_module_windows``).
"""

import contextlib
import os
import shutil
import sys
import tempfile

import pytest

_TEST_DATA_DIR = tempfile.mkdtemp(prefix="easymail-pytest-")
os.environ["EASYMAIL_DATA_DIR"] = _TEST_DATA_DIR
os.environ["EASYMAIL_SECRET_STORE"] = "memory"


@contextlib.contextmanager
def _no_modal_dialogs():
    """Make every modal entry point return "cancel" at once. Used only while
    windows are torn down, so leftover queued work can never block the run."""
    import wx
    import wx.adv

    patched = []

    def patch(owner, name, value):
        if name in vars(owner):
            patched.append((owner, name, vars(owner)[name]))
            setattr(owner, name, value)

    cancel = lambda *a, **k: wx.ID_CANCEL  # noqa: E731
    patch(wx.Dialog, "ShowModal", cancel)
    for obj in vars(wx).values():
        if isinstance(obj, type) and issubclass(obj, wx.Dialog):
            patch(obj, "ShowModal", cancel)
    patch(wx, "MessageBox", lambda *a, **k: wx.CANCEL)
    patch(wx.adv.Wizard, "RunWizard", lambda *a, **k: False)
    try:
        yield
    finally:
        for owner, name, value in reversed(patched):
            setattr(owner, name, value)


def _close_module_windows() -> None:
    """Destroy the top-level windows left by a module and let wx delete them.

    Tests never run the event loop, so windows they create are otherwise
    never deleted; they pile up across modules and wx warns
    ("UnregisterClass failed") at process exit. Queued ``CallAfter`` work of
    those windows is dropped first; one idle pass then performs the pending
    deletions.
    """
    import wx

    app = wx.App.Get()
    if app is None:
        return
    with _no_modal_dialogs():
        for win in list(wx.GetTopLevelWindows()):
            try:
                if not win.IsBeingDeleted():
                    win.Destroy()
            except RuntimeError:
                pass  # C++ object already gone
        app.DeletePendingEvents()
        loop = wx.GUIEventLoop()
        with wx.EventLoopActivator(loop):
            loop.ProcessIdle()


@pytest.fixture(autouse=True)
def _close_windows_after_module(request):
    # Autouse fixtures are set up first, so this teardown runs after the test's
    # other function fixtures (which may destroy their own windows) and before
    # the module's wx.App fixture.
    yield
    items = request.session.items
    index = items.index(request.node)
    last_in_module = index + 1 == len(items) or items[index + 1].module is not request.node.module
    if last_in_module and "wx" in sys.modules:
        _close_module_windows()


def pytest_sessionfinish(session, exitstatus):
    shutil.rmtree(_TEST_DATA_DIR, ignore_errors=True)
