# Contributing

Read the specification
([EasyMail_Aider_AI_Implementation_Specification.md](EasyMail_Aider_AI_Implementation_Specification.md))
first; it is binding. Where code and specification disagree, stop and ask the
project owner instead of choosing one.

## Rules

* **Small, reviewable changes.** One behaviour per change, with its tests.
* **No mock-ups as features.** A menu item or dialog is done only when backend,
  persistence, UI, accessibility, errors and tests are all in place. Menu items
  without a handler are disabled automatically, and `tests/python/test_menu_coverage.py`
  fails when an enabled menu action has no handler.
* **Layers:** domain, protocol, storage and security logic belong in Rust; Python
  is presentation only. The GUI thread never waits for network, database or parsing.
* **Server first:** operations on mail (move, delete, flags) change the local cache
  only after the server confirmed them.
* **Every bug fix has a regression test.** Security-relevant behaviour needs
  negative tests that prove unsafe input is rejected.
* **Accessibility:** every control has a name and label, a logical tab order and
  keyboard access; state is never shown by colour or icon alone.
  Lists and trees use `report_list_class()` / `folder_tree_class()` from
  `easymail.ui.a11y_controls`, never `wx.ListCtrl` / `wx.TreeCtrl` directly: on Linux those
  are not readable by Orca (ADR 0013). A field's label is the `wx.StaticText` created just before it.
* **Decisions** that change architecture, data formats, security or send/delete
  semantics need the owner's approval and an ADR in `docs/decisions/`.
* **Dependencies** need a reason and a check of licence, maintenance and security.
* Never commit secrets, real accounts or real messages. Use synthetic test data.

## Tests and checks

```powershell
scripts\check.ps1                 # rustfmt, clippy -D warnings, cargo test, maturin develop, ruff, pytest
scripts\check.ps1 -Integration    # plus the GreenMail integration tests
```

On Linux: `scripts/linux-test.sh` (same steps, plus the real Secret Service; see [docs/linux.md](docs/linux.md)).

* Formatting: `cargo fmt --all` (`rustfmt.toml`); Rust lints: workspace
  `[workspace.lints]` in `Cargo.toml`, clippy must pass with `-D warnings`.
* Python lint: ruff (`[tool.ruff]` in `pyproject.toml`).
* Dependency audit: `scripts\check.ps1 -Audit` (`cargo install cargo-audit --locked` once).
  A known vulnerability fails the check.
* Python dependencies are pinned with hashes in `requirements-dev.lock`
  (`pip install --require-hashes -r requirements-dev.lock`). After changing
  `pyproject.toml`, regenerate it with `scripts\lock-python.ps1`, which only
  takes releases at least 14 days old. Rust dependencies are pinned in `Cargo.lock`.
  An exception to the 14 days is a security fix: `rusqlite 0.42.0` /
  `libsqlite3-sys 0.40.0` (11 days old on 2026-11-22) was taken because only it
  ships the patched SQLCipher 4.20 / SQLite 3.54.1 (RUSTSEC-2026-0459, -0502).
* Upgrading SQLCipher: a database made by the previous release must still
  open. Make one with the previous storage code (`make_compat_db` example, test
  key 32 × 0x07) and run `cargo test -p easymail-storage --test compat -- --ignored`
  with `EASYMAIL_COMPAT_DB` pointing to it.

### Integration tests (real IMAP/SMTP over TLS)

`crates/easymail-core/tests/greenmail.rs` runs the core against a local
GreenMail server: TLS and host-name validation, flags, move, copy, delete to
Trash, permanent delete (other messages untouched), sending over SMTPS and
STARTTLS, refused STARTTLS (no credentials sent), XOAUTH2, servers without
MOVE / UIDPLUS, a connection lost after `UID MOVE` (`imap.result_unknown`) and
after DATA (`DELIVERY_UNKNOWN`, never resent), and the check in the Sent
folder. Every result is checked with a second, independent IMAP client; small
front ends inside the test provide STARTTLS, hide capabilities or cut the
connection at a chosen moment.

```powershell
scripts\integration-server.ps1          # downloads GreenMail + portable JRE into target\it-tools,
                                        # creates a test CA, starts the server
$env:EASYMAIL_TEST_CA_PEM   = "$PWD\target\it-tools\tls\ca.pem"
$env:EASYMAIL_IT_SERVER_P12 = "$PWD\target\it-tools\tls\server.p12"
cargo test -p easymail-core --features integration-tests --test greenmail
scripts\integration-server.ps1 -Stop
```

On Linux: `scripts/integration-server.sh` (`--stop` to stop); with Docker:
`docker compose -f tests/integration/docker-compose.yml up -d`.
TLS stays fully validated: only builds with the `integration-tests` feature can
trust the test CA. Never enable that feature for a build you ship.

### Windows installer

Inno Setup 6 (`ISCC.exe` on the PATH, or a portable copy in
`target\tools\innosetup`) and the Windows SDK (`signtool`) are needed.

```powershell
scripts\build-installer.ps1                       # unsigned pre-release build -> target\installer
scripts\new-test-signing-cert.ps1                 # untrusted test certificate (signing step only)
$env:EASYMAIL_SIGN_PASSWORD = Get-Content target\signing\test-codesign.password
scripts\build-installer.ps1 -CertificateFile target\signing\test-codesign.pfx -NoTimestamp
scripts\test-installer.ps1                        # install, start, uninstall (temporary data only)
```

A release is signed with the real certificate (`-Thumbprint` or
`-CertificateFile`, with timestamp); see ADR 0007.

### Fedora RPM

Native package on the system Python and wxPython (ADR 0014); details in
[docs/linux.md](docs/linux.md), chapter 12.

```bash
scripts/build-rpm.sh --deps        # build packages still missing (sudo dnf install ...)
scripts/build-rpm.sh               # from the last commit -> target/rpm/RPMS/x86_64
scripts/build-rpm.sh --worktree    # test build with uncommitted changes (release ".dirty")
```

A new version needs a `<release>` entry in
`packaging/linux/io.github.balaz_martin.EasyMail.metainfo.xml`
(`tests/python/test_linux_packaging.py` checks it). The RPM is unsigned
until a GPG key exists; do not distribute it.

UI tests must not pump the wx event loop (`wx.Yield`): the first-run account
wizard is modal and would block the run. Run worker threads and `CallAfter`
inline through a stub (see `run_inline` in the tests) instead.

## Commit messages

Czech, imperative, with a type prefix (`feat:`, `fix:`, `test:`, `docs:`, `chore:`),
as in the existing history.

## Licence of contributions

EasyMail is licensed under GPL-3.0-or-later (see `LICENSE` and ADR 0009). By
submitting a contribution you agree that it is published under the same licence.
New dependencies must have a licence compatible with GPL version 3.
