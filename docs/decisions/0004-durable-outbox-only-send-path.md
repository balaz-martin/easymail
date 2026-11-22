# ADR 0004 — Durable outbox is the only send path

**Status:** Accepted — explicit decision of the project owner (Martin Baláž), 2026-11-19
**Spec references:** §1 (Sending), §7.1, §7.2, §12, §18.2, §28, §29 steps 8–10, §30.4

## Context

Two send paths existed and neither met §7.1:

* The composer called `send_composed_message`, which sent over SMTP directly:
  nothing was stored before transmission, there was no undo-send window, and
  `In-Reply-To` / `References` were dropped.
* `outbox.enqueue` kept the queue in a process-memory map only. A crash lost
  queued messages and could not detect an interrupted transmission. A missing
  account was reported as `SENT` without sending; a missing credential led to
  an attempt with an empty password. `FAILED_RETRYABLE` was never retried.

The `outbox` table stored only the message bytes. Bcc recipients are not part
of those bytes, so a stored message could not be sent correctly after a restart.

## Decision

1. `send_composed_message` is removed from the core and the PyO3 facade. The
   only way to send is `EasyMailCorePy.enqueue_outbox` (or the `outbox.enqueue`
   command).
2. `easymail_core::outbox_service::OutboxService` owns the queue. Every state
   change is written to an `OutboxStore` **before** the next step:
   `QUEUED` before `enqueue` returns, `SENDING` before the first byte goes to
   the server, the result right after. If `SENDING` cannot be stored, nothing
   is transmitted. If a result cannot be stored, the row stays `SENDING` and
   becomes `DELIVERY_UNKNOWN` at the next start.
3. The application store is `DbOutboxStore` (PyO3 crate) over the encrypted
   database. Migration 0005 adds `outbox.envelope` (JSON: sender, all
   recipients including Bcc, subject, undo-send delay, source draft id).
   Additive; existing rows get `{}`, and a sendable row without recipients is
   marked `FAILED_PERMANENT` instead of being sent without its Bcc.
4. Startup recovery (`restore_outbox`, owner-approved): `SENDING` →
   `DELIVERY_UNKNOWN` (never resent automatically); `QUEUED` is sent after its
   undo-send delay again (at least 3 s, so accounts are registered first);
   `FAILED_RETRYABLE` keeps its retry time.
5. Automatic retry only for `SmtpDeliveryResult::Retryable` (failures before
   the message data was transmitted, or a 4xx reply): at most 5 attempts,
   delay 30 s × 2^(n−1), capped at 30 min, plus up to 20 % jitter. Then
   `FAILED_PERMANENT`.
6. A missing account or a non-retryable credential problem is
   `FAILED_PERMANENT` with an explanation; it is never reported as sent.
7. User actions: `outbox.cancel_send` (only while `QUEUED`), `outbox.retry`
   (from failed states; from `DELIVERY_UNKNOWN` only with
   `confirm_possible_duplicate: true` after a second confirmation in the UI),
   `outbox.discard` (not while queued or sending), `outbox.send_pending`
   (Ctrl+M; skips messages still inside their undo-send window).
8. The composer saves the draft before queueing and passes its id. The draft is
   deleted only when the message is confirmed `SENT`, so a cancelled, failed or
   ambiguous send keeps the text. The drafts view marks a draft whose message is
   still queued/ambiguous and warns before reopening it (possible duplicate).
9. Attachments are read and encoded (76-character base64 lines) at enqueue
   time; an unreadable or malformed attachment is an error, never an empty part.
10. Events carry no subject, body or server text (§3.4); the UI reads details
    through the `outbox.list` / `outbox.get` queries, which never return the
    message bytes.

## Consequences

* The undo-send delay is the §28 default of 5 s; the Settings dialog does not
  persist settings yet, so a user-chosen delay is not applied.
* There is no SMTP integration test against a controlled TLS server yet; the
  state machine is tested with injected delivery outcomes and an encrypted
  database, including a simulated crash during transmission.
* Reconciliation against the server's Sent folder (§7.1 "subsequent
  reconciliation") is manual: the user checks Sent mail and resends or
  discards.
