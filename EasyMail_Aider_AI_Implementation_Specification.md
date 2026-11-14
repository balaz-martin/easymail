# EasyMail 3.0 — Aider AI Agent Implementation Specification

**Document type:** Normative implementation specification and operating instructions for Aider  
**Product:** EasyMail  
**Specification version:** 3.0-AIDER (derived from EasyMail 3.0 FINAL)  
**Owner:** © Martin Baláž, 2026  
**Status:** Authoritative implementation baseline  
**Language:** English (implementation specification); application UI language is Czech (`cs-CZ`)  
**Target platforms:** Windows 11 x64 and Linux x86-64  
**Accessibility targets:** NVDA, JAWS, Windows Narrator, Orca and refreshable Braille displays  
**Technology baseline:** Rust 2024, Tokio, Python 3.12+, wxPython Phoenix, PyO3, Maturin, SQLite/SQLCipher, FTS5

> This document is the normative implementation specification for EasyMail 3.0. It supersedes conflicting or ambiguous requirements in earlier 1.0 and 2.0 drafts. Aider MUST follow this document. MUST means mandatory, SHOULD means strongly recommended, and MAY means optional. Do not silently reinterpret requirements.

\---

# PART I — PRODUCT AND ARCHITECTURE

# 1\. Closed decisions for the first release

The following decisions are closed and MUST NOT be reopened by the agent without explicit approval from the project owner.

|Area|Binding decision|
|-|-|
|CPU|x86-64. ARM64 is deferred until after a stable release.|
|Windows|Windows 11, supported serviced releases. Windows 10 is not a target platform.|
|Linux|Ubuntu 24.04 LTS x86-64 is the reference distribution; also support the Fedora x86-64 release current at release time.|
|UI|wxPython Phoenix with native controls. Pin the exact compatible version after the accessibility prototype.|
|Backend|Rust 2024 with one long-lived Tokio runtime instance.|
|Python|Python 3.12. Pin the version and ABI in the build environment.|
|Database|Encryption is mandatory. Use a SQLCipher build with verified FTS5 support.|
|Database key|Random cryptographic key stored in the OS credential store. Never derive it from an email password.|
|Synchronization|Synchronize headers automatically; fetch message bodies on demand when opened, with optional user-controlled prefetch.|
|Sending|Durable local outbox. An ambiguous SMTP result MUST NEVER trigger an automatic resend.|
|Accounts|IMAP + SMTP. OAuth2 for Gmail and Microsoft 365/Outlook. Secure manual setup for other providers.|
|Passwords|Use passwords/app passwords only for providers that safely support them. Never fall back to password authentication after an OAuth failure.|
|HTML|Plain text by default. Safe HTML is allowed only after a security audit and explicit opt-in.|
|OpenPGP|Not required for the first stable release. Prepare a provider interface; target a 1.x release.|
|S/MIME|Deferred; not required for 1.0.|
|Portability|Standard installation only. Portable mode is out of scope for 1.0.|
|Updates|Signed installers. Automatic updates only after signature verification and rollback are implemented.|
|Backup|Encrypted database and metadata backup, with a mandatory restore test.|

Do not invent dependency patch versions in this specification. At implementation start, select compatible stable versions, verify them with prototypes, and pin them in `Cargo.lock`, the Python lockfile, and the CI image. Dependency updates MUST be controlled through pull requests and the test matrix.

# 2\. Product scope

## 2.1 Goal

EasyMail is a desktop email client whose defining properties are genuinely usable keyboard operation, high-quality screen-reader and Braille support, privacy protection, safe handling of untrusted content, and reliable synchronization.

## 2.2 First stable release features

1. Multiple IMAP/SMTP accounts.
2. Automatic and manual account setup.
3. OAuth2 for Gmail and Microsoft 365/Outlook, subject to the providers' current registration and approval requirements.
4. Folder tree, message list, message reading, headers and attachments.
5. Compose, reply, reply all, forward, drafts and signatures.
6. Durable outgoing queue, retry of safe failures, and duplicate-send protection.
7. Offline reading of already downloaded data and safe queuing of outgoing messages.
8. Search over locally available and indexed data.
9. View filters, stars, read state, message move and copy.
10. EML, MBOX and VCF import/export as specified in section 15.
11. Encrypted local database and OS-backed secret storage.
12. Accessibility across all primary workflows.
13. Diagnostics with sensitive-data redaction.

## 2.3 Out of scope for 1.0

Calendar, chat, a proprietary cloud service, Exchange MAPI, organizational directory synchronization, a full HTML editor, automatic remote-image loading, S/MIME, a custom cryptographic algorithm, and portable mode.

# 3\. Architecture and responsibility boundaries

## 3.1 Layers

**Python/wxPython — presentation**

* Owns all windows, widgets, focus, menus, keyboard shortcuts and localized strings.
* All wx widget operations MUST run exclusively on the GUI thread.
* MUST NOT access SQL, IMAP, SMTP, MIME parsing or cryptography directly.

**Rust application/core — application and domain logic**

* Owns accounts, folders, messages, synchronization, outbox, search, rules and application state.
* Owns network communication, MIME parsing, storage and cryptographic adapters.
* Enforces validation and security rules independently of the UI.

**PyO3/Maturin — FFI boundary**

* Exposes a small, versioned facade for commands, queries, cancellation and events.
* Transfers DTOs (data transfer objects), never internal Rust objects, database handles or wx references.
* No long-running operation may block the GUI thread.

**Storage**

* Rust repository layer over SQLCipher/SQLite.
* Network operations MUST NOT run inside long-lived database transactions.

## 3.2 Threading model

* The application creates one Tokio runtime instance at startup, owned by the backend manager.
* Python submits a command with a unique `request\_id`; Rust schedules it on the runtime and returns an identifier immediately.
* Results and progress are delivered as events through a thread-safe queue.
* Python polls the queue using a timer/event bridge and performs UI updates on the GUI thread.
* Rust MUST NEVER call wx callbacks directly.
* Every operation defines cancellation, timeout and behavior when its window is closed.
* Events targeting cancelled or destroyed UI objects are safely discarded.
* On shutdown, stop accepting new commands, persist state, close protocol connections, flush the database, and stop worker tasks within a bounded time.

## 3.3 Minimum public facade

```python
core = EasyMailCore(config)
core.start()
request\_id = core.execute(command\_dto)
core.cancel(request\_id)
events = core.poll\_events(max\_items=100, timeout\_ms=0)
result = core.query(query\_dto)
core.shutdown(timeout\_ms=10\_000)
```

This is an interface contract, not finished code. Define concrete DTOs in a shared schema and generate or validate them on both sides. `execute` MUST NOT wait for network operations. `query` is only for short, bounded queries; long searches are commands that emit events.

## 3.4 Event envelope

Every event contains:

```json
{
  "schema\_version": 1,
  "event\_id": "uuid",
  "request\_id": "uuid-or-null",
  "account\_id": "uuid-or-null",
  "occurred\_at": "RFC3339 timestamp",
  "type": "message.sync.progress",
  "payload": {}
}
```

Increment the schema version for incompatible changes. Events MUST NOT contain passwords, OAuth tokens, complete message bodies or sensitive raw server responses.

## 3.5 Error model

Errors contain a stable `code`, localization key `message\_key`, `retryable`, optional `retry\_after`, `correlation\_id`, and safe supplemental parameters. The UI MUST NOT make decisions by comparing free-form error text.

At minimum, implement these codes:

`AUTH\_REQUIRED`, `AUTH\_REJECTED`, `TOKEN\_EXPIRED`, `NETWORK\_UNAVAILABLE`, `TLS\_VALIDATION\_FAILED`, `RATE\_LIMITED`, `IMAP\_CONFLICT`, `MESSAGE\_NOT\_FOUND`, `SMTP\_REJECTED`, `SMTP\_DELIVERY\_UNKNOWN`, `STORAGE\_LOCKED`, `STORAGE\_CORRUPT`, `MIGRATION\_FAILED`, `ATTACHMENT\_BLOCKED`, `CANCELLED`, `INTERNAL\_ERROR`.

# 4\. Data model

All primary keys are UUIDs or internal integer IDs with an unambiguous mapping. Store timestamps in UTC and display them using local settings. Normalize email addresses only according to safe rules; preserve the original display form.

## 4.1 Required entities

* `accounts`: provider, display name, address, status, auth method, IMAP/SMTP configuration, synchronization preferences.
* `folders`: account, parent, remote mailbox name, special-use role, UIDVALIDITY, sync state.
* `messages`: account, folder, UIDVALIDITY, UID, Message-ID, envelope, date, size, flags, body-cache state.
* `message\_bodies`: text representation, parsing state, hash and source metadata.
* `attachments`: message, MIME part ID, original filename, declared and detected type, size, hash, internal storage key, safety state.
* `drafts`: local ID, revision, content, sender account, autosave time, remote-sync state.
* `outbox`: immutable serialized message, state, attempt count, next retry, idempotency key, last error.
* `contacts`: addresses, names, source, favorites and user notes.
* `keybindings`: action ID, scope, key combination, enabled, override.
* `rules`: conditions, actions, order, enabled.
* `sync\_state`: checkpoints, UIDVALIDITY, mod-sequence, last successful synchronization.
* `schema\_migrations`: migration ID, version and timestamp.

## 4.2 IMAP message identity

The persistent remote message identifier is at least `(account\_id, folder\_id, uidvalidity, uid)`. A message's sequence number in a mailbox MUST NEVER be used as a persistent identifier. A UIDVALIDITY change requires safe folder reconciliation and MUST NOT cause arbitrary deletion of local data.

## 4.3 Delete and move

Deleting a local cache record is not the same as deleting a message on the server. Every operation has an explicit remote/local scope. Move according to server capabilities (MOVE, or COPY followed by marking the original for deletion). After an ambiguous result, re-check the state.

# 5\. Encryption, secrets and backups

1. Local database encryption is mandatory. At startup, verify that the database actually uses the expected SQLCipher build and encryption. Otherwise fail safely.
2. The database key is cryptographically random and stored in Windows Credential Manager/DPAPI or Linux Secret Service/keyring.
3. An email password MUST NEVER be used as the database key.
4. If the OS credential store is unavailable, explain the problem to the user. Never silently move secrets into a plaintext configuration file.
5. Backups are encrypted, include required metadata, and have a verified backup/restore test.
6. Database migrations run transactionally, after a backup, with a recovery path.
7. Do not promise secure physical overwriting on SSDs. Minimize temporary plaintext files and store them in private directories with restrictive permissions.
8. Loss of the database key may make the local cache unrecoverable. Explain this clearly during first run and in the documentation.

# 6\. IMAP, synchronization and offline mode

## 6.1 Synchronization order

1. Connect and validate TLS.
2. Discover capabilities and list folders.
3. Update folder metadata and special-use roles.
4. Synchronize envelopes/headers and flags.
5. Fetch a body when a message is opened; optionally prefetch according to settings.
6. Fetch attachments only on demand or under an explicit rule.
7. Reconcile local changes with the server.

## 6.2 Protocol rules

* TLS and certificate/hostname validation are mandatory; no silent downgrade.
* Respect server capabilities, IDLE, CONDSTORE/QRESYNC and their fallbacks.
* Correctly support folder-name encodings, including legacy modified UTF-7 and UTF-8 when negotiated.
* Reconnect with exponential backoff and jitter; respect server throttling.
* Track flag changes as pending local changes until confirmed by the server.
* Every synchronization phase is cancellable and resumable.

## 6.3 Synchronization states

Required states:

`offline`, `queued`, `connecting`, `authenticating`, `discovering\_folders`, `syncing\_headers`, `syncing\_flags`, `fetching\_body`, `idle`, `retry\_wait`, `failed`, `cancelled`.

The UI displays account and folder status. Announce progress only for meaningful state changes, not every byte.

## 6.4 Offline mode

* Users can read already stored messages and compose new ones.
* Changes requiring the server are stored in a local queue with a clear “waiting for connection” state.
* The UI distinguishes “saved locally” from “confirmed by server”.
* On reconnection, apply changes with conflict detection. Never silently overwrite conflicts.

# 7\. SMTP and outgoing queue

## 7.1 State machine

`DRAFT → QUEUED → SENDING → SENT`

Additional states: `FAILED\_RETRYABLE`, `FAILED\_PERMANENT`, `CANCELLED`, `DELIVERY\_UNKNOWN`.

* Persist the message in the outbox before network transmission.
* Store the exact RFC 5322 bytes to be sent; retries MUST NOT silently alter message content.
* After a timeout following SMTP DATA, the server may have accepted the message even if the client did not receive confirmation. Set `DELIVERY\_UNKNOWN`; prohibit automatic retry until resolved.
* Retry only classified safely repeatable failures, with backoff, jitter and an attempt limit.
* The UI lets the user check Sent mail or make an informed decision to retry an ambiguous message.
* Mark a message as sent only after server confirmation or subsequent reconciliation.

## 7.2 Delayed sending

Default delay is 5 seconds, configurable from 0 to 30 seconds. Sending can be cancelled during this window. Once SMTP transmission begins, do not promise recall. Messages MUST distinguish “cancelled before sending” from “the server may already have accepted the message”.

# 8\. OAuth2 and account setup

* OAuth uses Authorization Code + PKCE, `state`, exact redirect URI validation, and `nonce` when OIDC is used.
* Authentication takes place in the system browser.
* Request only the minimum required scopes.
* Refresh tokens are stored in the OS credential store, never in logs or ordinary configuration.
* Autodiscovery is conservative. If confidence is insufficient, show suggested servers and ask for confirmation.
* OAuth failure MUST NEVER automatically trigger password authentication.
* Manual setup provides IMAP and SMTP hostname, port, TLS mode and authentication method. Unencrypted connections are not allowed.
* The account dialog supports cancellation, timeout, incoming/outgoing connection tests, editing, disconnecting and account removal.
* A worker MUST NOT call dialog methods after the dialog closes. Deliver results through request/events and verify target lifetime.

# 9\. MIME, HTML, links and attachments

## 9.1 MIME

Use a maintained library. Support multipart/alternative, multipart/related, nested multipart, RFC 2047, RFC 2231, quoted-printable and base64. Limit nesting depth, part count, header size and decoded size. Malformed messages MUST NOT crash the application.

## 9.2 Message body

* Plain text is the default view.
* HTML is disabled in 1.0 or available only as an experimental feature after a security audit.
* If HTML is enabled, use an allowlist sanitizer and isolated rendering environment without scripts, plugins, forms, file access or automatic downloads.
* Remote images and other remote content are NEVER loaded automatically.
* The original message source may be displayed as inert text.

## 9.3 Links and phishing

* Display both link text and actual destination.
* For IDNs, display a safely normalized domain and, when suspicious, its ASCII/Punycode form.
* Warn about text/destination mismatch, suspicious schemes, IP-address destinations, mixed scripts and lookalike domains.
* SPF/DKIM/DMARC are domain-authentication signals, not proof of safety or a person's identity. Explain results in context.
* Open a link only after an explicit user action; suspicious links may require confirmation.
* Copying a link copies the actual destination and announces that fact.

## 9.4 Attachments

* Filename, extension, MIME type and content are untrusted.
* Compare declared type, extension and file signature where possible.
* Never execute an attachment automatically or open active content in a preview.
* Opening risky types requires a warning and explicit confirmation; saving is the safer default action.
* Protect against path traversal, absolute paths, unintended overwrite and archive bombs.
* Use a random internal filename; retain the original name as metadata.
* Bulk save reports skipped files and partial failures.

# 10\. User interface

## 10.1 Main window

Default layout has three areas:

1. Account and folder tree.
2. Message list.
3. Message preview.

Menus and status bar remain available unless the user hides them. Every pane has a clear focus entry point. `Ctrl+1`, `Ctrl+2`, `Ctrl+3` move focus to the corresponding pane and announce its name. If preview is hidden, Enter opens a separate reader window.

## 10.2 Folder tree

Display accounts, standard folders based on IMAP special-use roles, and custom nested folders. Czech names are presentation labels; internal identity is based on the role and server name. Announce unread counts without unnecessary repetition.

Keys: arrows navigate; Left/Right collapse/expand; Enter opens a folder; Shift+F10 or the context-menu key opens the menu.

## 10.3 Message list

* Use a virtual/paginated list that loads only visible rows and a limited neighborhood.
* Do not load message bodies into memory merely to render the list.
* Columns: Status, Sender, Subject, Date, Size.
* Assistive technology must receive understandable status, position, total result count, sender, subject and date.
* Compact Braille mode is an optional presentation preference; it MUST NOT change actual names or the meaning of states.
* If `wx.ListCtrl` virtual mode does not expose correct accessibility semantics on a target platform, use another verified implementation. Do not assume a custom string automatically solves accessibility.

## 10.4 Message preview

Contains headers, security summary, body, attachments and available links. Announce security warnings when entering a message and expose them as a separate element for repeat reading. New mail MUST NOT steal focus.

## 10.5 Measurable performance targets

On a defined reference PC:

* p95 keyboard response for a loaded row: < 100 ms.
* p95 switch to a cached folder and display its first page: < 250 ms.
* UI thread MUST NOT block for more than 50 ms during normal use.
* Local indexed search should show the first useful result within 500 ms; longer searches immediately announce progress.
* 100,000 messages must be navigable without loading all message bodies into memory.

These are benchmark targets, not unsupported “zero millisecond” guarantees.

# 11\. Accessibility — mandatory requirements

## 11.1 General principles

* Every control has the correct name, role, value, state and description where needed.
* Labels are programmatically associated with fields.
* Tab order follows logical order; no focus traps.
* Dialog confirmation, cancellation and closing are predictable.
* Background activity never steals focus.
* Announcements are short, deduplicated and prioritized; users can interrupt them.
* Single-letter shortcuts are disabled by default.
* State MUST NOT be conveyed by color or icon alone.
* Respect high contrast, system text scaling and display settings.
* Refreshable Braille displays receive meaningful labels and states; they must not depend on a custom speech integration.

## 11.2 Screen readers

Primarily use standard OS accessibility APIs and wxWidgets support. Test Windows with NVDA, JAWS and Narrator; test Linux with Orca through AT-SPI2. A vendor-specific speech bridge is an optional addition only after a concrete gap is demonstrated. The application MUST remain fully operable without such a bridge.

## 11.3 Announcements

Categories: `critical`, `important`, `normal`, `progress`. Critical security and data-loss states may interrupt speech; routine progress must not. Repeated identical announcements are coalesced. An announcement includes enough context to make sense without moving focus.

## 11.4 Acceptance matrix

Verify every primary workflow using the keyboard, NVDA, JAWS, Narrator, Orca and a refreshable Braille display wherever the platform is available. Record OS, screen-reader version, wxPython/wxWidgets version, expected behavior and actual behavior. An unresolved defect that prevents completion of a primary workflow blocks release.

Required workflows: first launch and account setup; folder navigation; message/header reading; attachments; composing/sending/cancelling; search; offline operation; recovery after connection failure; shortcut configuration.

# 12\. Composer, drafts and signatures

Field order: From account, To, Cc, Bcc, Subject, Attachments, security options (when implemented), Body, Send.

* Contact autocomplete announces both name and address and permits unambiguous selection.
* Bcc is exposed through an explicit button/action; it MUST NOT share a shortcut with the address book.
* A missing subject prompts for confirmation; it does not hard-block sending.
* The forgotten-attachment detector is advisory only; it must not claim certainty.
* Size warnings are configurable and explain that server/recipient limits vary.
* Autosave uses debounce and revisions; default is 30 seconds of inactivity plus safe lifecycle saves.
* Closing with unsaved changes offers Save, Discard and Continue editing.
* Signatures are associated with an account and inserted at a defined position. Switching accounts MUST NOT duplicate a signature. Replies/forwards respect the user's quoted-text settings.
* Never automatically check/select PGP/S/MIME. When encryption becomes available, the UI shows the specific key/certificate, trust, validity and recipients, and requires informed confirmation.

# 13\. Menus and default keyboard shortcuts

All commands are defined in a central Action Registry. Menus, context menus, shortcuts and help are generated from it. A shortcut is active only within its scope. When focus is in a text field, normal editing commands take precedence.

|Action|Shortcut|Scope|
|-|-|-|
|New message|Ctrl+N|GLOBAL|
|New folder|Ctrl+Shift+N|FOLDER|
|Send and receive|F5|GLOBAL|
|Send outbox|Ctrl+M|GLOBAL|
|Open EML|Ctrl+O|GLOBAL|
|Save message as|Ctrl+Shift+S|READER|
|Print|Ctrl+P|READER|
|Search messages|Ctrl+Shift+F|GLOBAL|
|Find in open text|Ctrl+F|TEXT/READER|
|Next search result|F3|SEARCH|
|Quick filter|Ctrl+K|MESSAGE\_LIST|
|Folder tree|Ctrl+1|GLOBAL|
|Message list|Ctrl+2|GLOBAL|
|Message preview|Ctrl+3|GLOBAL|
|Toggle preview|F8|GLOBAL|
|Sort by date|F12|MESSAGE\_LIST|
|Toggle threads|G|MESSAGE\_LIST, disabled by default|
|Mark read/unread|Ctrl+Q|MESSAGE\_LIST|
|Star|No default single-letter shortcut|MESSAGE\_LIST|
|Delete to Trash|Delete|MESSAGE\_LIST|
|Permanently delete|Shift+Delete|MESSAGE\_LIST, confirmation|
|Move to folder|Ctrl+Shift+V|MESSAGE\_LIST|
|Copy to folder|Ctrl+Shift+Y|MESSAGE\_LIST|
|Reply|Ctrl+R|READER|
|Reply all|Ctrl+Shift+R|READER|
|Forward|Ctrl+L|READER|
|Send in composer|Ctrl+Enter|COMPOSER|
|Attach file|Ctrl+Shift+A|COMPOSER|
|Show/hide Bcc|Ctrl+Shift+B|COMPOSER|
|Address book|Ctrl+Shift+O|GLOBAL|
|Shortcut manager|Ctrl+Alt+K|GLOBAL|
|Settings|Ctrl+,|GLOBAL|
|Help|F1|GLOBAL|
|Links in message|Alt+2|READER|
|Attachments in message|Alt+1|READER|

`Ctrl+S` is reserved for saving the draft in the composer; it is not used in the reader. Save attachments from the attachment context menu; there is no global Ctrl+S attachment command. Single-letter `M`, `S`, `J`, `G` shortcuts are disabled by default and may be enabled individually. `Ctrl+Z` in the composer undoes normal text editing; undo-send has its own distinct action and announcement so it is not confused with text undo.

The Action Registry contains `action\_id`, localized name, description, scope, default shortcut, enabled state, availability predicate, handler, undo policy, destructive/security classification and announcement template. CI checks duplicate IDs, shortcut conflicts, missing handlers and translations.

# 14\. Search, threads and rules

* Search covers available indexed data: sender, recipient, subject, body and attachment filename.
* Filters: account, folder, date, unread, starred, attachment.
* Show search scope, active filters and result count.
* Search is cancellable; messages whose bodies are missing MUST NOT be represented as searched.
* The FTS index is inside the encrypted database; no plaintext index may exist outside it.
* Threads use Message-ID, In-Reply-To and References; when headers are missing/duplicated, provide a safe fallback. Users can switch to a flat list.
* Complex rules run only over a clearly defined local or server-side scope. Automatic deletion and forwarding require explicit confirmation when the rule is created.

# 15\. Import and export

* EML: import/export one message including headers and MIME structure; preserve original bytes for raw export where possible.
* MBOX: import/export with explicit variant selection, size checks and progress. A malformed item MUST NOT abort the entire import.
* VCF: import/export contacts; detect duplicates and preview changes before import.
* Always analyze imported files first and show a summary. Do not overwrite existing data without confirmation.
* Warn when sensitive exported data is not encrypted. The default export folder must be visible and unambiguous.

# 16\. Settings, localization and logging

* Settings are versioned and separate from secrets and protocol state.
* Czech localization uses gettext, correct Czech plural forms and locale-aware date/time/number formatting.
* Check menu accelerators for collisions after translation.
* Logs are structured: timestamp, severity, component, event code, correlation ID.
* Never log passwords or tokens. Message bodies and subjects are not logged by default.
* Diagnostic bundles provide a preview and redaction before export; the user can see what will be sent.
* Logs have rotation and a size limit.

# 17\. Threat model and security requirements

Protected assets: credentials, tokens, database, backups, message bodies, attachments, contacts, private keys and update channel.

Threats considered: phishing, malicious MIME/attachments, network attacker, compromised server, malware running as the same user, stolen device, log/diagnostic leakage, compromised dependency or update.

Mandatory controls:

* TLS validation without downgrade.
* OS-backed secret store and encrypted database.
* Parsing limits and sanitization of untrusted content.
* No automatic remote resources and no automatic attachment execution.
* Dependency checks and security updates.
* Signed release artifacts and signature verification.
* Review of unsafe Rust and FFI boundaries.
* Never claim SPF/DKIM/DMARC or antivirus scanning guarantees safety.

Implement cryptography only through established libraries. A mathematically valid signature does not automatically establish a trusted identity. Never automatically trust a key attached to an incoming message.

# 18\. Testing and Definition of Done

## 18.1 Test layers

1. Rust unit tests for domain rules and state machines.
2. Repository tests using a temporary encrypted database.
3. IMAP/SMTP integration tests against controlled test servers.
4. Python UI tests for navigation, focus, dialogs and action dispatch.
5. End-to-end tests for real workflows.
6. Manual screen-reader and Braille-display tests.
7. Security tests for MIME, URLs, TLS, filenames, limits and token leakage.
8. Performance tests with large mailboxes.

## 18.2 Mandatory edge cases

Network loss during every IMAP/SMTP phase; process crash during migration, autosave and outbox changes; UIDVALIDITY change; revoked OAuth token; SMTP timeout after DATA; concurrent flag change; duplicate/missing Message-ID; malformed MIME; path traversal; archive bomb; full disk; locked/corrupt database; failed backup; screen reader attached/detached while running; dialog closed during an operation.

## 18.3 Definition of Done

A feature is complete only when it has acceptance criteria, tests, keyboard operation, verified screen-reader/Braille behavior, correct cancellation and error handling, safe logging, localization and documentation. A serious accessibility defect in a primary workflow blocks release.

# 19\. Installation, build and distribution

* The repository contains pinned dependencies, CI, linting, formatting and a reproducible build procedure.
* Windows: signed installer, correct uninstall registration and clear handling of user data.
* Linux: package for the reference distribution and documentation of runtime dependencies; additional formats only after accessibility and secret-store integration are verified.
* The updater MUST NOT install an artifact without a verified signature. If signature verification/rollback is not ready, updates are manual through a signed installer.
* Installer, first run, uninstallation and recovery must be keyboard- and screen-reader-operable.
* Uninstallation explicitly asks whether to keep the local database and backups.

# 20\. Recommended repository structure

```text
easymail/
├── Cargo.toml
├── Cargo.lock
├── pyproject.toml
├── README.md
├── SECURITY.md
├── CONTRIBUTING.md
├── docs/
│   ├── product-requirements.md
│   ├── architecture.md
│   ├── threat-model.md
│   ├── accessibility-test-plan.md
│   ├── protocol-behavior.md
│   ├── database-schema.md
│   ├── release-checklist.md
│   └── decisions/
├── crates/
│   ├── easymail-core/
│   ├── easymail-storage/
│   ├── easymail-imap/
│   ├── easymail-smtp/
│   ├── easymail-auth/
│   ├── easymail-mime/
│   ├── easymail-crypto/
│   └── easymail-python/
├── python/easymail/
│   ├── app.py
│   ├── ui/
│   ├── accessibility/
│   ├── actions/
│   ├── localization/
│   └── resources/
├── migrations/
├── tests/
│   ├── fixtures/
│   ├── integration/
│   ├── security/
│   ├── performance/
│   └── accessibility/
└── packaging/
    ├── windows/
    └── linux/
```

# 21\. Implementation roadmap and deliverables

## Stage 0 — feasibility validation

Deliverables:

* wxPython main-window prototype tested with NVDA, JAWS/Narrator and Orca on target operating systems.
* PyO3/Tokio prototype proving safe event delivery and shutdown.
* SQLCipher prototype verifying FTS5, OS key store, backup and restore.
* IMAP UIDVALIDITY and SMTP ambiguity prototype.
* Decision records containing results and versions.

**Gate:** no unresolved blocking issue in accessibility, encryption or FFI.

## Stage 1 — application foundation

Repository, CI, typed DTOs, Rust facade, encrypted DB, migrations, key store, logging, main window and Action Registry.

**Gate:** application starts, securely unlocks the DB, shuts down and passes an accessibility smoke test.

## Stage 2 — mail reading

One IMAP account, folders, headers, flags, bodies, list, attachments, offline cache and reconnect.

**Gate:** a large mailbox can be read reliably using only the keyboard and a screen reader.

## Stage 3 — sending

Composer, contacts, attachments, drafts, SMTP outbox, retry, ambiguous result and undo-send.

**Gate:** drafts are not lost and ambiguous sending cannot create an automatic duplicate.

## Stage 4 — everyday productivity

Multiple accounts, OAuth2, search, filters, threads, import/export, settings and shortcuts.

**Gate:** primary workflows work with supported providers.

## Stage 5 — security extensions

Safe HTML after audit, OpenPGP integration, advanced link checks and external security review.

**Gate:** every security claim has a test and documented limitations.

## Stage 6 — release stabilization

Test matrix, benchmarks, crash recovery, installers, signatures, updates, backup/restore and documentation.

**Gate:** Definition of Done and release checklist are satisfied.

# 22\. Mandatory project artifacts

Before full development begins, the repository must contain:

1. `README.md` — purpose, supported platforms, quick start and build.
2. `docs/product-requirements.md` — this specification or a structurally equivalent decomposition.
3. `docs/architecture.md` — component diagram, data flows and lifecycle.
4. `docs/threat-model.md` — assets, threats, controls and residual risks.
5. `docs/accessibility-test-plan.md` — concrete tests and results for each screen reader.
6. `docs/protocol-behavior.md` — IMAP/SMTP behavior, retries and conflicts.
7. `docs/database-schema.md` — ER diagram, migrations and retention.
8. `docs/release-checklist.md` — build, signing, tests, backup and rollback.
9. `SECURITY.md` — secure vulnerability reporting and supported versions.
10. Architecture Decision Records (ADRs) for all significant architecture changes.

# 23\. Developer and AI coding-agent rules

These rules are binding for human developers and automated coding tools, including Aider:

* Do not implement a feature only as a menu item or mockup. Complete backend, persistence, UI, accessibility, errors and tests.
* Do not perform large rewrites without tests and small, reviewable changes.
* Before changing a public DTO, update the shared schema, Rust types, Python bindings and compatibility tests.
* Never put secrets, real email accounts or private messages in the repository, fixtures or logs.
* Never disable TLS validation to make something work quickly.
* Never use an unsafe HTML renderer or execute an attachment for convenience.
* Do not add a dependency without justification and review of its license, maintenance and security status.
* Every bug fix includes a regression test.
* Every UI change is verified with the keyboard and at least one relevant screen reader; primary-workflow changes require the full relevant matrix.
* Document the purpose of every public function, error code, table and migration.
* If a request conflicts with this specification or is security-ambiguous, do not guess. Explain the conflict, propose alternatives and request a decision.
* Never label a prototype, mock or untested feature as complete.

# 24\. Release checklist

A release may be called stable only when all items are complete:

* \[ ] Clean build from the documented environment.
* \[ ] Dependencies pinned and audited.
* \[ ] Database encryption verified; backup/restore tested.
* \[ ] No secrets in logs, configuration or crash reports.
* \[ ] IMAP UIDVALIDITY, reconnect and offline conflicts tested.
* \[ ] SMTP timeout after DATA and `DELIVERY\_UNKNOWN` tested.
* \[ ] Drafts survive an application crash.
* \[ ] MIME limits and malicious attachments tested.
* \[ ] TLS failures are never bypassed.
* \[ ] All primary workflows can be completed by keyboard.
* \[ ] Accessibility verified against the supported matrix.
* \[ ] Braille output contains states and labels.
* \[ ] Performance targets measured on the reference machine.
* \[ ] Migration from the previous version and rollback/recovery tested.
* \[ ] Installer and uninstaller are accessible.
* \[ ] Release artifacts signed and signatures verified.
* \[ ] Documentation, changelog and known limitations published.

# 25\. Final product principle

EasyMail is not judged by the number of features, but by reliable completion of real email tasks. It must be safe, predictable and fully operable without a mouse. First complete and verify a small end-to-end slice — add an account, load a folder, read a message, create a draft and send it — and only then expand the rest of the product.

\---

# PART II — REQUIRED MENUS AND DIALOGS

# 26\. Complete menu structure

Menus are generated from the Action Registry. The following items define the required 1.0 scope. An item may be temporarily disabled if its function is unavailable in the current context. It MUST NOT appear functional if it has no handler.

## 26.1 File

* New message — `msg.new`, Ctrl+N.
* New folder — `folder.new`, Ctrl+Shift+N.
* Send and receive all — `sync.all`, F5.
* Send queued messages — `sync.outbox`, Ctrl+M.
* Work offline — `app.offline\_toggle`, checkable item.
* Open saved message (.eml) — `file.open\_eml`, Ctrl+O.
* Save message as — `file.save\_as`, Ctrl+Shift+S in reader.
* Import and export — `file.import\_export`.
* Account management — `tools.accounts`.
* Print — `file.print`, Ctrl+P in reader.
* Exit — `app.exit`, Alt+F4.

## 26.2 Edit

* Undo — `edit.undo`, Ctrl+Z; text/draft editing only.
* Redo — `edit.redo`, Ctrl+Y.
* Cut, Copy, Paste, Select All — standard system commands according to focus.
* Find in message text — `edit.find\_in\_msg`, Ctrl+F.
* Find next — `edit.find\_next`, F3.
* Search all messages — `edit.search\_messages`, Ctrl+Shift+F.
* Quick list filter — `edit.quick\_filter`, Ctrl+K.
* Delete to Trash — `msg.delete`, Delete.
* Permanently delete — `msg.delete\_permanent`, Shift+Delete, always confirm.
* Folder properties — `folder.properties`, Alt+Enter.

## 26.3 View

* Layout: show/hide preview (F8), status bar, compact Braille view.
* Sort by: date, sender, subject, size, read state; ascending/descending.
* Group into conversations — `view.toggle\_threads`, G (disabled by default).
* Filter: all, unread, starred, with attachments.
* Message body: plain text; safe HTML only if approved by a security audit in that build.
* Link list — `view.extract\_links`, Alt+2.
* Message source and headers — `view.raw\_source`, Ctrl+U; display as inert text.

## 26.4 Message

* New message, Reply, Reply all, Forward.
* Move to folder, Copy to folder.
* Mark read/unread, mark all in folder read, add/remove star, mark as spam, not spam.
* Add sender to address book.
* Create rule based on sender.

## 26.5 Tools

* Contacts/address book — Ctrl+Shift+O.
* Keyboard shortcut manager — Ctrl+Alt+K.
* Message rules and filters.
* Empty Trash — confirmation includes message count and account name.
* Database maintenance — available only after a safe checkpoint and verified backup.
* Options and settings — Ctrl+,.

## 26.6 Help

* Active keyboard shortcuts — F1.
* Screen reader and audio test.
* Event log.
* About EasyMail — name, version, license, copyright © Martin Baláž 2026 and third-party component information.

# 27\. Required dialogs and behavior

## 27.1 Add-account wizard

First-step field order:

1. Display name (optional).
2. Email address (required; validate with an address parser, not merely by searching for `@`).
3. Authentication method: recommend automatically / manual setup.
4. Password only if the selected server and method safely support password authentication.
5. Test and connect button.

After autodiscovery, show the detected provider, IMAP/SMTP host, port, TLS and authentication method. An ambiguous result requires confirmation or manual setup. Clear the password from the input control after handing it to the backend. During an operation, announce status, prevent duplicate submission and provide genuine cancellation.

## 27.2 OAuth dialog

Show account, provider, requested permissions and an “Open browser and sign in” button. After launch, announce that the application is waiting for the browser callback. Provide timeout and cancellation, with distinct states: waiting for browser, authorization denied, timed out, invalid callback, token stored, token storage error. Close the dialog only after the correlated request completes.

## 27.3 Shortcut manager

Controls in this order:

1. Search actions or shortcuts.
2. Safe single-letter shortcut mode (enabled by default, meaning single-letter shortcuts are disabled).
3. Table: Action, Category/scope, Current shortcut, State, Default.
4. Change shortcut.
5. Enable/disable.
6. Restore selected default.
7. Restore all defaults.
8. Save and close / Cancel.

The dialog captures key combinations, announces them and checks conflicts in overlapping scopes. Tab, Shift+Tab, Escape, Alt+F4 and keys required by assistive technology cannot be assigned. A conflict may be resolved by replacing the original action only after confirmation. Saving rebuilds accelerators and menus; changes take effect without restart.

## 27.4 Settings

Categories:

* General: language, confirmations, startup, close to system tray (if implemented).
* Display: panes, column widths, sorting, density, Braille mode.
* Accessibility: announcement frequency, safe shortcut mode, status-message length/format.
* Synchronization: interval, body prefetch, cache limits, offline mode.
* Privacy and security: remote content (blocked by default), suspicious-link confirmations, diagnostics.
* Composition: default account, signature, send delay, attachment reminders.
* Storage: data location, backup, restore, retention.

Every setting has a description, default value and restart requirement. Sensitive options require confirmation and MUST NOT be activated merely by moving focus.

## 27.5 Account manager

The account table displays display name, address, provider, connection state and last successful synchronization. Actions: Add, Edit, Test, Synchronize, Pause, Remove. Removal offers a choice to keep or delete local data. Remote data is never deleted without a separate explicit action.

## 27.6 Account and provider identification

The add-account wizard MUST distinguish both provider and identity type. It MUST NOT decide solely from the email address domain text. A domain may use custom MX/IMAP infrastructure, Google Workspace or Microsoft 365; similarity of the address alone is not proof.

### Supported profiles in the first release

|Profile|Authentication|Notes|
|-|-|-|
|Seznam.cz|IMAP/SMTP with password or app password if required for the account|Automatically configure known servers. Never try a password as a substitute for OAuth with another provider.|
|Gmail — personal|OAuth2|Sign in through Google's official page in the system browser.|
|Google Workspace — work/school|OAuth2|Same user flow as Gmail; organization policy may restrict access or require administrator approval.|
|Outlook.com — personal|OAuth2|Sign in through the official Microsoft identity platform.|
|Microsoft 365 — work/school|OAuth2|Respect organization tenant, Conditional Access, MFA and possible administrator consent.|
|Other IMAP/SMTP providers|Automatic detection and secure manual setup|Use only an authentication method actually supported by that server.|

### Decision procedure

1. The user enters an email address.
2. EasyMail performs local preliminary recognition of known domains. Treat the result as a suggestion, not a confirmed account type.
3. For unknown or custom domains, perform safe autodiscovery of supported settings or offer manual configuration. Discovery MUST NOT send a password to an unverified server.
4. For Google and Microsoft, use the appropriate official OAuth authorization endpoint and standard account-selection mechanism. The user may sign in with a different account from the entered address; after callback, verify the identity in the token and display the actually authorized address.
5. If the provider or account type cannot be reliably determined, ask the user to select a provider or offer manual setup. Never silently choose the wrong endpoint.
6. After successful authorization, verify that the authorized identity matches the account being added. If they differ, display both addresses and require explicit confirmation or allow the user to go back.

### OAuth2 technical requirements

* Use Authorization Code Flow with PKCE (S256), `state` and callback correlation to a specific request.
* Perform authorization in the system browser; never embed Google/Microsoft sign-in pages in the application's internal web view.
* Request only the minimum permissions required by EasyMail. IMAP and SMTP permissions must be explicitly documented and must not be misrepresented as full access to the entire account.
* Use EasyMail's official OAuth configuration and client registration for the relevant provider. Client IDs, redirect URIs, approvals and publication requirements are managed as part of build/release; the user must not be asked to create them manually.
* For Microsoft, support personal accounts and organizational tenants to the extent allowed by the application registration. Respect tenant-specific or multi-tenant policy and turn `consent\_required`, `admin\_consent\_required`, MFA and Conditional Access errors into understandable guidance.
* For Google Workspace, respect administrator restrictions, application trust status and OAuth client approval requirements. Do not present an administrator block as an incorrect password.
* Use an access token only until expiry; refresh using a refresh token if the provider issues one. Report revoked consent, invalid refresh tokens or password/security-policy changes and offer reauthentication.
* Store tokens exclusively in the OS credential store. Never log tokens, authorization codes, passwords or complete callback URLs containing sensitive parameters.
* When an account is removed, delete its locally stored tokens. Revoking remote consent is a separate optional action and must be clearly explained.

### Error states and accessibility

The OAuth dialog announces these states to the screen reader: opening browser, waiting for completion, user cancelled sign-in, timeout, provider denied access, organization administrator required, a different address was authorized, token stored, and token storage error. Each state provides an appropriate Cancel, Retry or Sign in again action. Retrying MUST NOT create concurrent authorization attempts.

### Critical security rule

If OAuth sign-in fails, EasyMail MUST NOT automatically offer a normal password as a fallback. First show the specific cause and recommended next step. Switching to another authentication method is allowed only if the provider explicitly supports it for that account and the user chooses it.

# 28\. Default configuration values

|Setting|Default|
|-|-|
|Language|cs-CZ|
|Message body view|Plain text|
|Remote images|Block|
|HTML|Disabled until approved by audit|
|Header download|Automatic|
|Body download|On open|
|Body prefetch|Disabled|
|Attachment download|On demand|
|Draft autosave|After 30 seconds of inactivity|
|Undo-send|5 seconds; range 0–30 seconds|
|Single-letter shortcuts|Disabled|
|Permanent-delete confirmation|Enabled; cannot be disabled|
|Automatic remote-content loading|Never|
|SMTP retry after ambiguous result|Never automatically|
|Synchronization|At startup, manually and then at a user-configurable interval; use IDLE when available|
|Message-content logging|Disabled|
|Database encryption|Mandatory|

# 29\. Acceptance criteria for the first functional version

The first internal alpha MUST complete this entire scenario without manual database intervention:

1. The user starts the application and unlocks the local encrypted store.
2. The user adds one IMAP/SMTP account using OAuth or secure manual setup.
3. The application displays the folder tree and downloads Inbox headers.
4. The user navigates to the message list and opens a message using only the keyboard.
5. The screen reader announces sender, subject, date, security summary and body.
6. The user saves an attachment to a chosen folder and the application safely announces the result.
7. The user creates a draft, closes the editor, reopens it and finds the content intact.
8. The user sends a message; the application stores it in the outbox, sends it and marks it sent only after confirmation.
9. When the network is disconnected, the draft remains intact and the outgoing message waits safely.
10. After application restart, state is restored, the database remains readable and no duplicate send occurs.

Automate this scenario wherever technically possible and verify it manually with screen readers. Add further features only after this scenario passes.

\---

# PART III — AIDER OPERATING CONTRACT

# 30\. How Aider must work in this repository

This section adapts the normative product specification to Aider's repository-editing workflow. It does not authorize Aider to change product requirements.

## 30.1 Source-of-truth hierarchy

Use this priority order:

1. This `EasyMail\_Aider\_AI\_Implementation\_Specification.md`.
2. Explicit, recorded decisions from the project owner that amend this specification.
3. Existing architecture and code, but only where they do not conflict with items 1–2.
4. Earlier project documents and informal notes.

If the repository contains a Czech source specification, keep it as the human-language reference. This English document is the agent-facing implementation contract. If a discrepancy is found, STOP and report it; do not silently choose one.

## 30.2 Initial repository inspection — before editing

At the beginning of a new Aider session, inspect the repository before proposing or making changes:

* Read `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, this specification and all relevant `docs/` files.
* Inspect the complete directory tree, current Git status, recent commits and existing tests.
* Identify implemented, partially implemented, mocked and missing components.
* Identify build/test commands from the repository itself; do not invent commands.
* Report the current state and propose a small next implementation step.

Do not overwrite or reorganize an existing working architecture simply to match the recommended directory tree. First compare it with the required architecture and document any justified migration.

## 30.3 Incremental implementation policy

* Work in small, coherent, reviewable changes.
* Prefer a vertical slice that compiles and has tests over broad scaffolding.
* Before editing, state the intended files, behavior and acceptance tests.
* Do not modify unrelated files.
* Do not make large speculative refactors.
* After each change, run the narrowest relevant tests, then broader tests when practical.
* Inspect the final diff for accidental changes, secrets, generated files and formatting noise.
* Summarize changed files, behavior, tests run, test results and known limitations.
* Do not claim a test passed unless it was actually run and its result observed.
* Do not commit, push, tag, publish or release unless the project owner explicitly asks.

## 30.4 Planning and approval gates

Aider MUST stop and ask the project owner before:

* Changing a closed architectural decision from section 1.
* Introducing a new runtime dependency or changing a major dependency.
* Changing a public DTO, database schema contract or persistent data format in a breaking way.
* Changing authentication, OAuth scopes, token storage, cryptography or TLS behavior.
* Changing message deletion, move, retry or send semantics.
* Relaxing an accessibility requirement or changing a default shortcut.
* Adding an external service, telemetry, analytics or a network endpoint.
* Performing destructive operations or deleting user data.
* Making a change whose security or delivery semantics are ambiguous.

The agent may make routine implementation choices within the specification, but MUST document consequential choices as ADRs.

## 30.5 Code quality and conventions

* Rust is the authoritative owner of domain, protocol, persistence and security logic.
* Python/wxPython is the presentation layer only.
* Keep the PyO3 boundary narrow, typed, versioned and documented.
* Use structured errors; never expose internal exception text as a stable API.
* Keep GUI callbacks short. Never block the GUI thread on I/O, database work, parsing or network calls.
* Every asynchronous request must have defined cancellation and shutdown behavior.
* Avoid global mutable state except the explicitly owned runtime/backend lifecycle.
* Keep functions and modules cohesive; avoid oversized files and duplicated business rules.
* Add comments to explain non-obvious constraints, not to narrate obvious code.
* Follow existing formatting/lint rules; do not introduce a second style system.

## 30.6 Tests required for every change

Select tests based on the changed layer:

* Rust domain/state changes: unit tests, including state transitions and invalid transitions.
* Storage changes: encrypted temporary database tests, migration tests, backup/restore tests where applicable.
* Protocol changes: controlled IMAP/SMTP integration tests, including failure and cancellation.
* PyO3/DTO changes: serialization, schema compatibility, error mapping and cancellation tests.
* UI changes: keyboard navigation, focus, accessible names/roles/states, dialog lifetime and screen-reader checks.
* Security changes: negative tests proving unsafe behavior is rejected.
* Bug fixes: a regression test that fails before the fix and passes afterward.

A test that only checks that a function returns without error is insufficient for security-sensitive behavior.

## 30.7 Security rules for the agent

* Never ask the user to paste an API key, OAuth token, email password or private message into chat or source code.
* Never write credentials to tracked files, shell history, logs, tests, screenshots or diagnostic bundles.
* Never hard-code secrets, even in examples that look realistic.
* Use environment variables or the relevant OS secret store for credentials.
* Do not print environment variables that may contain secrets.
* Do not run commands that dump credential stores or token caches.
* Do not disable certificate verification, TLS hostname validation, SQLCipher encryption or security checks to make tests pass.
* Use synthetic test accounts and fixtures only.
* Treat all email content, MIME parts, filenames, URLs and server responses as hostile input.
* If a secret is accidentally exposed, stop, report the exposure and recommend rotation; do not copy it elsewhere.

## 30.8 Aider API key and model configuration

The project owner intends to use Aider with an API key. The key is for Aider's model provider, not an application credential and not an EasyMail runtime secret.

* Configure the key in the shell environment using the environment variable required by the selected provider.
* Do not put the key in this specification, repository files, `.aider.conf.yml`, `.env` files tracked by Git, command examples, prompts or source code.
* If a local `.env` file is used by the developer's environment, it MUST be excluded by `.gitignore` and MUST NOT be committed. Prefer the provider's documented environment-variable mechanism.
* Do not echo or print the key when checking configuration.
* Keep provider/model selection in local Aider configuration only if it contains no secret.
* The exact environment-variable name depends on the API provider. Use that provider's current official documentation; do not guess.
* Do not assume that an API key automatically grants access to every model. Select a model actually enabled for the user's provider account.
* Never use the Aider API key inside EasyMail. EasyMail must use its own provider OAuth/client configuration and OS-backed storage as specified above.

## 30.9 Suggested Aider repository files

The project MAY include the following files:

* `.aider.conf.yml` — non-secret Aider preferences, model alias and safe defaults.
* `.aiderignore` — generated files, build artifacts, local credentials and irrelevant large files.
* `CONVENTIONS.md` — concise repository-specific coding conventions.
* `docs/adr/` or `docs/decisions/` — architecture decision records.
* `.env.example` — variable names and placeholder descriptions only; never real values.

Do not create these files automatically if the repository already has an equivalent setup. Never add a real API key to any of them.

## 30.10 Aider session startup prompt

Use the following text as the initial instruction in a new Aider session:

> You are implementing EasyMail 3.0. Before editing, read `EasyMail\_Aider\_AI\_Implementation\_Specification.md` and inspect the repository, Git status, architecture, documentation and tests. This specification is binding. Do not guess where requirements are ambiguous; ask the project owner. Work incrementally in small reviewable changes. Preserve the existing working architecture unless a documented requirement requires a change. Never expose or hard-code secrets. Do not disable TLS, encryption or accessibility behavior. Before each change, state the plan and acceptance tests. After each change, run relevant tests, inspect the diff and report exact results. Do not commit or push unless explicitly instructed. Begin with repository assessment and recommend the smallest useful next step; do not start a broad implementation automatically.

## 30.11 Required completion report

At the end of every implementation task, report:

1. **Implemented:** exact behavior added or changed.
2. **Files changed:** paths and purpose.
3. **Tests run:** exact commands and observed results.
4. **Not tested:** anything that could not be verified and why.
5. **Security/accessibility impact:** relevant review and remaining risks.
6. **Known limitations:** incomplete work, assumptions and follow-up tasks.
7. **Next step:** one small, concrete recommendation.

Never use “complete”, “fully accessible”, “secure” or “production-ready” unless the corresponding acceptance criteria and tests support the claim.

\---

# 31\. Final instruction to Aider

Implement the product described here, not a simplified imitation. Correctness, data integrity, accessibility, privacy and predictable behavior take precedence over implementation speed and feature count. If a requirement cannot be met with the current dependency or platform, explain the limitation and present evidence-backed alternatives. Do not silently weaken the requirement.

**End of EasyMail 3.0 Aider AI Implementation Specification.**

