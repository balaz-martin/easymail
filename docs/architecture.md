# Architecture

Normative source: specification §3. Decisions: [decisions/](decisions/).

## Components

```text
┌──────────────────────────── Python / wxPython (GUI thread only) ───────────────────────────┐
│ app.py · ui/main_window.py (+ main_actions.py) · reader / composer / dialogs               │
│ actions/registry.py (Action Registry → menus, shortcuts, help) · settings.py               │
└───────────────▲──────────────────────────── commands, queries ─────────────────▲───────────┘
                │ events (poll_events on a wx.Timer)                              │ DTOs (JSON)
┌───────────────┴──────────────── crates/easymail-python (PyO3 facade) ──────────┴───────────┐
│ EasyMailCorePy: start / execute / query / poll_events / cancel / shutdown + typed methods  │
│ persistence thread: stores events (headers, folders, bodies) in the database               │
└───────────────▲───────────────────────────────────────────────────────────────▲───────────┘
┌───────────────┴──────── crates/easymail-core ───────────┐   ┌──────────── crates/easymail-storage ─┐
│ one Tokio runtime · IMAP sync · imap_ops (move/delete)  │   │ SQLCipher + FTS5 · migrations         │
│ SMTP · outbox_service · MIME · rules · transfer (MBOX,  │   │ repositories · backup / integrity     │
│ vCard) · OAuth2 · offline mode                          │   └───────────────────────────────────────┘
└───────────────▲─────────────────────────────────────────┘   ┌──────────── crates/easymail-crypto ──┐
                └─────────────────────────────────────────────│ OS credential store · database key   │
                                                              └───────────────────────────────────────┘
```

## Rules of the boundary

* Python never accesses SQL, IMAP, SMTP, MIME or cryptography (§3.1).
* `execute` returns a request id immediately; results arrive as events with a
  versioned envelope (§3.4). Commands that change durable state (outbox, drafts,
  settings) complete or fail before `execute` returns, so the UI never reports an
  unsaved success.
* Blocking facade methods (`move_message`, `get_message_source`, …) release the
  GIL and are called from worker threads; the GUI receives the result through
  `wx.CallAfter`.
* Errors carry a stable `code` and `message_key` (§3.5); the UI maps keys to Czech
  texts and never parses free text.

## Main data flows

**Sync (F5, timer, start).** `sync.all` → core connects per account, `LIST`s
folders, syncs INBOX, Sent and the folder open in the UI over one connection,
fetches only unknown UIDs (UIDVALIDITY-aware) and refreshes old headers in
batches → `folder.synced` / `folders.discovered` events → persistence thread
stores headers and folders, recognises renamed folders (same UIDVALIDITY),
removes folders the server no longer lists (only after a complete `LIST`), runs
rules on new inbox mail → `folders.updated`, `folders.renamed`,
`folders.removed`, `rule.applied` → UI updates the tree and list.

**Opening a message.** Cached body from the database at once; otherwise
`message.get_body` fetches it (BODY.PEEK) and the persistence thread stores it.

**Sending.** Composer saves the draft, then `enqueue_outbox` stores the exact
RFC 5322 bytes as `QUEUED` in the database and schedules the send after the
undo-send delay. `SENDING` is stored before the first byte goes out; the result
afterwards. See [protocol-behavior.md](protocol-behavior.md).

**Message operations.** Move, copy, delete, flags: server first
(`imap_ops`), local cache after confirmation. Offline flag changes are kept as
pending and applied when going online.

## Lifecycle

* `start`: open the encrypted database (key from the OS store; fails safely if
  unavailable), apply migrations, start the runtime, register stored accounts,
  restore the outbox (`SENDING` → `DELIVERY_UNKNOWN`), apply pending flag changes.
* `shutdown(timeout)`: stop accepting commands, end the runtime within the bound;
  queued messages stay queued on disk.
* Windows closed during an operation: results for destroyed windows are dropped.

## Threading

One Tokio runtime owned by the core; blocking I/O runs in `spawn_blocking` or in
facade calls with the GIL released. The persistence thread is the only writer of
sync results. wx objects are touched only on the GUI thread.
