# IMAP, POP3 and SMTP behaviour

Normative sources: specification §4.2, §4.3, §6, §7. Decisions: ADR 0004, 0005, 0011.

## Connections

* TLS: implicit TLS (993/995/465) or STARTTLS / STLS; certificate and host
  name are always validated, and there is no silent downgrade. The only
  unencrypted mode is the explicit `plaintext` choice of ADR 0011 (testing
  old servers), which needs the user's confirmation and is never a fallback.
* POP3 (ADR 0011): keep on server (no `DELE`), headers by `TOP n 0`, bodies
  by `RETR`, identity by `UIDL`; one local Inbox, flags and deleting local
  only, no server folders, no IDLE.
* Authentication: password / app password from the OS store, or XOAUTH2 for
  Gmail and Microsoft 365. An OAuth failure never falls back to a password.
* Every address the host name resolves to is tried in order (IPv6 and IPv4),
  so a server reachable over one address family is still reached.
* "Work offline" (§6.4): no network operation starts; commands that need the
  network fail with `NETWORK_UNAVAILABLE` / `app.offline`.

## Message identity

`(account, folder, UIDVALIDITY, UID)`; local ids are
`{account}:INBOX:{uid}`, `{account}:SENT:{uid}` or `{account}:M<hex of folder name>:{uid}`.
Sequence numbers are never stored. A UIDVALIDITY change replaces only that
folder's cache.

## Synchronisation

1. Connect, authenticate, `LIST "" "*"` (folders, delimiters, `\Noselect`,
   special-use flags and well-known names for Trash / Junk / Drafts).
2. Recognise renamed folders: a stored folder with cached mail is missing and
   exactly one new folder has the same UIDVALIDITY (`STATUS`); ambiguous → not a rename.
3. INBOX, the first Sent folder and the folder open in the UI, then, with the
   setting "Synchronizovat všechny složky" (off by default), every other
   selectable folder: fetch headers of UIDs not stored yet (chunks of 200),
   then refresh up to 2,000 older headers that lack Content-Type / threading
   fields. The stored state of every folder is passed along, so each folder
   fetches only new mail.
   Then, for the messages stored before (same UIDVALIDITY), the read / star
   state as the server has it now (`syncing_flags`): `UID SEARCH UNSEEN` and
   `UID SEARCH FLAGGED`, compared with the stored UIDs, plus the UIDs the
   server no longer has (`UID SEARCH ALL` finished with OK; an empty folder
   counts too). The cache follows (`folder.flags` → `messages.flags_updated`
   for the open list), except changes the user made locally that still wait
   for the server or were made in the last two minutes.
4. Store folders (parent from the delimiter, only if the parent is listed);
   after a `LIST` that ended with OK, remove folders the server no longer has
   (never INBOX) and report what was removed.
5. Run rules on new inbox mail of an incremental sync (never on the first download).

IMAP IDLE (§6.2; setting "Okamžitě zjišťovat novou poštu", on by default): one
watcher thread per signed-in account keeps its own connection on INBOX
(`EXAMINE`, read-only) in `IDLE`. `EXISTS`, `EXPUNGE`, `VANISHED` or `FETCH`
lines end the IDLE (`DONE`) and report `mailbox.changed`; the UI then runs the
usual incremental `sync.account` (one sync per burst, 1.5 s delay). IDLE is
renewed every 9 minutes (a silently dropped connection is noticed); a lost connection is retried after 5 s doubling to
5 min (±20 % jitter). Without the IDLE capability (Seznam.cz) the same connection
sends `NOOP` every 60 s and reports the `EXISTS` / `EXPUNGE` / `FETCH` lines of the
answer the same way (`idle.started` with `mode: "noop"`). Authentication problems stop the watcher (`idle.stopped`). Work
offline, account removal, closing the window and shutdown close the
connections within about 5 s.

Opening a folder fetches its new headers at once in its own connection
(`sync.folder`), without waiting for a running sync of a large inbox. For
Sent the UI asks with `role: "sent"`: the core finds the folder in its LIST
and stores the messages under the Sent role (also when Sent is opened by
name), so they never appear twice.

Bodies are fetched on open (`BODY.PEEK[]`, so not marked read); prefetch is
opt-in.

Attachment indicator: with every header batch `UID FETCH (UID BODYSTRUCTURE)`;
a part with the disposition `attachment`, a `filename`, or a `name` on a
non-text part counts (signatures such as `smime.p7s` do not). Stored as
`envelope.has_attachments`; without an answer the list estimates from the
top-level Content-Type. Older rows are refreshed in batches of 2,000.

Sender authentication (§9.3): from the raw message the core takes the topmost
`Authentication-Results` header whose authentication service id belongs to the
account's provider (domain of the IMAP server and of the address; Gmail also
`google.com`, Microsoft `outlook.com` / `office365.com` / `microsoft.com`). Headers of
other ids are ignored, as a sender can write them. DMARC decides; without DMARC
an aligned DKIM or SPF pass. The result is stored with the body
(`message_bodies.source_metadata`) and shown in the preview header and the
reading window; a failure is announced. No DNS queries of its own. Attachments are decoded from the cached message only when saved.

## Message operations (§4.3)

| Operation | IMAP | Without the capability |
|---|---|---|
| Move | `UID MOVE` | `UID COPY` + `\Deleted` + expunge of only that message |
| Copy | `UID COPY` | — |
| Delete | move to `\Trash` | no Trash → error, never a permanent delete |
| Delete in Trash / Shift+Delete | `\Deleted` + `UID EXPUNGE` (UIDPLUS) | plain `EXPUNGE` only if `UID SEARCH DELETED` finds no other message; otherwise the flag is removed and an error reported |
| Read / star | shown in the list at once, then `UID STORE ±FLAGS.SILENT`; a refusal puts the old state back. Viewing a message marks it read (setting, optional delay) | offline: kept as pending, applied when online (see below) |
| New folder | `CREATE` (+`SUBSCRIBE`); subfolder name uses the parent's delimiter from `LIST` | `NIL` delimiter or `\Noinferiors` → error |
| Rename folder | `RENAME` at the same level (parent and delimiter from `LIST`), subscription moved; cache, search index and move rules follow | INBOX, special folders and folders with subfolders are refused |
| Delete folder | `UNSUBSCRIBE` + `DELETE` after a confirmation that names the server's message count; cache removed, rules that moved mail there are reported | INBOX, special folders and folders with subfolders are refused |
| Empty Trash | `STORE 1:* +FLAGS (\Deleted)` + `EXPUNGE` in Trash, after confirmation | — |

### Offline changes and other clients (§6.4)

Each pending read / star change keeps the state before the first offline
change (`base`); changing it back offline cancels the item, so nothing is sent.
When online again every item is applied only after `UID FETCH uid (FLAGS)`:

* the server still has the old state → `UID STORE`;
* another client already made the same change → nothing is written;
* the message (or its folder) is gone, deleted or moved by another client →
  a conflict reported to the user with the subject; the next sync updates the cache;
* no connection or sign-in → the item and all later ones are kept for the next time.

Without CONDSTORE (`UNCHANGEDSINCE`) the time between the FETCH and the STORE
is not protected; for a single on/off flag the only effect is that a change
made by another client in that moment is followed by the user's one.

A connection lost after a command was sent → `IMAP_CONFLICT` / `imap.result_unknown`;
the local cache is not changed and the next sync re-checks.

## Outbox and SMTP (§7)

States: `QUEUED → SENDING → SENT`, plus `FAILED_RETRYABLE`, `FAILED_PERMANENT`,
`CANCELLED`, `DELIVERY_UNKNOWN`.

* The exact message bytes and the envelope (all recipients incl. Bcc) are stored
  before anything is sent; retries never change the content.
* Undo-send: 5 s by default (0–30 s); cancel works only while `QUEUED`.
* `SENDING` is stored before transmission. A crash during sending leaves
  `SENDING`, which the next start turns into `DELIVERY_UNKNOWN`.
* Timeout or broken connection after `DATA` → `DELIVERY_UNKNOWN`, never retried
  automatically. The user can check the Sent folder by Message-ID (found →
  `SENT`; not found proves nothing), resend after a duplicate warning and a
  second confirmation, or discard.
* Retryable failures (before the data was sent, 4xx): at most 5 attempts,
  30 s × 2ⁿ⁻¹ (max 30 min) with up to 20 % jitter. 5xx → `FAILED_PERMANENT`.
* Missing account or credential → `FAILED_PERMANENT` with an explanation; never "sent".
* The draft is deleted only when the message is `SENT`.

## Import / export (§15)

* EML / MBOX export use the exact server bytes; MBOX is written as mboxrd, one
  connection per account and folder.
* MBOX import: explicit variant (mboxrd / mboxo), analysis and confirmation
  first, malformed entries skipped, messages stored with `APPEND` into a chosen
  server folder; a lost connection stops the import and reports what is unknown.
