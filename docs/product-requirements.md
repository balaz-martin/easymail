# Product requirements and status

The requirements are the specification
([EasyMail_Aider_AI_Implementation_Specification.md](../EasyMail_Aider_AI_Implementation_Specification.md)).
This page records **what the code does today** (version 1.0.0-beta.1, unsigned
preview release for Windows; stable 1.0 not released yet). "Done" means implemented with
backend, persistence, UI, accessibility texts and automated tests, but **not yet
verified manually with screen readers** (see [accessibility-test-plan.md](accessibility-test-plan.md)).

## Implemented

| Area | Spec | State |
|---|---|---|
| Encrypted database (SQLCipher + FTS5), key in OS store, backups, integrity check | §5, §14 | Done |
| Settings, Storage: data location, verified encrypted backups (manual and automatic, retention), restore at the next start (current database kept); portable backup files encrypted with a backup password (another disk or computer) | §5.5, §27.4 | Done (moving the data location not offered) |
| Accounts: password / app password, OAuth2 PKCE for Gmail and Microsoft 365, manual servers, re-authentication | §5.2, §6 | Done |
| IMAP sync: INBOX, Sent, open folder; UIDVALIDITY; incremental by UID; folder tree with hierarchy; removal and rename of server folders | §4.2 | Done |
| IMAP IDLE on every account's inbox: new mail, deletions and read / star changes at once; renewal, backoff, stops offline | §6.2 | Done (no CONDSTORE/QRESYNC yet) |
| Message operations: move, copy, delete to Trash, permanent delete, empty Trash, new folder / subfolder, not junk | §4.3 | Done (server first) |
| Read / star, offline pending changes | §4.3, §6.4 | Done |
| Reading: plain text, headers, security summary, link list with phishing checks, attachments, source (Ctrl+U), save as .eml | §8, §9 | Done |
| Sender authentication: SPF / DKIM / DMARC from the account provider's `Authentication-Results`, explained in Czech, never presented as proof of safety | §9.3, §28 | Done (no own DNS checks) |
| Compose, reply, forward, drafts (persistent), contacts autocomplete | §8 | Done |
| Durable outbox with undo-send, retries, `DELIVERY_UNKNOWN` handling and check in Sent | §7 | Done |
| Search: full-text, quick filter, unread / starred / attachment filters, local folders (Koncepty, K odeslání) | §14 | Done |
| Rules (on new inbox mail; broken targets are reported) | §13 | Done |
| Import / export: EML, MBOX (mboxrd / mboxo), vCard | §15 | Done |
| Export / import of account settings without passwords (preview, no overwrite without confirmation) | §15, ADR 0012 | Done |
| Linux accessibility: native GTK lists and folder tree (GtkTreeView), field names and label relations for AT-SPI | §11, ADR 0013 | Done; the whole Linux test protocol passed with Orca on Fedora 43 (project owner, 2026-11-29) |
| Action Registry, shortcut manager, safe single-letter mode, settings | §11, §12 | Done |
| Event log without sensitive data | §16 | Done |
| Structured log files with rotation and size limit; diagnostic report with full preview before saving | §2.2, §16 | Done |
| Windows installer (Inno Setup, per-user, uninstall asks about local data and removes secrets) | §19 | Done; unsigned until a certificate exists |
| Pinned dependencies (Cargo.lock, requirements-dev.lock with hashes), rustfmt, clippy, ruff, one check script | §19 | Done (no CI service yet) |

## Not implemented or not verified

* Manual accessibility runs with Narrator and a Braille display (NVDA and JAWS on Windows 11: passed, project owner; Orca on Fedora 43: passed 2026-11-29).
* Linux: Fedora 43 built, run and checked with Orca on real hardware (2026-11-29, [run record](test-runs/2026-11-fedora43.md)); unsigned RPM for Fedora (ADR 0014); Ubuntu 26.04 / 24.04 not yet run on real hardware, no DEB (planned with a package repository, ADR 0016).
* Trusted code-signing certificate (installer exists, signing step tested with a test certificate); update channel.
* HTML: experimental opt-in view in the reading window only (ADR 0010, exception to §9.2); no independent security audit yet.
* Performance measurement on the defined reference PC (§10.5); development-PC results in performance.md.
