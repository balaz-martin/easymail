"""Sounds of the application (new mail).

Windows plays the user's sound scheme (`MailBeep` is "New Mail Notification"),
so the sound follows the system settings and the system volume. On Linux the
freedesktop sound theme is used through `canberra-gtk-play` when installed,
otherwise the terminal bell. Playing never blocks the GUI thread and never
raises: a missing sound must not disturb reading mail.
"""

import shutil
import subprocess
import sys

import wx

#: Setting value → Windows sound alias / freedesktop sound id.
_WINDOWS_ALIAS = {"mail": "MailBeep", "notify": "SystemNotification"}
_FREEDESKTOP_ID = {"mail": "message-new-email", "notify": "dialog-information"}


def play(kind: str = "mail") -> bool:
    """Play the sound asynchronously; True when a sound was started."""
    try:
        if kind != "beep" and sys.platform == "win32":
            import winsound

            winsound.PlaySound(_WINDOWS_ALIAS.get(kind, "MailBeep"), winsound.SND_ALIAS | winsound.SND_ASYNC)
            return True
        if kind != "beep" and shutil.which("canberra-gtk-play"):
            subprocess.Popen(
                ["canberra-gtk-play", "-i", _FREEDESKTOP_ID.get(kind, "message-new-email")],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return True
        wx.Bell()
        return True
    except Exception:
        return False
