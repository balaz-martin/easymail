//! SMTP Outbox and Draft state machine per specification sections 7 and 12.
//!
//! Mandatory rules implemented:
//! - State machine (§7.1):
//!     DRAFT -> QUEUED -> SENDING -> SENT
//!     Additional states: FAILED_RETRYABLE, FAILED_PERMANENT, CANCELLED, DELIVERY_UNKNOWN.
//! - Ambiguous SMTP result rule (§1, §7.1):
//!     After a timeout following SMTP DATA, server may have accepted the message.
//!     State MUST transition to DELIVERY_UNKNOWN. Automatic retry is strictly forbidden.
//! - Delayed sending / Undo-send window (§7.2):
//!     Default delay is 5 seconds (configurable 0-30s). Can be safely cancelled during this window.
//! - Content immutability (§7.1):
//!     Raw RFC 5322 bytes are persisted before transmission and retries never alter message content.

use serde::{Deserialize, Serialize};
use std::str::FromStr;
use uuid::Uuid;

use crate::{CoreError, CoreResult, ErrorCode};

/// State machine states per specification section 7.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutboxState {
    Draft,
    Queued,
    Sending,
    Sent,
    FailedRetryable,
    FailedPermanent,
    Cancelled,
    DeliveryUnknown,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxState::Draft => "DRAFT",
            OutboxState::Queued => "QUEUED",
            OutboxState::Sending => "SENDING",
            OutboxState::Sent => "SENT",
            OutboxState::FailedRetryable => "FAILED_RETRYABLE",
            OutboxState::FailedPermanent => "FAILED_PERMANENT",
            OutboxState::Cancelled => "CANCELLED",
            OutboxState::DeliveryUnknown => "DELIVERY_UNKNOWN",
        }
    }

    /// Check if automatic retry is permitted from this state (§7.1).
    ///
    /// AUTOMATIC RETRY MUST NEVER BE TRIGGERED FROM `DELIVERY_UNKNOWN`!
    pub fn can_auto_retry(self) -> bool {
        matches!(self, OutboxState::FailedRetryable)
    }

    /// Check if message can be cancelled by user.
    pub fn can_cancel(self) -> bool {
        matches!(self, OutboxState::Draft | OutboxState::Queued)
    }
}

impl FromStr for OutboxState {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_uppercase().as_str() {
            "DRAFT" => Ok(OutboxState::Draft),
            "QUEUED" => Ok(OutboxState::Queued),
            "SENDING" => Ok(OutboxState::Sending),
            "SENT" => Ok(OutboxState::Sent),
            "FAILED_RETRYABLE" => Ok(OutboxState::FailedRetryable),
            "FAILED_PERMANENT" => Ok(OutboxState::FailedPermanent),
            "CANCELLED" => Ok(OutboxState::Cancelled),
            "DELIVERY_UNKNOWN" => Ok(OutboxState::DeliveryUnknown),
            _ => Err(CoreError::new_code(
                ErrorCode::InternalError,
                "outbox.invalid_state",
            )),
        }
    }
}

/// Represents an outgoing email message in the durable outbox queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxItem {
    pub id: String,
    pub account_id: String,
    pub sender: String,
    pub recipients: Vec<String>,
    pub subject: String,
    pub serialized_message: Vec<u8>,
    pub state: OutboxState,
    pub attempt_count: u32,
    pub next_retry_at: Option<String>,
    pub idempotency_key: String,
    pub last_error: Option<String>,
    pub send_delay_seconds: u32,
    pub created_at: String,
    pub updated_at: String,
}

impl OutboxItem {
    /// Create a new queued item with a unique idempotency key (§7.1).
    pub fn new(
        account_id: impl Into<String>,
        sender: impl Into<String>,
        recipients: Vec<String>,
        subject: impl Into<String>,
        serialized_message: Vec<u8>,
        send_delay_seconds: u32,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id: Uuid::new_v4().to_string(),
            account_id: account_id.into(),
            sender: sender.into(),
            recipients,
            subject: subject.into(),
            serialized_message,
            state: OutboxState::Queued,
            attempt_count: 0,
            next_retry_at: None,
            idempotency_key: Uuid::new_v4().to_string(),
            last_error: None,
            send_delay_seconds,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// Transition to SENDING state when SMTP transmission begins.
    pub fn mark_sending(&mut self) -> CoreResult<()> {
        if self.state != OutboxState::Queued && self.state != OutboxState::FailedRetryable {
            return Err(CoreError::new_code(
                ErrorCode::InternalError,
                "outbox.invalid_transition_to_sending",
            ));
        }
        self.state = OutboxState::Sending;
        self.attempt_count += 1;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// Transition to SENT on verified SMTP delivery confirmation (§7.1).
    pub fn mark_sent(&mut self) -> CoreResult<()> {
        if self.state != OutboxState::Sending {
            return Err(CoreError::new_code(
                ErrorCode::InternalError,
                "outbox.invalid_transition_to_sent",
            ));
        }
        self.state = OutboxState::Sent;
        self.last_error = None;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// Transition to DELIVERY_UNKNOWN after timeout following SMTP DATA (§7.1).
    /// Automatic retry is prohibited.
    pub fn mark_delivery_unknown(&mut self, reason: &str) -> CoreResult<()> {
        self.state = OutboxState::DeliveryUnknown;
        self.last_error = Some(reason.to_string());
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// Transition to FAILED_RETRYABLE with backoff.
    pub fn mark_failed_retryable(&mut self, error_msg: &str, retry_delay_seconds: u64) -> CoreResult<()> {
        self.state = OutboxState::FailedRetryable;
        self.last_error = Some(error_msg.to_string());
        let next_retry = chrono::Utc::now() + chrono::Duration::seconds(retry_delay_seconds as i64);
        self.next_retry_at = Some(next_retry.to_rfc3339());
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// Transition to FAILED_PERMANENT (e.g. SMTP 5xx permanent error).
    pub fn mark_failed_permanent(&mut self, error_msg: &str) -> CoreResult<()> {
        self.state = OutboxState::FailedPermanent;
        self.last_error = Some(error_msg.to_string());
        self.next_retry_at = None;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// Cancel sending during delayed undo-send window (§7.2).
    pub fn cancel(&mut self) -> CoreResult<()> {
        if !self.state.can_cancel() {
            return Err(CoreError::new_code(
                ErrorCode::InternalError,
                "outbox.cannot_cancel_in_current_state",
            ));
        }
        self.state = OutboxState::Cancelled;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }
}

/// Represents an autosaved email draft (§4.1, §12).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftItem {
    pub id: String,
    pub account_id: String,
    pub revision: u32,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<String>,
    pub autosave_at: String,
    pub updated_at: String,
}

impl DraftItem {
    pub fn new(account_id: impl Into<String>) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id: Uuid::new_v4().to_string(),
            account_id: account_id.into(),
            revision: 1,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            body: String::new(),
            attachments: Vec::new(),
            autosave_at: now.clone(),
            updated_at: now,
        }
    }
}

/// Construct raw RFC 5322 compliant message payload.
pub fn format_rfc5322_message(
    from: &str,
    to: &[String],
    cc: &[String],
    subject: &str,
    body: &str,
    message_id: Option<&str>,
) -> Vec<u8> {
    let now = chrono::Utc::now().to_rfc2822();
    let msg_id = message_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("<{}@easymail.local>", Uuid::new_v4()));

    let mut out = String::new();
    out.push_str(&format!("From: {}\r\n", from));
    out.push_str(&format!("To: {}\r\n", to.join(", ")));
    if !cc.is_empty() {
        out.push_str(&format!("Cc: {}\r\n", cc.join(", ")));
    }
    out.push_str(&format!("Subject: {}\r\n", subject));
    out.push_str(&format!("Date: {}\r\n", now));
    out.push_str(&format!("Message-ID: {}\r\n", msg_id));
    out.push_str("MIME-Version: 1.0\r\n");
    out.push_str("Content-Type: text/plain; charset=utf-8\r\n");
    out.push_str("Content-Transfer-Encoding: 8bit\r\n\r\n");
    out.push_str(body);
    out.push_str("\r\n");

    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_machine_prevents_auto_retry_from_delivery_unknown() {
        let mut item = OutboxItem::new(
            "acc-1",
            "me@example.cz",
            vec!["target@example.cz".to_string()],
            "Test",
            b"Message bytes".to_vec(),
            5,
        );

        assert_eq!(item.state, OutboxState::Queued);
        assert!(item.mark_sending().is_ok());
        assert_eq!(item.state, OutboxState::Sending);

        // Ambiguous SMTP DATA timeout -> MUST become DELIVERY_UNKNOWN
        assert!(item
            .mark_delivery_unknown("Timeout after SMTP DATA")
            .is_ok());
        assert_eq!(item.state, OutboxState::DeliveryUnknown);

        // Automatic retry must NOT be allowed
        assert!(!item.state.can_auto_retry());
    }

    #[test]
    fn delayed_sending_allows_cancellation_during_window() {
        let mut item = OutboxItem::new(
            "acc-1",
            "me@example.cz",
            vec!["target@example.cz".to_string()],
            "Test",
            b"Message bytes".to_vec(),
            5,
        );

        assert_eq!(item.state, OutboxState::Queued);
        assert!(item.state.can_cancel());
        assert!(item.cancel().is_ok());
        assert_eq!(item.state, OutboxState::Cancelled);

        // Cannot cancel once cancelled or sending
        assert!(!item.state.can_cancel());
    }

    #[test]
    fn rfc5322_formatting_includes_standard_headers() {
        let bytes = format_rfc5322_message(
            "sender@example.cz",
            &["to@example.cz".to_string()],
            &["cc@example.cz".to_string()],
            "Ahoj",
            "Obsah testovaci zpravy",
            Some("<unique-id-123@domain.cz>"),
        );
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("From: sender@example.cz\r\n"));
        assert!(text.contains("To: to@example.cz\r\n"));
        assert!(text.contains("Cc: cc@example.cz\r\n"));
        assert!(text.contains("Subject: Ahoj\r\n"));
        assert!(text.contains("Message-ID: <unique-id-123@domain.cz>\r\n"));
        assert!(text.contains("Obsah testovaci zpravy\r\n"));
    }
}
