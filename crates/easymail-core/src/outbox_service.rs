//! Durable outgoing queue (specification sections 7.1, 7.2, 18.2 and 29).
//!
//! Every state change of an outgoing message is written to an [`OutboxStore`]
//! (the encrypted database in the application) *before* the next step runs:
//!
//! * a message is stored as `QUEUED` before `enqueue` returns, so the composer
//!   only reports success for a message that is safely on disk;
//! * `SENDING` is stored before any byte goes to the SMTP server, so a crash
//!   mid-transmission is detected at the next start ([`OutboxService::restore`])
//!   and turned into `DELIVERY_UNKNOWN` — never into an automatic resend;
//! * only classified, safely repeatable failures are retried automatically,
//!   with exponential backoff, jitter and an attempt limit;
//! * `DELIVERY_UNKNOWN` is never retried automatically; the user may requeue it
//!   only after explicitly accepting a possible duplicate.
//!
//! The network attempt itself is passed in as a closure, which keeps this
//! module free of I/O and lets tests drive every outcome deterministically.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::outbox::{OutboxItem, OutboxState};
use crate::smtp::SmtpDeliveryResult;
use crate::{CoreError, CoreResult, ErrorCode, EventEnvelope};

/// Automatic attempts for safely repeatable failures before giving up (§7.1).
pub const MAX_AUTOMATIC_ATTEMPTS: u32 = 5;
/// First automatic retry delay; doubles per attempt.
pub const RETRY_BASE_DELAY: Duration = Duration::from_secs(30);
/// Upper bound for one retry delay.
pub const RETRY_MAX_DELAY: Duration = Duration::from_secs(30 * 60);
/// Maximum undo-send window (§7.2).
pub const MAX_SEND_DELAY_SECONDS: u32 = 30;

/// Persistent storage of outbox items. Implementations must make `save`
/// durable before returning; an error means the state change did not happen.
pub trait OutboxStore: Send + Sync {
    /// Insert or replace the full item (state, attempts, errors, bytes).
    fn save(&self, item: &OutboxItem) -> CoreResult<()>;
    /// Remove the item.
    fn delete(&self, id: &str) -> CoreResult<()>;
    /// All stored items (any state), oldest first.
    fn load_all(&self) -> CoreResult<Vec<OutboxItem>>;
}

/// In-memory store for tests and for a core started without a database.
#[derive(Default)]
pub struct MemoryOutboxStore {
    items: Mutex<HashMap<String, OutboxItem>>,
    /// Test hook: make the next `save` calls fail.
    pub fail_saves: std::sync::atomic::AtomicBool,
}

impl OutboxStore for MemoryOutboxStore {
    fn save(&self, item: &OutboxItem) -> CoreResult<()> {
        if self.fail_saves.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.save_failed"));
        }
        self.items.lock().unwrap().insert(item.id.clone(), item.clone());
        Ok(())
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        self.items.lock().unwrap().remove(id);
        Ok(())
    }

    fn load_all(&self) -> CoreResult<Vec<OutboxItem>> {
        let mut all: Vec<OutboxItem> = self.items.lock().unwrap().values().cloned().collect();
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(all)
    }
}

/// What the scheduler should do after an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptOutcome {
    /// Nothing more to do automatically (sent, failed for good, ambiguous, cancelled).
    Done,
    /// Try again after this delay (safely repeatable failure).
    RetryAfter(Duration),
}

type Emit = Arc<dyn Fn(EventEnvelope) + Send + Sync>;

/// The outbox: in-memory view plus the durable store behind it.
#[derive(Clone)]
pub struct OutboxService {
    items: Arc<Mutex<HashMap<String, OutboxItem>>>,
    store: Arc<dyn OutboxStore>,
    emit: Emit,
}

fn event(kind: &str, item: &OutboxItem, request_id: Option<String>) -> EventEnvelope {
    // No subject, body or server text in events (§3.4); the UI reads details
    // through the `outbox.list` query.
    EventEnvelope::new(kind, request_id).with_account_id(item.account_id.clone()).with_payload(serde_json::json!({
        "outbox_id": item.id,
        "account_id": item.account_id,
        "status": item.state.as_str(),
        "attempt_count": item.attempt_count,
        "next_retry_at": item.next_retry_at,
        "send_delay_seconds": item.send_delay_seconds,
    }))
}

/// Backoff for the `attempt`-th failure (1-based) with up to 20 % jitter.
pub fn retry_delay(attempt: u32) -> Duration {
    let exp = RETRY_BASE_DELAY.saturating_mul(1u32 << attempt.saturating_sub(1).min(16));
    let base = exp.min(RETRY_MAX_DELAY);
    let jitter_permille = (uuid::Uuid::new_v4().as_u128() % 201) as u32; // 0..=200 ‰
    base + base * jitter_permille / 1000
}

impl OutboxService {
    pub fn new(store: Arc<dyn OutboxStore>, emit: Emit) -> Self {
        Self { items: Arc::new(Mutex::new(HashMap::new())), store, emit }
    }

    pub fn get(&self, id: &str) -> Option<OutboxItem> {
        self.items.lock().unwrap().get(id).cloned()
    }

    /// Items for the UI, oldest first, optionally for one account.
    pub fn list(&self, account_id: Option<&str>) -> Vec<OutboxItem> {
        let mut all: Vec<OutboxItem> = self
            .items
            .lock()
            .unwrap()
            .values()
            .filter(|i| account_id.is_none_or(|a| i.account_id == a))
            .cloned()
            .collect();
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        all
    }

    /// Store a new `QUEUED` message. Returns only after it is durable; on a
    /// storage error nothing is queued and the caller keeps the draft.
    pub fn enqueue(&self, mut item: OutboxItem, request_id: Option<String>) -> CoreResult<OutboxItem> {
        if item.recipients.is_empty() {
            return Err(CoreError::new_code(ErrorCode::SmtpRejected, "smtp.no_recipients"));
        }
        item.state = OutboxState::Queued;
        item.send_delay_seconds = item.send_delay_seconds.min(MAX_SEND_DELAY_SECONDS);
        self.store.save(&item)?;
        self.items.lock().unwrap().insert(item.id.clone(), item.clone());
        (self.emit)(event("outbox.enqueued", &item, request_id));
        Ok(item)
    }

    /// Apply a state change under the lock and persist it; on a storage error
    /// the in-memory item is restored, so memory never runs ahead of disk.
    fn transition(&self, id: &str, change: impl FnOnce(&mut OutboxItem) -> CoreResult<()>) -> CoreResult<OutboxItem> {
        let mut map = self.items.lock().unwrap();
        let item =
            map.get_mut(id).ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "outbox.not_found"))?;
        let before = item.clone();
        change(item)?;
        if let Err(e) = self.store.save(item) {
            *item = before;
            return Err(e);
        }
        Ok(item.clone())
    }

    /// Cancel during the undo-send window (§7.2). Fails once transmission began.
    pub fn cancel(&self, id: &str, request_id: Option<String>) -> CoreResult<OutboxItem> {
        let item = self.transition(id, |i| i.cancel())?;
        (self.emit)(event("outbox.cancelled", &item, request_id));
        Ok(item)
    }

    /// User-initiated retry of a failed or ambiguous message (§7.1).
    pub fn requeue_by_user(
        &self,
        id: &str,
        confirmed_possible_duplicate: bool,
        request_id: Option<String>,
    ) -> CoreResult<OutboxItem> {
        let item = self.transition(id, |i| i.requeue_by_user(confirmed_possible_duplicate))?;
        (self.emit)(event("outbox.requeued", &item, request_id));
        Ok(item)
    }

    /// Mark a DELIVERY_UNKNOWN message as sent because it was found in the
    /// Sent folder (reconciliation, §7.1).
    pub fn confirm_sent_by_reconciliation(&self, id: &str, request_id: Option<String>) -> CoreResult<OutboxItem> {
        let item = self.transition(id, |i| i.mark_sent_by_reconciliation())?;
        (self.emit)(event("outbox.sent", &item, request_id).with_payload_field("reconciled", serde_json::json!(true)));
        Ok(item)
    }

    /// Remove a message the user no longer wants in the queue. A message that
    /// is queued or being sent cannot be removed (cancel it first).
    pub fn discard(&self, id: &str, request_id: Option<String>) -> CoreResult<()> {
        let mut map = self.items.lock().unwrap();
        let item = map.get(id).ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "outbox.not_found"))?;
        if matches!(item.state, OutboxState::Queued | OutboxState::Sending) {
            return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.cannot_discard_active"));
        }
        self.store.delete(id)?;
        let item = map.remove(id).expect("checked above");
        (self.emit)(event("outbox.discarded", &item, request_id));
        Ok(())
    }

    /// Load stored items at startup. A message stored as `SENDING` was being
    /// transmitted when the application stopped: the server may have accepted
    /// it, so it becomes `DELIVERY_UNKNOWN` and is not resent (§7.1, §18.2).
    /// Returns the ids that may be sent (queued or awaiting a safe retry).
    pub fn restore(&self) -> CoreResult<Vec<String>> {
        let mut to_send = Vec::new();
        for mut item in self.store.load_all()? {
            if item.state == OutboxState::Sending {
                item.mark_delivery_unknown("Aplikace byla ukončena během odesílání; server mohl zprávu přijmout.")?;
                self.store.save(&item)?;
                (self.emit)(event("outbox.delivery_unknown", &item, None));
            }
            if matches!(item.state, OutboxState::Queued | OutboxState::FailedRetryable) {
                to_send.push(item.id.clone());
            }
            self.items.lock().unwrap().insert(item.id.clone(), item);
        }
        Ok(to_send)
    }

    /// Ids that a manual "send queued messages" (Ctrl+M) may send now.
    pub fn sendable_ids(&self) -> Vec<String> {
        self.list(None)
            .into_iter()
            .filter(|i| matches!(i.state, OutboxState::Queued | OutboxState::FailedRetryable))
            .map(|i| i.id)
            .collect()
    }

    /// One delivery attempt: persist `SENDING`, call `deliver`, persist the result.
    ///
    /// `deliver` is not called when the message is no longer sendable
    /// (cancelled, already sent, in progress) or when `SENDING` could not be
    /// stored — sending without a durable record could cause a duplicate later.
    pub fn attempt(&self, id: &str, deliver: impl FnOnce(&OutboxItem) -> SmtpDeliveryResult) -> AttemptOutcome {
        let sending = match self.transition(id, |i| {
            if matches!(i.state, OutboxState::Queued | OutboxState::FailedRetryable) {
                i.mark_sending()
            } else {
                Err(CoreError::new_code(ErrorCode::InternalError, "outbox.not_sendable"))
            }
        }) {
            Ok(item) => item,
            Err(e) => {
                if e.message_key != "outbox.not_sendable" && e.message_key != "outbox.not_found" {
                    // Storage refused SENDING: report it, keep the message queued.
                    if let Some(item) = self.get(id) {
                        (self.emit)(
                            event("outbox.failed", &item, None).with_payload_field("code", serde_json::json!(e.code)),
                        );
                    }
                }
                return AttemptOutcome::Done;
            }
        };
        (self.emit)(event("outbox.sending", &sending, None));

        let result = deliver(&sending);
        self.record_result(id, result)
    }

    fn record_result(&self, id: &str, result: SmtpDeliveryResult) -> AttemptOutcome {
        let mut outcome = AttemptOutcome::Done;
        let (kind, code) = match &result {
            SmtpDeliveryResult::Sent => ("outbox.sent", None),
            SmtpDeliveryResult::DeliveryUnknown(_) => ("outbox.delivery_unknown", Some("SMTP_DELIVERY_UNKNOWN")),
            SmtpDeliveryResult::Retryable(_) => ("outbox.failed", Some("NETWORK_UNAVAILABLE")),
            SmtpDeliveryResult::Permanent(_) => ("outbox.failed", Some("SMTP_REJECTED")),
        };
        let stored = self.transition(id, |i| match &result {
            SmtpDeliveryResult::Sent => i.mark_sent(),
            SmtpDeliveryResult::DeliveryUnknown(reason) => i.mark_delivery_unknown(reason),
            SmtpDeliveryResult::Permanent(reason) => i.mark_failed_permanent(reason),
            SmtpDeliveryResult::Retryable(reason) => {
                if i.attempt_count >= MAX_AUTOMATIC_ATTEMPTS {
                    i.mark_failed_permanent(&format!(
                        "{reason} (vyčerpán počet automatických pokusů: {MAX_AUTOMATIC_ATTEMPTS})"
                    ))
                } else {
                    let delay = retry_delay(i.attempt_count);
                    outcome = AttemptOutcome::RetryAfter(delay);
                    i.mark_failed_retryable(reason, delay.as_secs())
                }
            }
        });
        match stored {
            Ok(item) => {
                let mut evt = event(kind, &item, None);
                if let Some(code) = code {
                    evt = evt.with_payload_field("code", serde_json::json!(code));
                }
                (self.emit)(evt);
                outcome
            }
            Err(e) => {
                // The outcome could not be stored. The item stays SENDING on
                // disk, which the next start turns into DELIVERY_UNKNOWN — the
                // safe direction. Never retry from here.
                if let Some(item) = self.get(id) {
                    (self.emit)(
                        event("outbox.delivery_unknown", &item, None)
                            .with_payload_field("code", serde_json::json!(e.code)),
                    );
                }
                AttemptOutcome::Done
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn service() -> (OutboxService, Arc<MemoryOutboxStore>, Arc<Mutex<Vec<EventEnvelope>>>) {
        let store = Arc::new(MemoryOutboxStore::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let svc = OutboxService::new(store.clone(), Arc::new(move |e| sink.lock().unwrap().push(e)));
        (svc, store, events)
    }

    fn item() -> OutboxItem {
        OutboxItem::new(
            "acc-1",
            "jan@seznam.cz",
            vec!["eva@firma.cz".into()],
            "Předmět",
            b"Subject: x\r\n\r\nahoj\r\n".to_vec(),
            5,
        )
    }

    fn stored_state(store: &MemoryOutboxStore, id: &str) -> OutboxState {
        store.load_all().unwrap().into_iter().find(|i| i.id == id).unwrap().state
    }

    #[test]
    fn enqueue_is_durable_before_it_returns() {
        let (svc, store, events) = service();
        let it = svc.enqueue(item(), Some("req".into())).unwrap();
        assert_eq!(stored_state(&store, &it.id), OutboxState::Queued);
        assert_eq!(events.lock().unwrap()[0].event_type, "outbox.enqueued");
    }

    #[test]
    fn enqueue_fails_without_queueing_when_storage_fails() {
        let (svc, store, events) = service();
        store.fail_saves.store(true, Ordering::SeqCst);
        assert!(svc.enqueue(item(), None).is_err());
        assert!(svc.list(None).is_empty());
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn sending_is_stored_before_the_network_call() {
        let (svc, store, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        let outcome = svc.attempt(&id, |it| {
            assert_eq!(it.state, OutboxState::Sending);
            assert_eq!(stored_state(&store, &it.id), OutboxState::Sending, "durable before transmission");
            SmtpDeliveryResult::Sent
        });
        assert_eq!(outcome, AttemptOutcome::Done);
        assert_eq!(stored_state(&store, &id), OutboxState::Sent);
    }

    #[test]
    fn no_transmission_when_sending_state_cannot_be_stored() {
        let (svc, store, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        store.fail_saves.store(true, Ordering::SeqCst);
        let mut called = false;
        svc.attempt(&id, |_| {
            called = true;
            SmtpDeliveryResult::Sent
        });
        assert!(!called);
        assert_eq!(svc.get(&id).unwrap().state, OutboxState::Queued);
    }

    #[test]
    fn delivery_unknown_is_never_retried_automatically() {
        let (svc, store, events) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        let outcome = svc.attempt(&id, |_| SmtpDeliveryResult::DeliveryUnknown("timeout po DATA".into()));
        assert_eq!(outcome, AttemptOutcome::Done);
        assert_eq!(stored_state(&store, &id), OutboxState::DeliveryUnknown);
        // A later scheduler run must not transmit it again.
        let mut called = false;
        svc.attempt(&id, |_| {
            called = true;
            SmtpDeliveryResult::Sent
        });
        assert!(!called);
        assert!(!svc.sendable_ids().contains(&id));
        let last = events.lock().unwrap().iter().rev().find(|e| e.event_type == "outbox.delivery_unknown").cloned();
        assert_eq!(last.unwrap().payload["code"], "SMTP_DELIVERY_UNKNOWN");
    }

    #[test]
    fn delivery_unknown_requeue_requires_duplicate_confirmation() {
        let (svc, _, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        svc.attempt(&id, |_| SmtpDeliveryResult::DeliveryUnknown("x".into()));
        let err = svc.requeue_by_user(&id, false, None).unwrap_err();
        assert_eq!(err.code, "SMTP_DELIVERY_UNKNOWN");
        assert_eq!(svc.get(&id).unwrap().state, OutboxState::DeliveryUnknown);
        svc.requeue_by_user(&id, true, None).unwrap();
        let requeued = svc.get(&id).unwrap();
        assert_eq!(requeued.state, OutboxState::Queued);
        assert_eq!(requeued.serialized_message, item().serialized_message, "content never altered");
    }

    #[test]
    fn retryable_failures_back_off_and_stop_at_the_attempt_limit() {
        let (svc, store, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        for n in 1..MAX_AUTOMATIC_ATTEMPTS {
            match svc.attempt(&id, |_| SmtpDeliveryResult::Retryable("421".into())) {
                AttemptOutcome::RetryAfter(d) => {
                    let base = RETRY_BASE_DELAY * (1 << (n - 1));
                    assert!(d >= base.min(RETRY_MAX_DELAY) && d <= base.min(RETRY_MAX_DELAY) * 6 / 5);
                }
                other => panic!("attempt {n}: {other:?}"),
            }
            assert_eq!(stored_state(&store, &id), OutboxState::FailedRetryable);
        }
        let last = svc.attempt(&id, |_| SmtpDeliveryResult::Retryable("421".into()));
        assert_eq!(last, AttemptOutcome::Done);
        let it = svc.get(&id).unwrap();
        assert_eq!(it.state, OutboxState::FailedPermanent);
        assert_eq!(it.attempt_count, MAX_AUTOMATIC_ATTEMPTS);
    }

    #[test]
    fn permanent_rejection_is_not_retried() {
        let (svc, _, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        assert_eq!(svc.attempt(&id, |_| SmtpDeliveryResult::Permanent("550".into())), AttemptOutcome::Done);
        assert_eq!(svc.get(&id).unwrap().state, OutboxState::FailedPermanent);
    }

    #[test]
    fn cancel_works_only_before_transmission() {
        let (svc, _, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        svc.cancel(&id, None).unwrap();
        let mut called = false;
        svc.attempt(&id, |_| {
            called = true;
            SmtpDeliveryResult::Sent
        });
        assert!(!called, "a cancelled message is never sent");

        let id2 = svc.enqueue(item(), None).unwrap().id;
        let svc2 = svc.clone();
        svc.attempt(&id2, |_| {
            assert!(svc2.cancel(&id2, None).is_err(), "too late once SENDING");
            SmtpDeliveryResult::Sent
        });
        assert_eq!(svc.get(&id2).unwrap().state, OutboxState::Sent);
    }

    #[test]
    fn restart_turns_interrupted_sending_into_delivery_unknown() {
        let (svc, store, _) = service();
        let queued = svc.enqueue(item(), None).unwrap().id;
        let interrupted = svc.enqueue(item(), None).unwrap().id;
        // Simulate a crash during transmission: SENDING is on disk, no result.
        let mut it = svc.get(&interrupted).unwrap();
        it.mark_sending().unwrap();
        store.save(&it).unwrap();

        let (fresh, _, events) = {
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let svc = OutboxService::new(store.clone(), Arc::new(move |e| sink.lock().unwrap().push(e)));
            (svc, (), events)
        };
        let to_send = fresh.restore().unwrap();
        assert_eq!(to_send, vec![queued.clone()]);
        assert_eq!(stored_state(&store, &interrupted), OutboxState::DeliveryUnknown);
        assert!(events.lock().unwrap().iter().any(|e| e.event_type == "outbox.delivery_unknown"));
    }

    #[test]
    fn reconciliation_resolves_only_delivery_unknown() {
        let (svc, store, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        assert!(svc.confirm_sent_by_reconciliation(&id, None).is_err(), "a queued message is not 'found sent'");
        svc.attempt(&id, |_| SmtpDeliveryResult::DeliveryUnknown("timeout".into()));
        svc.confirm_sent_by_reconciliation(&id, None).unwrap();
        assert_eq!(stored_state(&store, &id), OutboxState::Sent);
    }

    #[test]
    fn discard_refuses_active_messages() {
        let (svc, store, _) = service();
        let id = svc.enqueue(item(), None).unwrap().id;
        assert!(svc.discard(&id, None).is_err());
        svc.cancel(&id, None).unwrap();
        svc.discard(&id, None).unwrap();
        assert!(store.load_all().unwrap().is_empty());
        assert!(svc.get(&id).is_none());
    }
}
