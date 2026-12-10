"""EasyMail desktop email client package."""

#: Product version (project owner: 1.0 line; the first release is the unsigned
#: preview 1.0.0-beta.1, then 1.0.0-beta.2). PEP 440 form, same as pyproject.toml. Single source for the UI.
__version__ = "1.0.0b2"

from easymail.app import EasyMailApp, main

__all__ = ["EasyMailApp", "main"]
