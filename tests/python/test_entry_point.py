"""Smoke test for application entry point, packaging, and lifecycle."""

import pytest
import wx

from easymail.app import EasyMailApp


@pytest.fixture(scope="module")
def wx_app():
    # Destroy the app this module created, like the other modules: queued
    # CallAfter work of destroyed windows must not leak into later modules.
    app = wx.App.Get()
    created = app is None
    if created:
        app = wx.App()
    yield app
    if created:
        app.Destroy()


def test_package_imports():
    """Verify that easymail and easymail.__main__ can be cleanly imported."""
    import easymail
    import easymail.__main__

    assert hasattr(easymail, "EasyMailApp")
    assert hasattr(easymail, "main")
    assert callable(easymail.__main__.main)


def test_app_lifecycle_initialization_and_shutdown():
    app = EasyMailApp(False)
    assert app.GetAppName() == "EasyMail"
    assert app.main_window is not None
    assert app.main_window.GetName() == "EasyMail" or app.main_window.GetTitle() == "EasyMail"

    # Verify shutdown logic
    app.OnExit()
    assert app.core is None
    import sys
    assert sys.excepthook != app.crash_reporter.handle, "error hooks are removed on exit"
    app.main_window.Destroy()
    # Destroy the application object here: left to the garbage collector, it
    # would tear down the wx.App of a later test module when it is collected.
    app.Destroy()
