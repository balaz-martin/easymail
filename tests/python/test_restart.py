"""Restart to apply a scheduled restore (easymail.restart)."""

import os
import subprocess
import sys

from easymail import restart


def test_command_and_environment_from_sources(monkeypatch):
    monkeypatch.delattr(sys, "frozen", raising=False)
    assert restart.relaunch_command() == [sys.executable, "-m", "easymail"]
    env = restart.relaunch_environment(pid=1234)
    assert env[restart.WAIT_ENV] == "1234"
    root = os.path.dirname(os.path.dirname(os.path.abspath(restart.__file__)))
    assert env["PYTHONPATH"].split(os.pathsep)[0] == root


def test_command_of_the_frozen_build(monkeypatch):
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", "C:/Program Files/EasyMail/EasyMail.exe")
    assert restart.relaunch_command() == ["C:/Program Files/EasyMail/EasyMail.exe"]
    assert restart.relaunch_environment(pid=1)["PYINSTALLER_RESET_ENVIRONMENT"] == "1"


def test_relaunch_starts_a_detached_process(monkeypatch):
    started = {}
    monkeypatch.setattr(restart.subprocess, "Popen", lambda cmd, **kw: started.update(cmd=cmd, **kw))
    assert restart.relaunch()
    assert started["cmd"] == restart.relaunch_command()
    assert started["env"][restart.WAIT_ENV] == str(os.getpid())

    def fail(*a, **k):
        raise OSError("no")

    monkeypatch.setattr(restart.subprocess, "Popen", fail)
    assert restart.relaunch() is False


def test_waits_until_the_previous_instance_exited(monkeypatch):
    monkeypatch.delenv(restart.WAIT_ENV, raising=False)
    assert restart.wait_for_previous_instance()  # a normal start: nothing to wait for

    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(0.5)"])
    try:
        assert restart._process_alive(child.pid)
        monkeypatch.setenv(restart.WAIT_ENV, str(child.pid))
        assert restart.wait_for_previous_instance(timeout=20)
        assert child.poll() is not None
        assert restart.WAIT_ENV not in os.environ  # not inherited by later starts
    finally:
        child.kill()
        child.wait()


def test_gives_up_after_the_timeout(monkeypatch):
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    try:
        monkeypatch.setenv(restart.WAIT_ENV, str(child.pid))
        assert restart.wait_for_previous_instance(timeout=0.3) is False
    finally:
        child.kill()
        child.wait()
