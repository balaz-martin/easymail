# Release checklist

Normative source: specification §24. A release may be called stable only when
every item is checked. Current state for 1.0 is marked.

- [ ] Clean build from the documented environment (Windows: done for development; Linux: Fedora 43 built and run on real hardware 2026-11-29, see [test-runs/2026-11-fedora43.md](test-runs/2026-11-fedora43.md); Ubuntu 26.04 / 24.04 pending; record runs with [linux-test-protocol.md](linux-test-protocol.md))
- [x] Dependencies pinned (Cargo.lock, requirements-dev.lock with hashes) and audited: `scripts\check.ps1 -Audit` (cargo audit, pip-audit); 2026-11-22: no known vulnerabilities; notices: `chrono` and the Linux secret-service crates (`zbus_names`, `zvariant`) are unmaintained
- [x] Database encryption verified at start (SQLCipher cipher check, FTS5 check)
- [x] Backup / restore tested (automated: encrypted backup opened and verified)
- [ ] No secrets in logs, configuration or crash reports (automated tests for log lines and the diagnostic report; review of crash reports pending)
- [x] IMAP UIDVALIDITY change, folder removal and rename tested (automated, scripted server)
- [ ] Reconnect and offline conflicts tested against a controlled server (lost connection during MOVE / after DATA, offline read/star changes applied when online: done; conflicting changes by another client while offline: not yet)
- [x] SMTP timeout after DATA → `DELIVERY_UNKNOWN`, never auto-retried (automated)
- [x] SMTP / IMAP integration tests against a controlled TLS test server (GreenMail: TLS, STARTTLS, XOAUTH2, flags, move, copy, Trash, permanent delete, no MOVE/UIDPLUS, lost connection after MOVE and after DATA, send, check in Sent)
- [x] Drafts survive an application restart (automated)
- [x] MIME limits and malicious file names tested (automated)
- [x] TLS failures are never bypassed (no code path exists; negative tests)
- [x] All primary workflows completed by keyboard (Windows 11 and Fedora 43, project owner)
- [ ] Accessibility verified against the matrix ([accessibility-test-plan.md](accessibility-test-plan.md)): NVDA, JAWS (Windows 11) and Orca (Fedora 43) passed; Narrator not run
- [ ] Braille output contains states and labels (manual run pending)
- [ ] Performance targets measured on the reference machine (§10.5) — measured and met on the development PC, see [performance.md](performance.md); reference PC not defined yet
- [ ] Migration from the previous version and rollback tested (database of the previous storage code, SQLCipher 4.5.3, opens with the current one, SQLCipher 4.20: `crates/easymail-storage/tests/compat.rs`; rollback of the application version: not tested)
- [ ] Installer and uninstaller exist and are accessible (Inno Setup installer and automated install/start/uninstall test: done; screen-reader run of the wizard: pending; Fedora: RPM built with `scripts/build-rpm.sh`, installed with `dnf` and started 2026-11-29, unsigned, ADR 0014; Ubuntu DEB: pending)
- [ ] Release artifacts signed and signatures verified (signing step built and tested with a test certificate; real certificate: missing, ADR 0007)
- [ ] Documentation, changelog and known limitations published (for the previews 1.0.0-beta.1 and 1.0.0-beta.2, Windows only, unsigned: [CHANGELOG.md](../CHANGELOG.md), [releases/v1.0.0-beta.2.md](releases/v1.0.0-beta.2.md); Linux DEB / repository planned: ADR 0016)

## Build steps (to be completed with packaging)

1. Pin toolchains (Rust, Python 3.12, maturin) and record versions.
2. `cargo test --workspace`, the GreenMail integration tests (see CONTRIBUTING), `maturin build --release`, `pytest -q`.
3. Build the installer: `scripts\build-installer.ps1 -Thumbprint <certificate>` (Windows) / `scripts/build-rpm.sh` (Fedora; sign the RPM) / package (Ubuntu).
4. `scripts\test-installer.ps1`, verify signatures, run the accessibility matrix on the built artifact.
5. Back up a test profile, install over the previous version, check migration and rollback.
