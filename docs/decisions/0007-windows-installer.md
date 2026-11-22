# 0007 — Windows installer: Inno Setup, PyInstaller, signing

* Status: accepted (project owner chose Inno Setup, 2026-11-21); signing
  certificate still to be obtained
* Specification: §19, §24

## Decision

* **Inno Setup 6** builds the installer (`packaging/windows/easymail.iss`),
  Czech wizard. Its standard Win32 dialogs work with screen readers and the
  keyboard; this still has to be confirmed in the accessibility matrix.
* **PyInstaller** (one folder, no console) freezes Python, wxPython and the
  release build of the Rust extension (`packaging/windows/easymail.spec`).
  The build runs in a clean virtual environment created from
  `requirements-dev.lock` (hashes checked), never in a developer venv.
* **Per-user installation by default** (`%LOCALAPPDATA%\Programs\EasyMail`, no
  administrator rights); the wizard offers an installation for all users.
  Fixed `AppId` so later versions install over earlier ones; running
  instances are closed through the Restart Manager.
* **Uninstallation asks whether to delete the local data** (default: keep).
  If yes, `EasyMail.exe --remove-local-data` removes the account secrets and
  OAuth grants from the Credential Manager, the database key, and the known
  files of the data folder (database, backups, logs, session). Unknown files
  are left alone; mail on the servers is not touched. Silent uninstallation
  keeps the data unless `/DELETEDATA=1` is given.
* **Signing** is one configuration of `scripts/build-installer.ps1`
  (`-CertificateFile` or `-Thumbprint`): `signtool` signs `EasyMail.exe`, the
  Rust extension, the setup and the uninstaller, with an RFC 3161 timestamp.
  Without a certificate the build is labelled "nepodepsaný předběžný build"
  and must not be distributed (§19).

## Certificate options (open)

| Option | Cost | Notes |
|---|---|---|
| Azure Artifact Signing (Trusted Signing) | about 10 USD / month | identity validation; availability for individuals depends on the country |
| SignPath Foundation | free | only for open-source projects with a public repository and CI builds |
| OV / EV certificate from a CA | about 200–500 EUR / year | key on a hardware token or cloud HSM |

Until then `scripts/new-test-signing-cert.ps1` creates an untrusted test
certificate (file only, 30 days) to test the signing step.

## Consequences

* `scripts/test-installer.ps1` installs, starts and uninstalls the built
  installer silently for the current user and checks every step, with a
  temporary data folder and in-memory secrets.
* An installation for all users removes only the data of the user who uninstalls.
* No automatic updates: a new version is installed with a new signed installer (§19).
