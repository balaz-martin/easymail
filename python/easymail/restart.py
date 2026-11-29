"""Restart of the application, used to apply a scheduled restore of a backup
at once (§5.5, §27.4 Úložiště).

The running instance shuts the core down (the database is closed) and starts
a new process with ``EASYMAIL_WAIT_PID`` set. The new process first waits
until the old one has exited, because the restore renames the database file,
which Windows does not allow while another process still has it open.
"""

import os
import subprocess
import sys
import time
from typing import Dict, List, Optional

WAIT_ENV = "EASYMAIL_WAIT_PID"
WAIT_SECONDS = 30.0


def relaunch_command() -> List[str]:
    """The command that starts EasyMail again: the frozen EasyMail.exe, or
    ``python -m easymail`` when run from the sources."""
    if getattr(sys, "frozen", False):
        return [sys.executable]
    return [sys.executable, "-m", "easymail"]


def relaunch_environment(pid: Optional[int] = None) -> Dict[str, str]:
    env = dict(os.environ)
    env[WAIT_ENV] = str(os.getpid() if pid is None else pid)
    if getattr(sys, "frozen", False):
        # A new, independent instance, not a child sharing the bootloader's state.
        env["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
    else:
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        env["PYTHONPATH"] = os.pathsep.join(p for p in (root, env.get("PYTHONPATH", "")) if p)
    return env


def relaunch() -> bool:
    """Start the new instance; False when it could not be started."""
    kwargs = {"env": relaunch_environment(), "close_fds": True}
    if sys.platform == "win32":
        kwargs["creationflags"] = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
    else:
        kwargs["start_new_session"] = True
    try:
        subprocess.Popen(relaunch_command(), **kwargs)  # noqa: S603 - our own executable
        return True
    except OSError:
        return False


def _process_alive(pid: int) -> bool:
    if sys.platform == "win32":
        import ctypes

        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE
        if not handle:
            return False
        try:
            return kernel32.WaitForSingleObject(handle, 0) == 0x00000102  # WAIT_TIMEOUT
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    # Linux: a process that has exited stays a zombie until its parent reaps
    # it, and kill(pid, 0) still succeeds for it. It is no longer running.
    try:
        with open(f"/proc/{pid}/stat", "rb") as f:
            state = f.read().rsplit(b")", 1)[1].split()[0]
        return state not in (b"Z", b"X")
    except (OSError, IndexError):
        return True


def wait_for_previous_instance(timeout: float = WAIT_SECONDS) -> bool:
    """When started by a restart, wait (bounded) until the previous instance
    has exited. True when there was nothing to wait for or it exited."""
    raw = os.environ.pop(WAIT_ENV, "")
    try:
        pid = int(raw)
    except ValueError:
        return True
    if pid <= 0 or pid == os.getpid():
        return True
    deadline = time.monotonic() + timeout
    while _process_alive(pid):
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.1)
    return True
