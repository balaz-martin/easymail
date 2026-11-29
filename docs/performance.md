# Performance (§10.5)

## How to measure

```powershell
# Storage: encrypted database file, 100,000 messages, 20,000 cached bodies
cargo test --release -p easymail-storage --test perf -- --ignored --nocapture

# GUI thread: message list with 100,000 rows (default suite: 20,000)
$env:EASYMAIL_PERF_MESSAGES = "100000"
.venv\Scripts\python.exe -m pytest -q -s tests/python/test_performance_ui.py
```

Both fail when a target is missed. The UI test runs with 20,000 messages in
every `pytest` run.

## Results — 2026-11-21

Development PC: Intel Core i7-9700 (3.0 GHz, 8 cores), 32 GB RAM, Windows 11 Pro,
release build of the storage layer, database in the user's temporary directory.
This is not yet the defined reference PC of §10.5.

### Storage (100,000 messages, page of 200 rows, p95 of 40 runs)

| Measurement | Target | Result |
|---|---|---|
| First page of the inbox right after opening the encrypted database | < 250 ms | 7.9 ms |
| First page, database already open | < 250 ms | 0.5 ms |
| Full-text search, common word (12,500 hits), page and counts | < 500 ms | 38.6 ms |
| – first page only (shown at once) | < 500 ms | 28.5 ms |
| – counts only (all matches, unsearched bodies) | | 3.8 ms |
| Full-text search, rare term | < 500 ms | 3.1 ms |
| Full-text search, words in bodies | < 500 ms | 26.5 ms |
| Unread filter without text | < 500 ms | 21.3 ms |

Writing the 100,000 test messages with 20,000 bodies takes 19 s (126 s before
migration 0007). Database size with this data: 68 MiB.

### GUI thread (100,000 messages)

| Measurement | Target | Result |
|---|---|---|
| Show a loaded folder (prepared in the background) | < 50 ms | 12.5 ms |
| Reload of a folder whose rows are all shown already | < 50 ms | 20.6 ms |
| Sync batch of 200 new messages | < 50 ms | 32.1 ms |
| Sync batch of 200 known messages | < 50 ms | 25.4 ms |
| Moving to another row with the keyboard, p95 | < 100 ms | 6.1 ms |

### Opening a large folder (80,000 messages in the inbox)

| Step | Before | After |
|---|---|---|
| First messages visible after selecting the folder | after the whole folder was loaded (several seconds) | at once: newest 200 rows, about 2 ms in the core |
| Whole folder loaded in the background | about 3.3 s (core 0.7 s, Python 2.6 s) | about 1.4 s (core 0.8 s, Python 0.6 s) |
| Database lock held while loading | the whole time | 165 ms (reading the rows only) |
| Storing 80,000 synced headers | 386 s | 22 s |

Arrowing through the folder tree opens a folder only once the selection
rests for 120 ms; work for a folder that was left is skipped.

### Moving through folders and messages (2026-11-28)

* One key press in the message list sends "selected" and "focused"; the row
  is handled once (the preview is not rebuilt, the cache not read twice).
* The preview reads the stored body with `peek_cached_message`, which never
  waits: when another thread holds the database (folder load, sync batch),
  `load_cached_message` reads it in a worker with the GIL released. Before,
  the GUI thread waited for the database lock while holding the GIL, up to
  the 165 ms of a large folder load.
* A body that is not stored is fetched from the server only once the
  selection rests for 150 ms; arrowing past messages downloads nothing.
* The attachment box is not rebuilt (no relayout) when neither the old nor
  the new message has attachments.
* Opening a folder takes its folder record from a cache instead of the
  database; the cache is dropped when the server's folder set changes.
* A folder opened again within 30 s is not synchronised again on opening
  (F5 and the periodic sync still do).

| Measurement (development PC) | Result |
|---|---|
| Row change with the real core and encrypted database, p95 (`test_navigation_speed.py`) | 5.9 ms |
| Row change, 100,000 messages, p95 | 5.1 ms |
| GUI thread while the database is busy (worker reads the cache) | < 50 ms, no wait |

## Fixed by these measurements

* **Every new message of a sync scanned the whole message table.** The
  lookup "is this message already stored" used `WHERE id = ? OR uid = ?`;
  `uid` alone has no index, so the `OR` forced a full scan for every new
  message: storing a large mailbox took minutes and held the database. The
  same pattern was in flag changes, moves and local deletes (and the `uid`
  fallback could also hit messages with that UID in other folders). Lookups
  use the primary key only now (386 s → 22 s for 80,000 headers).
* **Opening a large folder decoded all headers in Python.** The core now
  decodes RFC 2047 headers and parses the date for the list rows; the UI
  caches header cleaning and shows the first page before loading the rest.

* **Search sorted full rows of every match.** Searching a common word read
  and ordered the complete message row of all 12,500 matches (357 ms). The
  index is now keyed (migration 0007, `fts_keys`): matches are ordered by the
  UID kept next to the key, only the page's rows are read, and the counts come
  from the key table. The UI shows the first page at once and completes the
  announcement with the counts in a second step (38.6 ms in total).
* **Unread and starred filters parsed the flags of every message** in scope
  (224 ms). Read and starred state are kept in `fts_keys` since migration 0008
  and follow every flag change (21.3 ms).
* **Every index update scanned the whole index.** Saving a body, updating an
  envelope or deleting a message found its index row by an unindexed column.
  With the keyed index this is one lookup (filling 100,000 messages: 126 s → 19 s).
* **Inbox page scanned the whole table.** The unified inbox was selected with
  `UPPER(folder_id) LIKE '%:INBOX'`, which no index can serve: 367 ms for the
  first page of 100,000 messages. It now reads one indexed page per inbox and
  merges them (7.9 ms).
* **Loading a large folder froze the UI.** Header decoding, date parsing and
  sorting ran on the GUI thread: 1.2 s at 100,000 messages (4.5 s with the
  date sort). They now run in the loading thread; the GUI thread swaps the
  prepared result in.
* **Refreshing an already shown folder compared every message with every other
  one** (O(n²)): with 100,000 messages it would have taken minutes. Lookups now
  go through an id index.
* **Every row change scanned the whole list** when the message body arrived.
  The selected row is checked first now.
* **Live new mail and deletes with a screen reader on Linux (found and fixed
  2026-11-29).** With GTK's AT-SPI bridge loaded (Orca running) every list
  update reset the GTK model and rebuilt every row: 200 new messages into
  20,000 took about 85 ms on the GUI thread (106 ms measured on a shown
  window, 483 ms at 100,000). New mail on top and one deleted or moved
  message are now told to GTK as just that change (`ReportList.PrependItems`,
  `ReportList.DeleteItemAt`); the selected row stays selected. Removing a
  message from the lists takes one pass per list. Measured on Fedora 43 with
  Orca running, shown window
  (`test_shown_list_new_mail_and_delete_stay_within_budget`):

  | Messages | 200 new on top | Delete one |
  |---|---|---|
  | 20,000 | 12.2 ms | 6.7 ms |
  | 100,000 | 37.1 ms | 29.6 ms |

## Open

* The reference PC of §10.5 is not defined yet; repeat these measurements there.
* Not measured yet: a search announcing progress when it is slow, startup time,
  memory use with 100,000 messages (only headers are kept in memory; bodies are
  loaded per message).
