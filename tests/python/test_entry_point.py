"""Smoke test for application entry point and lifecycle."""

import pytest
import wx

from easymail.app import EasyMailApp


@pytest.fixture(scope="module")
def wx_app():
    app = wx.App.Get()
    if app is None:
        app = wx.App()
    yield app


def test_app_lifecycle_initialization_and_shutdown():
    app = EasyMailApp(False)
    assert app.GetAppName() == "EasyMail"
    assert app.main_window is not None
    assert app.main_window.GetName() == "EasyMail" or app.main_window.GetTitle() == "EasyMail 3.0"

    # Verify shutdown logic
    app.OnExit()
    assert app.core is None
    app.main_window.Destroy()
