# ADR 0005 — Server-first message operations, rule scope, settings storage

**Status:** Accepted — owner decision for §4.3 (Martin Baláž, 2026-11-20); the
rest are implementation choices within the specification.
**Spec references:** §4.1, §4.3, §6.4, §11.1, §13, §14, §15, §16, §26, §27.3, §27.4, §28

## Context

Many menu items had no handler, and several working-looking functions were
mock-ups: "Delete to Trash" expunged the whole folder on the server and
ignored errors, Move/Copy only emitted an event, MBOX import counted messages
and discarded them, rules were free text that never ran, settings and
shortcut changes were not stored, and the event log showed invented lines.

## Decisions

1. **Message operations (§4.3)** live in `easymail_core::imap_ops` and run on
   the server first; the local cache changes only after the server confirmed:
   * Delete = move to the account's `\Trash` folder (`UID MOVE`, or `UID COPY`
     + `\Deleted` + expunge of only that message). No Trash known → error,
     never a silent permanent delete.
   * Shift+Delete (always confirmed) = `\Deleted` + `UID EXPUNGE` (UIDPLUS);
     without UIDPLUS a plain `EXPUNGE` only when `UID SEARCH DELETED` shows no
     other marked message; otherwise the flag is removed again and an error is
     reported.
   * A connection lost after a command was sent is `IMAP_CONFLICT` /
     `imap.result_unknown`; the next sync re-checks.
2. **Trash / Junk / Drafts detection** uses RFC 6154 flags and well-known
   names (`imap_folders::special_use`).
3. **Menus and shortcuts (§13, §26)** are generated from the registry; an item
   is enabled only if the window has a handler (`test_menu_coverage.py`
   fails otherwise). Frame accelerators are built from the registry for
   actions that are not in a menu; nothing is hard-coded. In a text field,
   Delete / Shift+Delete and clipboard keys edit text.
4. **Single-letter shortcuts** are a separate, per-action alternative
   (`single_letter`, off by default) and work only when the global safe mode
   is off (§11.1, §27.3, §28).
5. **Settings** are one versioned JSON document in `app_settings` (migration
   0006) inside the encrypted database; unknown keys are kept. Locked
   settings (§28) cannot be changed. Shortcut overrides use the `keybindings`
   table. Both apply without a restart.
6. **Rules (§14)** are structured (all-of conditions on From/To/Subject; one
   action: mark read, star, move to a folder of the rule's account). Scope:
   new inbox messages of an incremental sync — never the first download of a
   mailbox — or the cached inbox on explicit "Použít nyní". Delete/forward
   actions are not offered. Results arrive as `rule.applied`; the cache
   follows only on success.
7. **Import/export (§15)**: EML/MBOX export use the exact server bytes; MBOX
   import requires an explicit variant (mboxrd/mboxo), is analysed and
   confirmed first, skips malformed items and stores messages with IMAP
   `APPEND` into a chosen server folder. vCard import previews new / changed /
   identical contacts and changes existing ones only after confirmation.
8. **Database maintenance (§26.5)**: checkpoint, encrypted backup with
   `sqlcipher_export`, verification by opening the backup (integrity check +
   row counts), and only then VACUUM.
9. **Work offline (§6.4)**: the core refuses network operations with
   `NETWORK_UNAVAILABLE` / `app.offline`; queued mail stays queued and is sent
   when going online.
10. **Event log (§16)** records type, state and error code of backend events
    of the session only; no subjects, bodies or server texts; addresses are
    masked.

## Consequences

* Header sync now also fetches `Content-Type`, `In-Reply-To` and
  `References`; messages synced before this change have no attachment
  indicator (shown as unknown, not as "no attachments") and thread by subject.
* Inbox and Sent are synchronised on every sync. Trash, Junk and custom
  folders are synchronised on demand (`sync.folder`) when the user opens
  them, and the open one again with every F5, periodic sync and return to
  online mode; their message ids are `{account}:M<hex of remote name>:{uid}`, so
  every operation addresses the right mailbox. Rules never run on them.
  The folder tree follows the hierarchy from the LIST delimiter
  (`folders.parent_id`); children of special folders appear under the fixed
  node (e.g. `INBOX.Archiv` under Doručená pošta) and `\Noselect` folders are
  labelled "obsahuje jen podsložky" and are never opened.
  After a sync whose LIST ended with OK, folders the server no longer lists
  are removed with their cached messages in one transaction (never INBOX,
  never after an incomplete LIST; still-listed children are re-parented
  first). The user is told the folder, the number of cached messages removed
  and how many rules still move mail there; an open removed folder is closed
  with an explanation. Rules are not changed automatically.
  Delete inside Trash is a confirmed permanent delete; "Není nevyžádaná
  pošta" in Junk moves the message back to INBOX.
* Renamed folders: when a stored folder with cached mail is missing from a
  complete LIST and exactly one new folder has the same UIDVALIDITY (STATUS),
  it is treated as a rename. Cached messages, bodies, search index and
  move-rule targets move to the new name (`folders.renamed`); ambiguous cases
  are handled as removal + new folder.
* Rules whose target folder no longer exists are not run. The user is told
  once (`rule.target_missing`); the rules dialog marks them and offers
  "Změnit cílovou složku…".
* The folder open in the UI is synchronised inside `sync.all` over the
  account's connection (`extra_folders`), not by a second request.
* Read / star changes are applied on the server first. Offline (or when the
  network is unavailable) they are stored as pending in `app_settings`
  (`pending_flags`, last change per message wins), shown as "čeká na
  připojení" and applied on start and when going online
  (`flags.pending_applied`).
* `DELIVERY_UNKNOWN` can be resolved by searching the Sent folder for the
  Message-ID (`UID SEARCH HEADER Message-ID`). Found → `SENT` (`reconciled`);
  not found proves nothing and the state stays.
* Headers of messages stored by older versions (no Content-Type / threading
  fields) are fetched again during sync, at most 500 per folder and sync.
* MBOX export fetches messages over one connection per account and folder.
* Setting "Synchronizovat všechny složky" (off by default, owner's decision
  2026-11-21): every other selectable folder is synchronised after Inbox, Sent
  and the open folder, in the same connection; rules still run on the inbox only.
* Protocol steps are unit-tested with a scripted fake server and, in
  `crates/easymail-core/tests/greenmail.rs`, against a real GreenMail server
  over TLS (feature `integration-tests`, see CONTRIBUTING).
