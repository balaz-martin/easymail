"""Test isolation (specification section 18.1).

Runs before any test module is imported, so neither the Python UI nor the Rust
core can touch the user's real data directory or OS credential store:

* ``EASYMAIL_DATA_DIR`` points to a throwaway directory (database, session file).
* ``EASYMAIL_SECRET_STORE=memory`` makes the Rust core use an in-process store
  instead of Windows Credential Manager / Secret Service.
"""

import os
import shutil
import tempfile

_TEST_DATA_DIR = tempfile.mkdtemp(prefix="easymail-pytest-")
os.environ["EASYMAIL_DATA_DIR"] = _TEST_DATA_DIR
os.environ["EASYMAIL_SECRET_STORE"] = "memory"


def pytest_sessionfinish(session, exitstatus):
    shutil.rmtree(_TEST_DATA_DIR, ignore_errors=True)
