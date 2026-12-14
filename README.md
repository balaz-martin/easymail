# EasyMail

Accessible desktop e-mail client for Windows 11 and Linux, built for full
keyboard operation, screen readers (NVDA, JAWS, Narrator, Orca) and Braille
displays. The user interface is Czech (`cs-CZ`).

*Přístupný poštovní klient pro Windows a Linux: celý ovladatelný z klávesnice,
s podporou odečítačů obrazovky a braillských řádků. Rozhraní je česky.*

Source code: <https://github.com/balaz-martin/easymail> · Licence: [GPL-3.0-or-later](LICENSE)

> **Status: preview release 1.0.0-beta.2 for Windows** ([release
> notes](docs/releases/v1.0.0-beta.2.md), [changelog](CHANGELOG.md)). Not a
> stable release: the installer is **unsigned** (no code-signing certificate
> yet). Accessibility is tested with NVDA and JAWS on Windows 11 and with Orca on
> Fedora 43; Narrator and Braille displays are not verified yet. Linux: no package in this release (DEB packages and a package
> repository are planned, [ADR 0016](docs/decisions/0016-linux-deb-and-package-repository.md)).
> See [docs/product-requirements.md](docs/product-requirements.md) for what is
> implemented and what is missing.

The normative specification is
[EasyMail_Aider_AI_Implementation_Specification.md](EasyMail_Aider_AI_Implementation_Specification.md).

## Features

* **IMAP, POP3 and SMTP over TLS** (implicit TLS or STARTTLS, certificates always
  validated, no downgrade); POP3 keeps messages on the server. Unencrypted
  connections exist only for testing and only after an explicit warning
  ([ADR 0011](docs/decisions/0011-pop3-and-unencrypted-test-connections.md)).
  Passwords or app passwords from the OS credential store, OAuth 2
  (PKCE, system browser) for Gmail and Microsoft 365. Release builds carry a
  Google registration that Google has not verified yet: Gmail works only for
  accounts the publisher has added as test users (at most 100). To be added,
  open a [GitHub issue](https://github.com/balaz-martin/easymail/issues)
  (the address in it is public). Gmail also works with a Google app password
  instead ([ADR 0017](docs/decisions/0017-gmail-app-password.md)).
  Microsoft has no registration yet
  ([ADR 0003](docs/decisions/0003-oauth2-gmail-microsoft.md)).
* **Encrypted local storage:** SQLCipher database with full-text search (FTS5);
  its random key lives in the OS credential store.
* **Large mailboxes:** folders with 100,000 messages open page by page; only new
  headers are downloaded, read / star changes and deletions made on other devices
  are picked up at every sync.
* **Messages:** read, star, move, copy, delete (to Trash) and permanent delete;
  folders can be created, renamed and deleted; rules move, mark or star new mail.
* **Moving accounts:** account settings (servers, ports, security, login name, never passwords or tokens) can be exported and imported with a preview ([ADR 0012](docs/decisions/0012-account-settings-export-import.md)).
* **Durable outbox:** every message is stored before sending; undo-send window;
  a message whose delivery is unknown is never resent automatically.
* **Offline mode:** stored mail stays readable, changes wait for the connection
  and are applied with conflict detection.
* **Plain text by default:** no remote content is ever loaded automatically;
  links show their real destination and suspicious ones are explained.
* **Accessibility first:** every control has a name, role and state; message
  states are spelled out (“Nepřečteno, s hvězdičkou, s přílohou”); the columns
  of the message list and their spoken order can be chosen (context menu,
  Sloupce); compact rows for Braille displays; single-letter shortcuts are off by
  default and every shortcut can be changed.
* **At home on Linux:** Ctrl+Q quits, the left Alt key opens the menu bar,
  Settings are in the Edit menu ([ADR 0015](docs/decisions/0015-linux-desktop-conventions.md));
  Windows keeps its own conventions.

## Installation

### Windows

Download `EasyMail-1.0.0b2-setup.exe` from the
[releases](https://github.com/balaz-martin/easymail/releases), or build it
yourself (below). The installer is a standard Inno Setup wizard in Czech,
installs per user without administrator rights and shows the licence before
installing. It is not signed yet, so Windows SmartScreen warns about an
unknown publisher (“Další informace” → “Přesto spustit”); compare the SHA-256
from the release notes first.

### Linux (Fedora 43, Ubuntu 26.04 / 24.04)

EasyMail runs on Fedora 43 (tested on real hardware, also with Orca; [run
record](docs/test-runs/2026-11-fedora43.md)). The folder tree, the message
list and the tables are native GTK controls there, so Orca reads them
([ADR 0013](docs/decisions/0013-native-gtk-lists-for-orca.md)). Full guide in
Czech, including troubleshooting and removal: **[docs/linux.md](docs/linux.md)**.
Manual test checklist for real hardware:
[docs/linux-test-protocol.md](docs/linux-test-protocol.md).

**Fedora: RPM package** (unsigned preview build, [ADR 0014](docs/decisions/0014-fedora-rpm.md),
[docs/linux.md](docs/linux.md) chapter 12):

```bash
scripts/build-rpm.sh --deps                       # lists missing build packages (sudo dnf install ...)
scripts/build-rpm.sh                              # -> target/rpm/RPMS/x86_64/easymail-*.rpm
sudo dnf install target/rpm/RPMS/x86_64/easymail-*.rpm
easymail                                          # or from the applications menu
```

There is no DEB or Flatpak package yet; DEB packages for Ubuntu and a package
repository are planned ([ADR 0016](docs/decisions/0016-linux-deb-and-package-repository.md)).
**From the source tree** (any
supported distribution, development and testing):

```bash
git clone https://github.com/balaz-martin/easymail.git
cd easymail
scripts/linux-setup.sh                         # system packages (sudo), Rust, .venv-linux, build
scripts/linux-run.sh --check                   # environment check (Secret Service, wxPython, Orca, ...)
scripts/linux-test.sh                          # all automated tests
scripts/linux-run.sh --data ~/.easymail-test   # start with a separate data directory
```

Needs a desktop session with a Secret Service (GNOME Keyring or KWallet);
EasyMail does not start without it and never stores secrets in files.

## Supported platforms

| Platform | Status |
|---|---|
| Windows 11 x64 | Development platform; tests run here. |
| Fedora 43 x86-64 | Runs: built and tested on real hardware (2026-11-29, MATE / X11, Python 3.14, wxPython 4.2.4 / wxWidgets 3.2.8 from Fedora, Orca 49.7); automated tests pass; Orca and keyboard checked by the project owner ([run record](docs/test-runs/2026-11-fedora43.md)). |
| Ubuntu 26.04 LTS / 24.04 LTS x86-64 | Same scripts ([docs/linux.md](docs/linux.md)); not yet run on real hardware. Ubuntu 24.04 is the reference distribution of the specification. |

## Architecture in one paragraph

A Rust core (IMAP, SMTP, MIME, storage, rules, outbox) runs one Tokio runtime
and is exposed to Python through a small PyO3 facade. The wxPython UI only
presents data and sends commands; it never touches SQL, network or
cryptography. All local data lives in a SQLCipher-encrypted database whose
random key is kept in the OS credential store. Details:
[docs/architecture.md](docs/architecture.md).

## Build and run (development, Windows)

On Linux use the scripts above ([docs/linux.md](docs/linux.md)).

Prerequisites: Rust 1.85+ (edition 2024; developed with 1.99), Python **3.12**
(the tested version; PyO3 0.29), a C toolchain (SQLCipher and OpenSSL are compiled from source).

```powershell
git clone https://github.com/balaz-martin/easymail.git
cd easymail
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

Windows installer (Inno Setup 6 and PyInstaller; see
[docs/decisions/0007-windows-installer.md](docs/decisions/0007-windows-installer.md)):

```powershell
scripts\build-installer.ps1          # target\installer\EasyMail-<version>-setup.exe
```

## Where data is stored

* Windows: `%LOCALAPPDATA%\EasyMail` (database `easymail.db`, encrypted backups in `backups\`).
* Linux: `~/.easymail` (database, `backups/`).
* Logs: `logs\easymail.log` in the same directory, rotated at 1 MiB, at most
  5 older files. They contain event types, states, error codes and shortened
  account names, never passwords, tokens, subjects, bodies or addresses.
* `EASYMAIL_DATA_DIR` overrides the location.
* The database key and account credentials are only in the OS credential store
  (Windows Credential Manager, Linux Secret Service). **Losing that key makes the
  local cache unreadable;** mail on the server is not affected.

## Contributing and reporting problems

Bugs and suggestions: [GitHub issues](https://github.com/balaz-martin/easymail/issues).
Security problems are reported privately, never in a public issue: see
[SECURITY.md](SECURITY.md). How to contribute: [CONTRIBUTING.md](CONTRIBUTING.md).

## Documents

* [Linux: installation, running, testing](docs/linux.md), [test protocol](docs/linux-test-protocol.md) and [test run records](docs/test-runs/)
* [Product requirements and status](docs/product-requirements.md)
* [Architecture](docs/architecture.md)
* [Threat model](docs/threat-model.md)
* [Accessibility test plan](docs/accessibility-test-plan.md)
* [Protocol behaviour](docs/protocol-behavior.md)
* [Database schema](docs/database-schema.md)
* [Release checklist](docs/release-checklist.md), [changelog](CHANGELOG.md), [release notes](docs/releases/)
* [Performance](docs/performance.md)
* [Decisions (ADR)](docs/decisions/)
* [Security policy](SECURITY.md), [Contributing](CONTRIBUTING.md)

## Licence

Copyright © 2026 Martin Baláž.

EasyMail is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version.

EasyMail is distributed in the hope that it will be useful, but WITHOUT ANY
WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A
PARTICULAR PURPOSE. See the [GNU General Public License](LICENSE) for more details.

Third-party components keep their own licences (wxPython / wxWidgets: wxWindows
Library Licence; Python: PSF License; SQLCipher: BSD; OpenSSL 3: Apache 2.0;
Rust crates: mostly MIT / Apache 2.0). OpenSSL's Apache 2.0 licence is why the
GPL version is 3: it is not compatible with GPL version 2.
