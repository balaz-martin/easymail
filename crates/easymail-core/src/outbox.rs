//! SMTP Outbox, Draft management, and RFC-compliant MIME message builder
//! per specification sections 4.1, 7.1, 7.2, 9.1, 9.4, 12, 13 and 14.
//!
//! Mandatory rules implemented:
//! - State machine (§7.1):
//!   DRAFT -> QUEUED -> SENDING -> SENT
//!   Additional states: FAILED_RETRYABLE, FAILED_PERMANENT, CANCELLED, DELIVERY_UNKNOWN.
//! - Ambiguous SMTP result rule (§1, §7.1):
//!   After a timeout following SMTP DATA, server may have accepted the message.
//!   State MUST transition to DELIVERY_UNKNOWN. Automatic retry is strictly forbidden.
//! - Delayed sending / Undo-send window (§7.2):
//!   Default delay is 5 seconds (configurable 0-30s). Can be safely cancelled during this window.
//! - Content immutability (§7.1):
//!   Raw RFC 5322 bytes are persisted before transmission and retries never alter message content.
//! - Safe attachment handling (§9.4):
//!   Path traversal defense, filename sanitization, size limits.
//! - Draft autosave and reply preparation (§12, §14):
//!   Debounce autosave, revision incrementing, In-Reply-To/References threading headers,
//!   clean quote formatting.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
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
            _ => Err(CoreError::new_code(ErrorCode::InternalError, "outbox.invalid_state")),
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
    /// Draft this message was composed from; it is deleted only once the
    /// message is confirmed SENT, so a cancelled or failed send keeps the text.
    #[serde(default)]
    pub draft_id: Option<String>,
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
            draft_id: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// Transition to SENDING state when SMTP transmission begins.
    pub fn mark_sending(&mut self) -> CoreResult<()> {
        if self.state != OutboxState::Queued && self.state != OutboxState::FailedRetryable {
            return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.invalid_transition_to_sending"));
        }
        self.state = OutboxState::Sending;
        self.attempt_count += 1;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// Transition to SENT on verified SMTP delivery confirmation (§7.1).
    pub fn mark_sent(&mut self) -> CoreResult<()> {
        if self.state != OutboxState::Sending {
            return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.invalid_transition_to_sent"));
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

    /// Put a failed message back in the queue at the user's explicit request (§7.1).
    ///
    /// From `DELIVERY_UNKNOWN` the server may already have the message, so this
    /// is allowed only with `confirmed_possible_duplicate` — the user has been
    /// told a duplicate may arrive. Content is never altered.
    pub fn requeue_by_user(&mut self, confirmed_possible_duplicate: bool) -> CoreResult<()> {
        match self.state {
            OutboxState::FailedRetryable | OutboxState::FailedPermanent => {}
            OutboxState::DeliveryUnknown if confirmed_possible_duplicate => {}
            OutboxState::DeliveryUnknown => {
                return Err(CoreError::new_code(
                    ErrorCode::SmtpDeliveryUnknown,
                    "outbox.duplicate_confirmation_required",
                ));
            }
            _ => return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.invalid_transition_to_queued")),
        }
        self.state = OutboxState::Queued;
        self.next_retry_at = None;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// DELIVERY_UNKNOWN resolved by reconciliation: the message was found in
    /// the account's Sent folder, so the server accepted it (§7.1).
    pub fn mark_sent_by_reconciliation(&mut self) -> CoreResult<()> {
        if self.state != OutboxState::DeliveryUnknown {
            return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.invalid_transition_to_sent"));
        }
        self.state = OutboxState::Sent;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    /// The `Message-ID` header of the stored message bytes.
    pub fn message_id_header(&self) -> Option<String> {
        let (headers, _) = mailparse::parse_headers(&self.serialized_message).ok()?;
        headers
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case("Message-ID"))
            .map(|h| h.get_value().trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// Cancel sending during delayed undo-send window (§7.2).
    pub fn cancel(&mut self) -> CoreResult<()> {
        if !self.state.can_cancel() {
            return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.cannot_cancel_in_current_state"));
        }
        self.state = OutboxState::Cancelled;
        self.updated_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }
}

/// Outgoing draft attachment descriptor (§9.4, §12).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftAttachment {
    pub id: String,
    pub filename: String,
    pub content_type: String,
    pub size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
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
    pub attachments: Vec<DraftAttachment>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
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
            in_reply_to: None,
            references: None,
            autosave_at: now.clone(),
            updated_at: now,
        }
    }
}

/// Prepare a reply draft to an existing message (§12, §14).
pub fn prepare_reply(
    account_id: &str,
    sender: &str,
    subject: &str,
    date: &str,
    body: &str,
    message_id: Option<&str>,
    references: Option<&str>,
) -> DraftItem {
    let mut draft = DraftItem::new(account_id);
    if !sender.is_empty() {
        draft.to.push(sender.to_string());
    }

    draft.subject = format_reply_subject(subject);
    draft.in_reply_to = message_id.map(|s| s.to_string());
    draft.references = format_references_header(references, message_id);
    draft.body = format_quoted_body(sender, date, body);

    draft
}

/// Prepare a reply-all draft to an existing message (§12, §14).
pub fn prepare_reply_all(
    account_id: &str,
    my_address: &str,
    sender: &str,
    to: &[String],
    cc: &[String],
    subject: &str,
    date: &str,
    body: &str,
    message_id: Option<&str>,
    references: Option<&str>,
) -> DraftItem {
    let mut draft = DraftItem::new(account_id);

    // Primary recipient is original sender
    if !sender.is_empty() && !sender.eq_ignore_ascii_case(my_address) {
        draft.to.push(sender.to_string());
    }

    // Add other original TO recipients to CC, excluding own address
    for addr in to {
        let trimmed = addr.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case(my_address)
            && !draft.to.iter().any(|x| x.eq_ignore_ascii_case(trimmed))
        {
            draft.to.push(trimmed.to_string());
        }
    }

    // Add CC recipients, excluding own address and existing
    for addr in cc {
        let trimmed = addr.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case(my_address)
            && !draft.to.iter().any(|x| x.eq_ignore_ascii_case(trimmed))
            && !draft.cc.iter().any(|x| x.eq_ignore_ascii_case(trimmed))
        {
            draft.cc.push(trimmed.to_string());
        }
    }

    draft.subject = format_reply_subject(subject);
    draft.in_reply_to = message_id.map(|s| s.to_string());
    draft.references = format_references_header(references, message_id);
    draft.body = format_quoted_body(sender, date, body);

    draft
}

/// Prepare a forward draft to an existing message (§12, §14).
pub fn prepare_forward(
    account_id: &str,
    sender: &str,
    subject: &str,
    date: &str,
    body: &str,
    attachments: Vec<DraftAttachment>,
) -> DraftItem {
    let mut draft = DraftItem::new(account_id);
    draft.subject = format_forward_subject(subject);
    draft.attachments = attachments;

    let mut quoted = String::new();
    quoted.push_str("\n\n-------- Původní zpráva --------\n");
    quoted.push_str(&format!("Od: {}\n", sender));
    quoted.push_str(&format!("Datum: {}\n", date));
    quoted.push_str(&format!("Předmět: {}\n\n", subject));
    quoted.push_str(body);

    draft.body = quoted;
    draft
}

/// Standardized subject prefix for replies without repeating "Re: ".
fn format_reply_subject(subj: &str) -> String {
    let trimmed = subj.trim();
    if trimmed.to_ascii_lowercase().starts_with("re:") { trimmed.to_string() } else { format!("Re: {}", trimmed) }
}

/// Standardized subject prefix for forwards without repeating "Fwd: ".
fn format_forward_subject(subj: &str) -> String {
    let trimmed = subj.trim();
    if trimmed.to_ascii_lowercase().starts_with("fwd:") { trimmed.to_string() } else { format!("Fwd: {}", trimmed) }
}

/// Format standard References header preserving thread history (§14).
fn format_references_header(existing_refs: Option<&str>, in_reply_to: Option<&str>) -> Option<String> {
    match (existing_refs, in_reply_to) {
        (Some(refs), Some(msg_id)) => {
            let clean_refs = refs.trim();
            let clean_msg_id = msg_id.trim();
            if clean_refs.contains(clean_msg_id) {
                Some(clean_refs.to_string())
            } else {
                Some(format!("{} {}", clean_refs, clean_msg_id))
            }
        }
        (None, Some(msg_id)) => Some(msg_id.trim().to_string()),
        (Some(refs), None) => Some(refs.trim().to_string()),
        (None, None) => None,
    }
}

/// Format quoted plain text body (§12).
fn format_quoted_body(sender: &str, date: &str, body: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("\n\nDne {}, {} napsal(a):\n", date, sender));
    for line in body.lines() {
        out.push_str("> ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Extract pure email address from format like `"Display Name" <user@domain.tld>` or `user@domain.tld`.
pub fn extract_pure_email_address(input: &str) -> String {
    let trimmed = input.trim();
    if let (Some(start), Some(end)) = (trimmed.find('<'), trimmed.rfind('>'))
        && start < end
    {
        let inside = trimmed[start + 1..end].trim();
        if !inside.is_empty() {
            return inside.to_string();
        }
    }
    trimmed.trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'').trim().to_string()
}

/// Split recipient string by `,` and `;` and extract pure email addresses.
pub fn split_and_extract_email_addresses(inputs: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    for input in inputs {
        for part in input.split([',', ';']) {
            let pure = extract_pure_email_address(part);
            if !pure.is_empty() && !result.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&pure)) {
                result.push(pure);
            }
        }
    }
    result
}

/// Sanitize filename against path traversal and dangerous characters (§9.4).
pub fn sanitize_attachment_filename(filename: &str) -> String {
    // Both separators on every platform: a name from a Windows sender
    // ("..\\x\\calc.exe") keeps only its last part on Linux too.
    let basename = filename.rsplit(['/', '\\']).next().unwrap_or("");

    let clean = basename.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0'], "_").trim().to_string();

    if clean.is_empty() || clean == "." || clean == ".." { "priloha.dat".to_string() } else { clean }
}

/// Validate path for saving attachment, strictly preventing Path Traversal (§9.4).
pub fn validate_safe_save_path(target_dir: &Path, filename: &str) -> CoreResult<PathBuf> {
    let safe_name = sanitize_attachment_filename(filename);
    let target = target_dir.join(safe_name);

    if let Ok(canon_dir) = target_dir.canonicalize()
        && let Ok(canon_target) = target.canonicalize()
        && !canon_target.starts_with(&canon_dir)
    {
        return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "attachment.path_traversal_detected"));
    }

    Ok(target)
}

/// Base64 encode byte buffer with 76 character line breaks for MIME (RFC 2045).
pub fn encode_base64_mime(bytes: &[u8]) -> String {
    const B64_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut result = String::new();
    let mut line_len = 0;

    let chunks = bytes.chunks(3);
    for chunk in chunks {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };

        let c0 = (b0 >> 2) & 0x3F;
        let c1 = ((b0 & 0x03) << 4) | ((b1 >> 4) & 0x0F);
        let c2 = ((b1 & 0x0F) << 2) | ((b2 >> 6) & 0x03);
        let c3 = b2 & 0x3F;

        result.push(B64_CHARS[c0 as usize] as char);
        result.push(B64_CHARS[c1 as usize] as char);
        if chunk.len() > 1 {
            result.push(B64_CHARS[c2 as usize] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(B64_CHARS[c3 as usize] as char);
        } else {
            result.push('=');
        }

        line_len += 4;
        if line_len >= 76 {
            result.push_str("\r\n");
            line_len = 0;
        }
    }

    if line_len > 0 && !result.ends_with("\r\n") {
        result.push_str("\r\n");
    }

    result
}

/// Encode header using RFC 2047 if non-ASCII characters are present.
pub fn encode_rfc2047_header(text: &str) -> String {
    if text.is_ascii() && !text.contains('\r') && !text.contains('\n') {
        return text.to_string();
    }
    // Encode as =?UTF-8?B?...?=
    let b64 = encode_base64_mime(text.as_bytes()).replace("\r\n", "");
    format!("=?UTF-8?B?{}?=", b64)
}

/// The From header of sent mail: `Name <address>` with the sender name of the
/// account, or the bare address when no name was entered (the account then
/// stores the address as its name). Control characters are removed (no
/// header injection); a name with non-ASCII letters is encoded (RFC 2047), an
/// ASCII name with special characters is quoted (RFC 5322).
pub fn format_from_header(name: &str, address: &str) -> String {
    let address = address.trim();
    let name: String = name.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
    if name.is_empty() || name.eq_ignore_ascii_case(address) {
        return address.to_string();
    }
    let display = if !name.is_ascii() {
        encode_rfc2047_header(&name)
    } else if name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c)) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name
    };
    format!("{display} <{address}>")
}

/// One address of `To` / `Cc` as a header value: `Jan Novák <jan@x.cz>`
/// gets an RFC 2047 encoded name (never raw UTF-8 in a header).
pub fn format_address(entry: &str) -> String {
    let entry = entry.trim();
    match (entry.rfind('<'), entry.rfind('>')) {
        (Some(a), Some(b)) if a < b => {
            let name = entry[..a].trim().trim_matches('"').trim();
            format_from_header(name, entry[a + 1..b].trim())
        }
        _ => entry.to_string(),
    }
}

/// Domain for a new Message-ID: the sender's own domain (a made-up one such
/// as `.local` is a spam signal for receiving servers).
fn message_id_domain(from: &str) -> String {
    let addr = match (from.rfind('<'), from.rfind('>')) {
        (Some(a), Some(b)) if a < b => &from[a + 1..b],
        _ => from,
    };
    addr.rsplit_once('@')
        .map(|(_, d)| d.trim().to_ascii_lowercase())
        .filter(|d| d.contains('.') && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .unwrap_or_else(|| "mail.invalid".to_string())
}

/// Quoted-printable (RFC 2045 §6.7) with CRLF line ends: lines stay below
/// 76 characters and non-ASCII text survives every server.
pub fn encode_quoted_printable(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len() + normalized.len() / 8);
    for (i, line) in normalized.split('\n').enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let bytes = line.as_bytes();
        let mut col = 0usize;
        for (j, &b) in bytes.iter().enumerate() {
            let last = j + 1 == bytes.len();
            let piece = if (b == b' ' || b == b'\t') && last {
                format!("={b:02X}") // trailing white space would be lost
            } else if (33..=126).contains(&b) && b != b'=' || b == b' ' || b == b'\t' {
                (b as char).to_string()
            } else {
                format!("={b:02X}")
            };
            if col + piece.len() > 75 {
                out.push_str("=\r\n");
                col = 0;
            }
            col += piece.len();
            out.push_str(&piece);
        }
    }
    out
}

/// Build complete RFC 5322 & RFC 2045 compliant message with UTF-8 headers and MIME attachments (§7.1, §9.1, §12).
pub fn build_outgoing_mime_message(
    from: &str,
    to: &[String],
    cc: &[String],
    subject: &str,
    body: &str,
    in_reply_to: Option<&str>,
    references: Option<&str>,
    attachments: &[DraftAttachment],
    message_id: Option<&str>,
) -> Vec<u8> {
    let now = chrono::Utc::now().to_rfc2822();
    let msg_id = message_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("<{}@{}>", Uuid::new_v4().simple(), message_id_domain(from)));
    let addresses = |list: &[String]| list.iter().map(|a| format_address(a)).collect::<Vec<_>>().join(", ");

    let mut out = String::new();
    out.push_str(&format!("From: {}\r\n", format_address(from))); // idempotent for an encoded name
    out.push_str(&format!("To: {}\r\n", addresses(to)));
    if !cc.is_empty() {
        out.push_str(&format!("Cc: {}\r\n", addresses(cc)));
    }
    out.push_str(&format!("Subject: {}\r\n", encode_rfc2047_header(subject)));
    out.push_str(&format!("Date: {}\r\n", now));
    out.push_str(&format!("Message-ID: {}\r\n", msg_id));

    if let Some(irt) = in_reply_to {
        let clean = irt.trim();
        if !clean.is_empty() {
            out.push_str(&format!("In-Reply-To: {}\r\n", clean));
        }
    }

    if let Some(refs) = references {
        let clean = refs.trim();
        if !clean.is_empty() {
            out.push_str(&format!("References: {}\r\n", clean));
        }
    }

    out.push_str("MIME-Version: 1.0\r\n");

    if attachments.is_empty() {
        out.push_str("Content-Type: text/plain; charset=utf-8\r\n");
        out.push_str("Content-Transfer-Encoding: quoted-printable\r\n\r\n");
        out.push_str(&encode_quoted_printable(body));
        out.push_str("\r\n");
    } else {
        let boundary = format!("EasyMail_Boundary_{}", Uuid::new_v4().simple());
        out.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{}\"\r\n\r\n", boundary));

        // Part 1: Text body
        out.push_str(&format!("--{}\r\n", boundary));
        out.push_str("Content-Type: text/plain; charset=utf-8\r\n");
        out.push_str("Content-Transfer-Encoding: quoted-printable\r\n\r\n");
        out.push_str(&encode_quoted_printable(body));
        out.push_str("\r\n\r\n");

        // Subsequent parts: Attachments
        for att in attachments {
            let safe_fn = sanitize_attachment_filename(&att.filename);
            let ctype = if att.content_type.is_empty() { "application/octet-stream" } else { &att.content_type };

            out.push_str(&format!("--{}\r\n", boundary));
            out.push_str(&format!("Content-Type: {}; name=\"{}\"\r\n", ctype, encode_rfc2047_header(&safe_fn)));
            out.push_str(&format!(
                "Content-Disposition: attachment; filename=\"{}\"\r\n",
                encode_rfc2047_header(&safe_fn)
            ));
            out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");

            if let Some(ref b64) = att.data_base64 {
                out.push_str(b64);
                if !b64.ends_with("\r\n") {
                    out.push_str("\r\n");
                }
            } else if let Some(ref path_str) = att.file_path {
                if let Ok(file_bytes) = std::fs::read(path_str) {
                    let encoded = encode_base64_mime(&file_bytes);
                    out.push_str(&encoded);
                } else {
                    out.push_str("\r\n");
                }
            } else {
                out.push_str("\r\n");
            }
        }

        out.push_str(&format!("--{}--\r\n", boundary));
    }

    out.into_bytes()
}

/// Backward compatibility wrapper for RFC 5322 message formatting.
pub fn format_rfc5322_message(
    from: &str,
    to: &[String],
    cc: &[String],
    subject: &str,
    body: &str,
    message_id: Option<&str>,
) -> Vec<u8> {
    build_outgoing_mime_message(from, to, cc, subject, body, None, None, &[], message_id)
}

#[cfg(test)]
mod deliverability_tests {
    use super::*;

    #[test]
    fn outgoing_mail_looks_right_to_spam_filters() {
        let long = "slovo ".repeat(300);
        let raw = build_outgoing_mime_message(
            "Jan Novák <jan@seznam.cz>",
            &["Eva Dvořáková <eva@firma.cz>".to_string(), "petr@x.cz".to_string()],
            &["\"Ředitel\" <boss@firma.cz>".to_string()],
            "Předmět",
            &format!("Dobrý den,\nžluťoučký kůň.\n{long}\nkonec "),
            None,
            None,
            &[],
            None,
        );
        let text = String::from_utf8(raw.clone()).unwrap();
        let header_end = text.find("\r\n\r\n").unwrap();
        let headers = &text[..header_end];
        assert!(headers.is_ascii(), "no raw UTF-8 in headers: {headers}");
        assert!(headers.contains("@seznam.cz>\r\n"), "Message-ID in the sender's domain");
        assert!(!headers.contains(".local"));
        assert!(headers.contains("To: =?") && headers.contains("<eva@firma.cz>, petr@x.cz"));
        assert!(headers.contains("Content-Transfer-Encoding: quoted-printable"));
        assert!(text.lines().all(|l| l.len() <= 76), "no line over 76 characters");
        // The body comes back unchanged.
        let parsed = mailparse::parse_mail(&raw).unwrap();
        let body = parsed.get_body().unwrap();
        assert!(body.starts_with("Dobrý den,\r\nžluťoučký kůň.\r\nslovo slovo"));
        assert!(body.trim_end_matches(['\r', '\n']).ends_with("konec "), "trailing space kept");
        assert_eq!(format_address("bad entry"), "bad entry");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_header_carries_the_sender_name_safely() {
        assert_eq!(format_from_header("", "jan@seznam.cz"), "jan@seznam.cz");
        assert_eq!(format_from_header("jan@seznam.cz", "jan@seznam.cz"), "jan@seznam.cz", "no name entered");
        assert_eq!(format_from_header("Jan Novak", "jan@seznam.cz"), "Jan Novak <jan@seznam.cz>");
        assert_eq!(format_from_header("Novak, Jan", "jan@seznam.cz"), "\"Novak, Jan\" <jan@seznam.cz>");
        assert_eq!(format_from_header("Jan \"J\" Novak", "j@x.cz"), "\"Jan \\\"J\\\" Novak\" <j@x.cz>");
        let czech = format_from_header("Martin Baláž", "m@x.cz");
        assert!(czech.starts_with("=?UTF-8?B?") && czech.ends_with("?= <m@x.cz>"), "{czech}");
        assert_eq!(crate::mime::decode_rfc2047(czech.split(" <").next().unwrap()), "Martin Baláž");
        // A name can never add a header line.
        let injected = format_from_header("Eva\r\nBcc: tajny@x.cz", "eva@x.cz");
        assert!(!injected.contains('\r') && !injected.contains('\n'), "{injected}");
    }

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
        assert!(item.mark_delivery_unknown("Timeout after SMTP DATA").is_ok());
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

    #[test]
    fn reply_preparation_formats_quote_and_threading_headers() {
        let reply = prepare_reply(
            "acc-1",
            "odesilatel@firma.cz",
            "Důležitá zpráva",
            "Po 30. březen 2026",
            "Ahoj,\ntoto je text původní zprávy.",
            Some("<orig-msg-1@firma.cz>"),
            Some("<root-1@firma.cz>"),
        );

        assert_eq!(reply.to, vec!["odesilatel@firma.cz"]);
        assert_eq!(reply.subject, "Re: Důležitá zpráva");
        assert_eq!(reply.in_reply_to, Some("<orig-msg-1@firma.cz>".to_string()));
        assert_eq!(reply.references, Some("<root-1@firma.cz> <orig-msg-1@firma.cz>".to_string()));
        assert!(reply.body.contains("> Ahoj,"));
        assert!(reply.body.contains("> toto je text původní zprávy."));
    }

    #[test]
    fn email_address_extraction_and_splitting_works() {
        assert_eq!(extract_pure_email_address("Jan Novák <jan@example.cz>"), "jan@example.cz");
        assert_eq!(extract_pure_email_address("\"Novák, Jan\" <jan.novak@example.cz>"), "jan.novak@example.cz");
        assert_eq!(extract_pure_email_address("  <test@domena.cz> "), "test@domena.cz");
        assert_eq!(extract_pure_email_address("info@firma.cz"), "info@firma.cz");

        let inputs = vec![
            "Jan <jan@example.cz>, Petr <petr@example.cz>; Pavel <pavel@example.cz>".to_string(),
            "  dalsi@example.cz ; jan@example.cz ".to_string(),
        ];
        let split = split_and_extract_email_addresses(&inputs);
        assert_eq!(
            split,
            vec![
                "jan@example.cz".to_string(),
                "petr@example.cz".to_string(),
                "pavel@example.cz".to_string(),
                "dalsi@example.cz".to_string()
            ]
        );
    }

    #[test]
    fn reply_does_not_duplicate_re_prefix() {
        assert_eq!(format_reply_subject("Re: Schůzka"), "Re: Schůzka");
        assert_eq!(format_reply_subject("RE: Schůzka"), "RE: Schůzka");
        assert_eq!(format_reply_subject("Schůzka"), "Re: Schůzka");
    }

    #[test]
    fn forward_does_not_duplicate_fwd_prefix() {
        assert_eq!(format_forward_subject("Fwd: Dokument"), "Fwd: Dokument");
        assert_eq!(format_forward_subject("FWD: Dokument"), "FWD: Dokument");
        assert_eq!(format_forward_subject("Dokument"), "Fwd: Dokument");
    }

    #[test]
    fn sanitize_attachment_filename_strips_traversal() {
        assert_eq!(sanitize_attachment_filename("../../../etc/passwd"), "passwd");
        assert_eq!(sanitize_attachment_filename("..\\..\\windows\\system32\\calc.exe"), "calc.exe");
        assert_eq!(sanitize_attachment_filename("faktura:final?.pdf"), "faktura_final_.pdf");
        assert_eq!(sanitize_attachment_filename(""), "priloha.dat");
    }

    #[test]
    fn outgoing_mime_message_builder_encodes_multipart_with_attachments() {
        let att = DraftAttachment {
            id: "att-1".to_string(),
            filename: "faktura.pdf".to_string(),
            content_type: "application/pdf".to_string(),
            size: 4,
            file_path: None,
            data_base64: Some(encode_base64_mime(b"%PDF")),
        };

        let raw = build_outgoing_mime_message(
            "me@example.cz",
            &["klient@example.cz".to_string()],
            &[],
            "Faktura za služby",
            "Dobrý den,\nv příloze zasílám fakturu.",
            Some("<orig@example.cz>"),
            Some("<orig@example.cz>"),
            &[att],
            Some("<msg-unique@easymail.local>"),
        );

        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("From: me@example.cz\r\n"));
        assert!(text.contains("To: klient@example.cz\r\n"));
        assert!(text.contains("Subject: =?UTF-8?B?"));
        assert!(text.contains("In-Reply-To: <orig@example.cz>\r\n"));
        assert!(text.contains("Content-Type: multipart/mixed; boundary=\"EasyMail_Boundary_"));
        assert!(text.contains("Content-Disposition: attachment; filename=\"faktura.pdf\""));
        assert!(text.contains("Content-Transfer-Encoding: base64"));
        assert!(text.contains("JVBERg=="));
    }
}
