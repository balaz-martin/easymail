# EasyMail

Accessible desktop e-mail client for Windows 11 and Linux, built for full
keyboard operation, screen readers (NVDA, JAWS, Narrator, Orca) and Braille
displays. The user interface is Czech (`cs-CZ`).

> **Status: version 1.0, not released yet.** Not ready for everyday use. The Windows
> installer is built unsigned (no code-signing certificate yet), and no
> screen-reader acceptance tests have been completed. See [docs/product-requirements.md](docs/product-requirements.md) for what
> is implemented and what is missing.

The normative specification is
[EasyMail_Aider_AI_Implementation_Specification.md](EasyMail_Aider_AI_Implementation_Specification.md).

## Supported platforms

| Platform | Status |
|---|---|
| Windows 11 x64 | Development platform; tests run here. |
| Ubuntu 24.04 LTS x86-64, current Fedora x86-64 | Targeted; not yet built or tested. |

## Architecture in one paragraph

A Rust core (IMAP, SMTP, MIME, storage, rules, outbox) runs one Tokio runtime
and is exposed to Python through a small PyO3 facade. The wxPython UI only
presents data and sends commands; it never touches SQL, network or
cryptography. All local data lives in a SQLCipher-encrypted database whose
random key is kept in the OS credential store. Details:
[docs/architecture.md](docs/architecture.md).

## Build and run (development)

Prerequisites: Rust 1.85+ (edition 2024; developed with 1.99), Python **3.12**
(the tested version; PyO3 0.29), a C toolchain (SQLCipher and OpenSSL are compiled from source).

```powershell
python3.12 -m venv .venv
.venv\Scripts\python.exe -m pip install --require-hashes -r requirements-dev.lock
$env:PYO3_PYTHON = "$PWD\.venv\Scripts\python.exe"
$env:VIRTUAL_ENV = "$PWD\.venv"; $env:Path = "$PWD\.venv\Scripts;$env:Path"
maturin develop                      # builds the Rust extension into python/easymail
.venv\Scripts\python.exe -m easymail # starts the application
```

Tests and checks (rustfmt, clippy, Rust tests, extension build, ruff, pytest):

```powershell
scripts\check.ps1                    # add -Integration for the tests against GreenMail
```

The Python tests never touch real data: `tests/python/conftest.py` sets
`EASYMAIL_DATA_DIR` to a temporary directory and `EASYMAIL_SECRET_STORE=memory`.

## Where data is stored

* Windows: `%LOCALAPPDATA%\EasyMail` (database `easymail.db`, encrypted backups in `backups\`).
* Linux: `~/.easymail`.
* Logs: `logs\easymail.log` in the same directory, rotated at 1 MiB, at most
  5 older files. They contain event types, states, error codes and shortened
  account names, never passwords, tokens, subjects, bodies or addresses.
* `EASYMAIL_DATA_DIR` overrides the location.
* The database key and account credentials are only in the OS credential store
  (Windows Credential Manager, Linux Secret Service). **Losing that key makes the
  local cache unreadable;** mail on the server is not affected.

## Documents

* [Product requirements and status](docs/product-requirements.md)
* [Architecture](docs/architecture.md)
* [Threat model](docs/threat-model.md)
* [Accessibility test plan](docs/accessibility-test-plan.md)
* [Protocol behaviour](docs/protocol-behavior.md)
* [Database schema](docs/database-schema.md)
* [Release checklist](docs/release-checklist.md)
* [Performance](docs/performance.md)
* [Decisions (ADR)](docs/decisions/)
* [Security policy](SECURITY.md), [Contributing](CONTRIBUTING.md)

© Martin Baláž, 2026.
