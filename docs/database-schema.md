# Database schema

One SQLCipher 4 database (`easymail.db`; SQLCipher 4.20 / SQLite 3.54.1 since 2026-11-22, files of
earlier 4.x builds open unchanged), encrypted with a random 256-bit key from
the OS credential store. Foreign keys are enforced; WAL journal mode. The FTS5
index is inside the same encrypted database (§14).

## Entities

```text
accounts 1─* folders (parent_id → folders, ON DELETE CASCADE)
accounts 1─* messages *─1 folders
messages 1─1 message_bodies, messages 1─* attachments, messages 1─1 fts_keys 1─1 messages_fts (by triggers)
accounts 1─* drafts, accounts 1─* outbox
contacts, rules, keybindings, app_settings, sync_state, schema_migrations (stand-alone)
```

| Table | Purpose | Notes |
|---|---|---|
| `accounts` | Account settings (no secrets) | `password` column removed by migration 0003; credentials are in the OS store |
| `folders` | Server folders | `UNIQUE(account_id, remote_name)`; `parent_id` from the LIST delimiter; `sync_state = 'noselect'` for `\Noselect` |
| `messages` | Synced headers | `UNIQUE(account_id, folder_id, uidvalidity, uid)`; `envelope` JSON: from, to, subject, mailbox, content_type, in_reply_to, references |
| `message_bodies` | Plain-text body cache | fetched on open or prefetch |
| `attachments` | Attachment metadata | names are indexed for search |
| `messages_fts` | FTS5 index | sender, recipients, subject, body, attachment names; kept current by triggers; `remove_diacritics 2`; its rowid is `fts_keys.fts_rowid` |
| `fts_keys` | Key of each message's index row (migration 0007) | explicit INTEGER PRIMARY KEY (stable across VACUUM), `message_id` UNIQUE, `account_id`, `folder_id`, `uid`, `has_body`, `is_seen`, `is_flagged` (0008); used to order, filter and count matches without reading messages |
| `drafts` | Drafts | content JSON with revision |
| `outbox` | Outgoing queue | exact bytes, state, attempts, idempotency key; `envelope` JSON (migration 0005) with all recipients incl. Bcc |
| `contacts` | Address book | `UNIQUE(email_address)`, favourites |
| `rules` | Message rules | `conditions` = rule document, `actions` = action JSON |
| `keybindings` | Shortcut overrides | only differences from the defaults |
| `app_settings` | Versioned settings documents (migration 0006) | `app`, `pending_flags` |
| `sync_state` | Reserved for sync checkpoints | not used yet; state is derived from `messages` |
| `schema_migrations` | Applied migrations | |

## Migrations

| Version | Id | Change |
|---|---|---|
| 1 | `0001_initial_core_schema` | All base tables and the first FTS index |
| 2 | `0002_stage4_indexes` | Indexes; contacts table of older builds migrated |
| 3 | `0003_remove_password_storage` | Passwords moved to the OS store, column dropped |
| 4 | `0004_fulltext_index` | Working FTS index over sender, recipients, subject, body, attachments |
| 5 | `0005_outbox_envelope` | `outbox.envelope` |
| 6 | `0006_app_settings` | `app_settings` |
| 7 | `0007_keyed_fulltext_index` | `fts_keys`; index rebuilt with keyed rows and key-based triggers (down: back to the 0004 index, rebuilt) |
| 8 | `0008_flags_in_search_keys` | `fts_keys.is_seen`, `is_flagged`, kept by triggers on insert and flag change (down: columns and trigger removed) |

Migrations run in a transaction at start; each has a `down` script. Every
migration must be additive or come with a data-preserving upgrade path and a test.

## Retention

* Messages stay cached until the server copy is deleted or moved, the folder
  disappears from the server (the user is told how many cached messages were
  removed) or the account is removed (the user chooses whether local data is kept).
* Outbox items stay until the user removes them; drafts until sent or deleted.
* Backups (`backups/easymail-YYYYMMDD-HHMMSS.db`) are made by Database
  maintenance; they are encrypted with the same key and verified by opening them.
  They are not deleted automatically.
