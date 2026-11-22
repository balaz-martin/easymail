"""Unexpected errors are logged without personal data and announced (§16)."""

import os
import sys
import time

import easymail.easymail_python as em
from easymail.crash_report import CrashReporter, error_frames, error_type


def raise_with_secret():
    subject = "Tajná nabídka pro jan.novak@firma.cz"
    raise KeyError(subject)


def caught():
    try:
        raise_with_secret()
    except KeyError:
        return sys.exc_info()


class Core:
    def __init__(self):
        self.logged = []

    def log_ui_error(self, kind, frames):
        self.logged.append((kind, frames))


def test_only_type_and_code_locations_are_reported_and_messages_are_rate_limited():
    core, shown = Core(), []
    reporter = CrashReporter(lambda: core, shown.append)
    for _ in range(3):
        reporter.handle(*caught())
    kind, frames = core.logged[0]
    assert kind == "KeyError"
    assert frames[-1] == "test_crash_report.py:13:raise_with_secret"
    assert all("Tajná" not in f and "@" not in f and os.sep not in f for f in frames)
    assert len(core.logged) == 3, "every error is logged"
    assert len(shown) == 1, "one message, not a flood"
    assert "neočekávaná chyba (KeyError)" in shown[0] and "Diagnostické informace" in shown[0]


def test_reporting_never_raises_and_ignores_exit_requests():
    class Failing:
        def log_ui_error(self, *_):
            raise RuntimeError("log down")

    reporter = CrashReporter(lambda: Failing(), lambda _t: (_ for _ in ()).throw(RuntimeError("no ui")))
    reporter.handle(*caught())  # must not raise
    reporter.handle(SystemExit, SystemExit(0), None)
    assert reporter.recorded == 1
    assert error_type(em.EasyMailCorePy) .endswith("EasyMailCorePy")
    assert error_frames(None) == []


def test_core_writes_the_ui_error_to_the_log_file():
    core = em.EasyMailCorePy()  # file database in the test data directory (conftest)
    core.start()
    try:
        _, _, tb = caught()
        core.log_ui_error("KeyError", error_frames(tb) + ["C:\\Users\\jan\\x.py:1:f", "bad\nline"])
        log = os.path.join(os.environ["EASYMAIL_DATA_DIR"], "logs", "easymail.log")
        deadline = time.time() + 5
        text = ""
        while time.time() < deadline and "ui.unhandled_exception" not in text:
            text = open(log, encoding="utf-8").read()
        line = [ln for ln in text.splitlines() if "ui.unhandled_exception" in ln][-1]
        assert '"error_type":"KeyError"' in line and "raise_with_secret" in line
        assert "Tajná" not in line and "\\\\Users" not in line and "\\n" not in line, line
    finally:
        core.shutdown(2000)
