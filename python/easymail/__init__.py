"""EasyMail desktop email client package."""

#: Product version (decided by the project owner: 1.0). Single source for the UI.
__version__ = "1.0"

from easymail.app import EasyMailApp, main

__all__ = ["EasyMailApp", "main"]
