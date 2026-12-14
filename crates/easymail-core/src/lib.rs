//! EasyMail core — application and domain logic.
//!
//! Handles accounts, IMAP folder discovery, message header and body synchronization,
//! RFC-compliant MIME parsing and sanitization, SMTP outbox state machine,
//! durable draft autosave, event emission, credential delegation to SecretStore,
//! contacts management, rules, EML/MBOX/VCF import/export, link security analysis,
//! and threading boundaries per specification sections 3, 4, 5, 6, 7, 8, 9, 10,
//! 12, 13, 14, 15, 16, 17, 26, 27 and 30.

#![deny(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use easymail_crypto::{
    SecretStore, account_credential_key, create_default_secret_store, deterministic_account_id,
    get_default_database_path,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod account_transfer;
pub mod auth_results;
pub mod dto;
pub mod idle;
pub mod imap_folders;
pub mod imap_ops;
pub mod logging;
pub mod mime;
pub mod net;
pub mod oauth;
pub mod outbox;
pub mod outbox_service;
pub mod pop3;
pub mod rules;
pub mod smtp;
pub mod transfer;

pub use dto::{CommandDto, QueryDto};
pub use mime::{ParsedMessage, clean_header_value, decode_base64_safely, decode_rfc2047, parse_raw_mime};
pub use outbox::{
    DraftAttachment, DraftItem, OutboxItem, OutboxState, build_outgoing_mime_message, encode_base64_mime,
    extract_pure_email_address, format_rfc5322_message, prepare_forward, prepare_reply, prepare_reply_all,
    sanitize_attachment_filename, split_and_extract_email_addresses, validate_safe_save_path,
};
pub use smtp::{MailSecurity, SmtpDeliveryResult, send_smtp_message, test_smtp_login};

/// Event envelope — specification section 3.4.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub schema_version: u32,
    pub event_id: String,
    pub request_id: Option<String>,
    pub account_id: Option<String>,
    pub occurred_at: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: serde_json::Value,
}

impl EventEnvelope {
    pub fn new(event_type: impl Into<String>, request_id: Option<String>) -> Self {
        Self {
            schema_version: 1,
            event_id: Uuid::new_v4().to_string(),
            request_id,
            account_id: None,
            occurred_at: chrono::Utc::now().to_rfc3339(),
            event_type: event_type.into(),
            payload: serde_json::json!({}),
        }
    }

    pub fn with_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    pub fn with_payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }

    /// Add or replace one field of an object payload.
    pub fn with_payload_field(mut self, key: &str, value: serde_json::Value) -> Self {
        if let Some(obj) = self.payload.as_object_mut() {
            obj.insert(key.to_string(), value);
        }
        self
    }
}

/// Stable error codes — specification section 3.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorCode {
    AuthRequired,
    AuthRejected,
    TokenExpired,
    NetworkUnavailable,
    TlsValidationFailed,
    RateLimited,
    ImapConflict,
    MessageNotFound,
    SmtpRejected,
    SmtpDeliveryUnknown,
    StorageLocked,
    StorageCorrupt,
    MigrationFailed,
    AttachmentBlocked,
    Cancelled,
    InternalError,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::AuthRequired => "AUTH_REQUIRED",
            ErrorCode::AuthRejected => "AUTH_REJECTED",
            ErrorCode::TokenExpired => "TOKEN_EXPIRED",
            ErrorCode::NetworkUnavailable => "NETWORK_UNAVAILABLE",
            ErrorCode::TlsValidationFailed => "TLS_VALIDATION_FAILED",
            ErrorCode::RateLimited => "RATE_LIMITED",
            ErrorCode::ImapConflict => "IMAP_CONFLICT",
            ErrorCode::MessageNotFound => "MESSAGE_NOT_FOUND",
            ErrorCode::SmtpRejected => "SMTP_REJECTED",
            ErrorCode::SmtpDeliveryUnknown => "SMTP_DELIVERY_UNKNOWN",
            ErrorCode::StorageLocked => "STORAGE_LOCKED",
            ErrorCode::StorageCorrupt => "STORAGE_CORRUPT",
            ErrorCode::MigrationFailed => "MIGRATION_FAILED",
            ErrorCode::AttachmentBlocked => "ATTACHMENT_BLOCKED",
            ErrorCode::Cancelled => "CANCELLED",
            ErrorCode::InternalError => "INTERNAL_ERROR",
        }
    }
}

impl std::str::FromStr for ErrorCode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_uppercase().as_str() {
            "AUTH_REQUIRED" => Ok(Self::AuthRequired),
            "AUTH_REJECTED" => Ok(Self::AuthRejected),
            "TOKEN_EXPIRED" => Ok(Self::TokenExpired),
            "NETWORK_UNAVAILABLE" => Ok(Self::NetworkUnavailable),
            "TLS_VALIDATION_FAILED" => Ok(Self::TlsValidationFailed),
            "RATE_LIMITED" => Ok(Self::RateLimited),
            "IMAP_CONFLICT" => Ok(Self::ImapConflict),
            "MESSAGE_NOT_FOUND" => Ok(Self::MessageNotFound),
            "SMTP_REJECTED" => Ok(Self::SmtpRejected),
            "SMTP_DELIVERY_UNKNOWN" => Ok(Self::SmtpDeliveryUnknown),
            "STORAGE_LOCKED" => Ok(Self::StorageLocked),
            "STORAGE_CORRUPT" => Ok(Self::StorageCorrupt),
            "MIGRATION_FAILED" => Ok(Self::MigrationFailed),
            "ATTACHMENT_BLOCKED" => Ok(Self::AttachmentBlocked),
            "CANCELLED" => Ok(Self::Cancelled),
            "INTERNAL_ERROR" => Ok(Self::InternalError),
            _ => Err(format!("unknown error code: {s}")),
        }
    }
}

/// Error model — specification section 3.5.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreError {
    pub code: String,
    pub message_key: String,
    pub retryable: bool,
    pub retry_after: Option<u64>,
    pub correlation_id: String,
}

impl CoreError {
    pub fn new(code: &str, message_key: &str) -> Self {
        Self {
            code: code.to_string(),
            message_key: message_key.to_string(),
            retryable: false,
            retry_after: None,
            correlation_id: Uuid::new_v4().to_string(),
        }
    }

    pub fn new_code(code: ErrorCode, message_key: &str) -> Self {
        Self::new(code.as_str(), message_key)
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn retry_after(mut self, secs: u64) -> Self {
        self.retry_after = Some(secs);
        self
    }
}

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Clone)]
pub struct CoreConfig {
    pub database_path: String,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self { database_path: get_default_database_path().to_string_lossy().to_string() }
    }
}

struct EventQueue {
    queue: Mutex<VecDeque<EventEnvelope>>,
    notify: Condvar,
    /// Structured log of every event (§16); `None` until the application sets one.
    logger: std::sync::RwLock<Option<Arc<logging::Logger>>>,
}

/// Payload fields recorded in the log: states, codes and counts, never
/// content (no subjects, bodies, addresses, server texts or secrets).
const LOGGED_EVENT_FIELDS: &[&str] = &[
    "status",
    "state",
    "code",
    "message_key",
    "phase",
    "count",
    "attempt_count",
    "remaining_count",
    "has_more",
    "imported",
    "failed",
    "aborted",
    "complete",
    "reconciled",
    "retryable",
];

/// The log record for one backend event (§16): severity from the event,
/// the event type as code, the request id as correlation id, safe fields only.
pub fn log_event_for(evt: &EventEnvelope) -> logging::LogEvent {
    let t = evt.event_type.as_str();
    let has_code = evt.payload.get("code").is_some_and(|c| !c.is_null() && c != "");
    let severity = if t.contains("failed") || t.contains("error") || has_code {
        logging::LogLevel::Error
    } else if t.contains("delivery_unknown") || t.contains("removed") || t.contains("target_missing") {
        logging::LogLevel::Warn
    } else {
        logging::LogLevel::Info
    };
    let component = t.split('.').next().unwrap_or("core").to_string();
    let correlation = evt.request_id.clone().unwrap_or_else(|| evt.event_id.clone());
    let mut record = logging::LogEvent::new(severity, component, t, correlation, "");
    for key in LOGGED_EVENT_FIELDS {
        if let Some(v) = evt.payload.get(*key).filter(|v| !v.is_null() && !v.is_object() && !v.is_array()) {
            let _ = record.add_param(*key, v);
        }
    }
    if let Some(acct) = evt.account_id.as_deref().or_else(|| evt.payload.get("account_id").and_then(|v| v.as_str())) {
        let _ = record.add_param("account", logging::mask_emails(acct));
    }
    record
}

impl EventQueue {
    fn new() -> Self {
        Self { queue: Mutex::new(VecDeque::new()), notify: Condvar::new(), logger: std::sync::RwLock::new(None) }
    }

    fn push(&self, evt: EventEnvelope) {
        if let Some(logger) = self.logger.read().ok().and_then(|l| l.clone()) {
            logger.log(&log_event_for(&evt));
        }
        let mut q = self.queue.lock().unwrap();
        q.push_back(evt);
        self.notify.notify_one();
    }

    fn poll(&self, max_items: usize, timeout_ms: u64, shutdown: &AtomicBool) -> Vec<EventEnvelope> {
        if max_items == 0 {
            return Vec::new();
        }
        let mut q = self.queue.lock().unwrap();
        loop {
            if let Some(evt) = q.pop_front() {
                let mut result = vec![evt];
                while result.len() < max_items {
                    match q.pop_front() {
                        Some(evt) => result.push(evt),
                        None => break,
                    }
                }
                return result;
            }
            if shutdown.load(Ordering::SeqCst) || timeout_ms == 0 {
                return Vec::new();
            }
            let (guard, waited) = self.notify.wait_timeout(q, Duration::from_millis(timeout_ms)).unwrap();
            q = guard;
            if waited.timed_out() {
                return Vec::new();
            }
        }
    }

    fn wake_all(&self) {
        self.notify.notify_all();
    }
}

struct InFlight {
    count: Mutex<usize>,
    notify: Condvar,
}

impl InFlight {
    fn new() -> Self {
        Self { count: Mutex::new(0), notify: Condvar::new() }
    }

    fn increment(&self) {
        *self.count.lock().unwrap() += 1;
    }

    fn decrement(&self) {
        let mut n = self.count.lock().unwrap();
        *n -= 1;
        self.notify.notify_all();
    }

    fn wait_idle(&self, timeout_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut n = self.count.lock().unwrap();
        while *n > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, waited) = self.notify.wait_timeout(n, deadline - now).unwrap();
            n = guard;
            if waited.timed_out() {
                break;
            }
        }
    }
}

struct InFlightGuard(Arc<InFlight>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.decrement();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountItem {
    pub id: String,
    pub provider: String,
    pub display_name: String,
    pub email_address: String,
    pub status: String,
    pub auth_method: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: String,
    /// Login name for IMAP/SMTP when it differs from the e-mail address
    /// (manual setup only). Empty means "use the e-mail address".
    #[serde(default)]
    pub username: String,
    /// Incoming protocol: `imap` (default) or `pop3`. A POP3 account uses
    /// the incoming server fields (`imap_host`, `imap_port`, `imap_tls`).
    #[serde(default)]
    pub incoming_protocol: String,
}

/// Normalised incoming protocol: `pop3`, anything else is `imap`.
pub fn clean_protocol(value: &str) -> &'static str {
    if value.trim().eq_ignore_ascii_case("pop3") { "pop3" } else { "imap" }
}

/// Normalised optional login name: trimmed, at most 320 characters, no control characters.
pub fn clean_username(value: &str) -> String {
    let v = value.trim();
    if v.len() > 320 || v.chars().any(|c| c.is_control()) {
        return String::new();
    }
    v.to_string()
}

impl AccountItem {
    /// Name used to log in to IMAP/SMTP: the configured user name, otherwise the
    /// e-mail address. OAuth accounts always use the identity from their grant.
    pub fn login_name(&self) -> &str {
        if self.auth_method != "oauth2" && !self.username.trim().is_empty() {
            self.username.trim()
        } else {
            &self.email_address
        }
    }

    /// Incoming server security (implicit TLS on 993, or 995 for POP3, unless
    /// STARTTLS or no encryption was chosen).
    pub fn imap_security(&self) -> MailSecurity {
        let implicit = if self.is_pop3() { 995 } else { 993 };
        MailSecurity::from_config(&self.imap_tls, self.imap_port, implicit)
    }

    /// Mail is received over POP3 (one mailbox, no server folders or flags).
    pub fn is_pop3(&self) -> bool {
        self.incoming_protocol == "pop3"
    }

    /// Outgoing server security (implicit TLS on 465 unless STARTTLS was chosen).
    pub fn smtp_security(&self) -> MailSecurity {
        MailSecurity::from_config(&self.smtp_tls, self.smtp_port, 465)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredFolder {
    /// Raw (modified UTF-7) name, used for SELECT.
    pub remote_name: String,
    pub special_use: Option<String>,
    /// Decoded name for display.
    #[serde(default)]
    pub display_name: String,
    /// `inbox` / `sent` for synchronised folders.
    #[serde(default)]
    pub role: Option<String>,
    /// Hierarchy delimiter reported by LIST (`None`: flat namespace).
    #[serde(default)]
    pub delimiter: Option<String>,
    /// False for `\Noselect` folders, which only contain other folders.
    #[serde(default = "selectable_default")]
    pub selectable: bool,
}

fn selectable_default() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchedHeader {
    pub uid: u32,
    pub uidvalidity: u32,
    pub sender: String,
    pub subject: String,
    pub date: String,
    pub size: u32,
    pub flags: Vec<String>,
    pub message_id: Option<String>,
    pub body_preview: Option<String>,
    /// `To:` header (shown instead of the sender for sent mail).
    #[serde(default)]
    pub recipients: String,
    /// Raw remote mailbox the header was fetched from.
    #[serde(default)]
    pub folder: String,
    /// `inbox` / `sent`.
    #[serde(default)]
    pub folder_role: String,
    /// Top-level `Content-Type` (attachment indicator for the list filter).
    #[serde(default)]
    pub content_type: String,
    /// Threading headers (§14).
    #[serde(default)]
    pub in_reply_to: String,
    #[serde(default)]
    pub references: String,
    /// Real attachments according to the server's BODYSTRUCTURE; `None` when
    /// the server did not tell (the UI then estimates from Content-Type).
    #[serde(default)]
    pub has_attachments: Option<bool>,
    /// POP3 accounts: the server's UIDL of this message (its identity, see
    /// `pop3.rs`); empty for IMAP.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pop3_uidl: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactItem {
    pub id: String,
    pub email_address: String,
    pub display_name: String,
    pub source: String,
    pub is_favorite: bool,
    pub user_notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleItem {
    pub id: String,
    pub conditions: String,
    pub actions: String,
    pub execution_order: u32,
    pub is_enabled: bool,
}

/// Link security evaluation result (§9.3, §17).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkSecurityResult {
    pub url: String,
    pub display_text: String,
    pub is_suspicious: bool,
    pub reasons: Vec<String>,
}

pub fn analyze_link_security(display_text: &str, destination_url: &str) -> LinkSecurityResult {
    let mut reasons = Vec::new();
    let dest_trim = destination_url.trim();
    let dest_lower = dest_trim.to_lowercase();
    let display_trim = display_text.trim();
    let display_lower = display_trim.to_lowercase();

    if dest_lower.starts_with("javascript:")
        || dest_lower.starts_with("data:")
        || dest_lower.starts_with("vbscript:")
        || dest_lower.starts_with("file:")
    {
        reasons.push("Nepovolené nebo aktivní schéma odkazu (např. javascript, data nebo lokální soubor)".to_string());
    }

    let host_part = dest_lower
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");

    let is_ip = host_part.split('.').count() == 4 && host_part.split('.').all(|seg| seg.parse::<u8>().is_ok());
    if is_ip {
        reasons.push("Cílová adresa odkazu je přímá číselná IP adresa namísto doménového jména".to_string());
    }

    if host_part.starts_with("xn--") || host_part.contains(".xn--") {
        reasons
            .push("Odkaz používá mezinárodní doménu (IDN / Punycode), což může maskovat podvrženou doménu".to_string());
    }

    if (display_lower.contains("http://")
        || display_lower.contains("https://")
        || display_lower.contains(".cz")
        || display_lower.contains(".com"))
        && !display_lower.is_empty()
    {
        let disp_host = display_lower
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .split('/')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("");

        if !disp_host.is_empty() && !host_part.is_empty() && disp_host != host_part {
            reasons.push(format!(
                "Text odkazu zobrazuje jinou doménu ('{}') než skutečný cíl ('{}')",
                disp_host, host_part
            ));
        }
    }

    let is_suspicious = !reasons.is_empty();
    LinkSecurityResult { url: dest_trim.to_string(), display_text: display_trim.to_string(), is_suspicious, reasons }
}

pub fn parse_vcf_contacts(vcf_content: &str) -> Vec<ContactItem> {
    let mut contacts = Vec::new();
    let mut current_name = String::new();
    let mut current_email = String::new();
    let mut in_vcard = false;

    for line in vcf_content.lines() {
        let line_trimmed = line.trim();
        let upper = line_trimmed.to_ascii_uppercase();

        if upper == "BEGIN:VCARD" {
            in_vcard = true;
            current_name.clear();
            current_email.clear();
        } else if upper == "END:VCARD" {
            if in_vcard && !current_email.is_empty() {
                let name = if current_name.is_empty() { current_email.clone() } else { current_name.clone() };
                contacts.push(ContactItem {
                    id: Uuid::new_v4().to_string(),
                    email_address: current_email.clone(),
                    display_name: name,
                    source: "vcf_import".to_string(),
                    is_favorite: false,
                    user_notes: String::new(),
                });
            }
            in_vcard = false;
        } else if in_vcard {
            if upper.starts_with("FN:") || upper.starts_with("FN;") {
                if let Some(pos) = line_trimmed.find(':') {
                    current_name = clean_header_value(line_trimmed[pos + 1..].trim());
                }
            } else if (upper.starts_with("EMAIL:") || upper.starts_with("EMAIL;"))
                && let Some(pos) = line_trimmed.find(':')
            {
                current_email = line_trimmed[pos + 1..].trim().to_string();
            }
        }
    }

    contacts
}

pub fn export_contacts_to_vcf(contacts: &[ContactItem]) -> String {
    let mut out = String::new();
    for c in contacts {
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        out.push_str(&format!("FN:{}\r\n", c.display_name));
        out.push_str(&format!("EMAIL;TYPE=INTERNET:{}\r\n", c.email_address));
        if !c.user_notes.is_empty() {
            out.push_str(&format!("NOTE:{}\r\n", c.user_notes.replace('\n', "\\n")));
        }
        out.push_str("END:VCARD\r\n");
    }
    out
}

pub fn parse_mbox_messages(mbox_content: &str) -> Vec<String> {
    let mut messages = Vec::new();
    let mut current_msg = String::new();

    for line in mbox_content.lines() {
        if line.starts_with("From ") {
            if !current_msg.trim().is_empty() {
                messages.push(current_msg.clone());
                current_msg.clear();
            }
        } else {
            current_msg.push_str(line);
            current_msg.push_str("\r\n");
        }
    }

    if !current_msg.trim().is_empty() {
        messages.push(current_msg);
    }

    messages
}

pub fn export_messages_to_mbox(messages: &[String]) -> String {
    let mut out = String::new();
    for msg in messages {
        out.push_str("From easymail@local Mon Jan 01 00:00:00 2026\r\n");
        for line in msg.lines() {
            if line.starts_with("From ") || line.starts_with(">From ") {
                out.push('>');
            }
            out.push_str(line);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
    }
    out
}

/// Credential for IMAP/SMTP authentication. `Debug` is redacted.
///
/// `XOAuth2` accounts can only authenticate with a bearer token: there is no
/// code path from an OAuth account to password authentication (§8, §27.6).
#[derive(Clone)]
pub enum MailAuth {
    Password(String),
    XOAuth2 { user: String, access_token: String },
}

impl std::fmt::Debug for MailAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Password(_) => f.write_str("MailAuth::Password(<redacted>)"),
            Self::XOAuth2 { .. } => f.write_str("MailAuth::XOAuth2(<redacted>)"),
        }
    }
}

/// Resolve the credential for an account: an OAuth access token (refreshed
/// when needed) for `oauth2` accounts, otherwise the stored password.
/// Default undo-send delay (§7.2, §28).
pub const DEFAULT_SEND_DELAY_SECONDS: u32 = 5;
/// Minimum wait before sending restored messages after a start.
const RESTORE_MIN_DELAY: Duration = Duration::from_secs(3);

fn outbox_emitter(queue: Arc<EventQueue>) -> Arc<dyn Fn(EventEnvelope) + Send + Sync> {
    Arc::new(move |evt| queue.push(evt))
}

/// Outbox item for the UI: queue state and envelope, never the message bytes.
fn outbox_item_json(item: &OutboxItem) -> serde_json::Value {
    serde_json::json!({
        "id": item.id,
        "account_id": item.account_id,
        "recipients": item.recipients,
        "subject": item.subject,
        "status": item.state.as_str(),
        "attempt_count": item.attempt_count,
        "next_retry_at": item.next_retry_at,
        "last_error": item.last_error,
        "send_delay_seconds": item.send_delay_seconds,
        "draft_id": item.draft_id,
        "created_at": item.created_at,
        "updated_at": item.updated_at,
    })
}

/// One SMTP delivery of a stored outbox item (runs on a blocking thread).
/// A missing account or credential is reported, never "sent"; a credential
/// problem is not retried automatically (the user must sign in again).
fn deliver_outbox_item(
    accounts: &Mutex<HashMap<String, AccountItem>>,
    secrets: &dyn SecretStore,
    oauth_rt: &oauth::OAuthRuntime,
    item: &OutboxItem,
) -> SmtpDeliveryResult {
    let Some(acct) = accounts.lock().unwrap().get(&item.account_id).cloned() else {
        return SmtpDeliveryResult::Permanent("Účet, ze kterého se měla zpráva odeslat, není nastaven.".to_string());
    };
    let auth = match mail_auth_for(secrets, oauth_rt, &acct) {
        Ok(auth) => auth,
        Err(e) if e.retryable => {
            return SmtpDeliveryResult::Retryable(format!("Přihlášení se dočasně nezdařilo ({}).", e.code));
        }
        Err(e) => {
            return SmtpDeliveryResult::Permanent(format!(
                "K účtu chybí platné přihlášení ({}). Přihlaste se znovu a zprávu odešlete znovu.",
                e.code
            ));
        }
    };
    send_smtp_message(
        &acct.smtp_host,
        acct.smtp_port,
        acct.smtp_security(),
        acct.login_name(),
        &auth,
        &item.sender,
        &item.recipients,
        &item.serialized_message,
    )
}

/// Server-side operation on one message (§4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteMessageOp {
    Move {
        target: String,
    },
    Copy {
        target: String,
    },
    /// Move to the account's Trash folder (`None`: no Trash known, refused).
    Trash {
        trash: Option<String>,
    },
    /// Expunge only this message (confirmed by the user).
    Permanent,
}

pub(crate) fn mail_auth_for(
    store: &dyn SecretStore,
    oauth_rt: &oauth::OAuthRuntime,
    acct: &AccountItem,
) -> Result<MailAuth, CoreError> {
    if acct.auth_method == "oauth2" {
        let fetch = || oauth_rt.access_token(store, &acct.id);
        let result = match tokio::runtime::Handle::try_current() {
            Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(fetch)
            }
            _ => fetch(),
        };
        return result
            .map(|(user, access_token)| MailAuth::XOAuth2 { user, access_token })
            .map_err(|f| f.to_core_error());
    }
    let lookup = |k: &str| store.retrieve(&account_credential_key(k)).ok().flatten().filter(|b| !b.is_empty());
    lookup(&acct.id)
        .or_else(|| lookup(&acct.email_address.to_ascii_lowercase()))
        .map(|b| MailAuth::Password(String::from_utf8_lossy(&b).to_string()))
        .ok_or_else(|| CoreError::new_code(ErrorCode::AuthRequired, "account.no_password"))
}

/// Account a local message belongs to (from its id). Without an account in the
/// id (legacy ids) the only configured account is used; with several accounts
/// nothing is guessed.
fn account_for_message(
    accounts: &Mutex<HashMap<String, AccountItem>>,
    msg_ref: &imap_folders::MessageRef,
) -> Option<AccountItem> {
    let map = accounts.lock().unwrap();
    match &msg_ref.account_id {
        Some(id) => map.get(id).cloned(),
        None if map.len() == 1 => map.values().next().cloned(),
        None => None,
    }
}

/// Account and remote mailbox for a message operation. Errors instead of
/// falling back to INBOX, which would change a different message (§4.2).
fn resolve_message_target(
    accounts: &Mutex<HashMap<String, AccountItem>>,
    folder_names: &imap_folders::FolderNames,
    message_id: &str,
) -> Result<(AccountItem, String, u32), CoreError> {
    let msg_ref = imap_folders::parse_message_ref(message_id);
    if msg_ref.uid == 0 {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.invalid_uid"));
    }
    let acct = account_for_message(accounts, &msg_ref)
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"))?;
    let mailbox = folder_names
        .mailbox_for(&acct.id, &msg_ref)
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "folder.unknown_mailbox"))?;
    Ok((acct, mailbox, msg_ref.uid))
}

fn remote_failed_event(message_id: &str, err: &CoreError, request_id: &str) -> EventEnvelope {
    EventEnvelope::new("message.remote_update_failed", Some(request_id.to_string()))
        .with_payload(serde_json::json!({ "message_id": message_id, "code": err.code, "message_key": err.message_key }))
}

/// Remember the remote names of synchronised folders (e.g. the real Sent folder).
fn remember_folder_names(names: &imap_folders::FolderNames, account_id: &str, folders: &[DiscoveredFolder]) {
    if let Some(sent) = folders.iter().find(|f| f.role.as_deref() == Some(imap_folders::ROLE_SENT)) {
        names.set(account_id, imap_folders::ROLE_SENT, &sent.remote_name);
    }
}

/// Tell the UI which folder is synchronised as "Sent", or that none was found
/// (with the discovered folder names, so the user can see what the server offers).
fn sent_folder_report(account_id: &str, folders: &[DiscoveredFolder], request_id: &str) -> Option<EventEnvelope> {
    let names: Vec<&str> = folders.iter().map(|f| f.display_name.as_str()).collect();
    let (event_type, sent) = match folders.iter().find(|f| f.role.as_deref() == Some(imap_folders::ROLE_SENT)) {
        Some(sent) => ("folder.sent_found", Some(sent.display_name.clone())),
        None => ("folder.sent_not_found", None),
    };
    Some(
        EventEnvelope::new(event_type, Some(request_id.to_string()))
            .with_account_id(account_id.to_string())
            .with_payload(serde_json::json!({ "account_id": account_id, "sent_folder": sent, "folders": names })),
    )
}

/// Event telling the UI that an OAuth account must be signed in again.
fn reauth_required_event(acct: &AccountItem, err: &CoreError, request_id: &str) -> EventEnvelope {
    EventEnvelope::new("account.reauth_required", Some(request_id.to_string()))
        .with_account_id(acct.id.clone())
        .with_payload(serde_json::json!({
            "id": acct.id,
            "email_address": acct.email_address,
            "provider": acct.provider,
            "code": err.code,
            "message_key": err.message_key,
        }))
}

/// Read one CRLF-terminated line byte by byte from a plain socket, so nothing
/// after the line is consumed before the TLS upgrade (STARTTLS, RFC 2595).
fn read_plain_line(tcp: &mut TcpStream) -> Result<String, CoreError> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < 8192 {
        match tcp.read(&mut byte) {
            Ok(1) => {
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            _ => return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.greeting_failed")),
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// An unencrypted server (`MailSecurity::Plaintext`) is accepted only when the
/// user confirmed it in the UI (`allow_plaintext: true`, sent only after the
/// warning dialog) or when the account is loaded from the database, where it
/// was stored after that confirmation. OAuth accounts (Gmail, Microsoft 365)
/// are never unencrypted.
pub(crate) fn check_plaintext_choice(
    params: &serde_json::Value,
    is_oauth: bool,
    loaded_from_storage: bool,
    securities: &[MailSecurity],
) -> Result<(), CoreError> {
    if securities.iter().all(MailSecurity::is_encrypted) {
        return Ok(());
    }
    if is_oauth {
        return Err(CoreError::new_code(ErrorCode::TlsValidationFailed, "account.plaintext_oauth_refused"));
    }
    let confirmed = params.get("allow_plaintext").and_then(|v| v.as_bool()).unwrap_or(false);
    if confirmed || loaded_from_storage {
        Ok(())
    } else {
        Err(CoreError::new_code(ErrorCode::TlsValidationFailed, "account.plaintext_not_confirmed"))
    }
}

/// Lightweight incoming-server test: connect, secure, authenticate, LOGOUT.
/// Downloads nothing (§8 "incoming/outgoing connection tests").
pub fn test_imap_login(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
) -> Result<(), CoreError> {
    let mut stream = connect_and_login_imap(host, port, security, email, auth)?;
    let _ = stream.get_mut().write_all(b"Z99 LOGOUT\r\n");
    let _ = stream.get_mut().flush();
    Ok(())
}

fn connect_and_login_imap(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
) -> Result<net::MailConn, CoreError> {
    let tcp = smtp::connect_any(host, port, Duration::from_secs(10)).map_err(|failure| match failure {
        smtp::ConnectFailure::Resolve => CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.connect_failed"),
        smtp::ConnectFailure::Connect => CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.connect_timeout"),
    })?;

    tcp.set_read_timeout(Some(Duration::from_secs(25)))
        .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "imap.socket_config"))?;

    let connector = mail_tls_connector()
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_init_failed"))?;

    let mut stream = match security {
        MailSecurity::ImplicitTls => {
            let tls_stream = connector
                .connect(host, tcp)
                .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;
            let mut stream = BufReader::new(net::MailStream::Tls(tls_stream));
            let mut greeting = String::new();
            stream
                .read_line(&mut greeting)
                .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.greeting_failed"))?;
            if !greeting.starts_with("* OK") {
                return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.server_not_ready"));
            }
            stream
        }
        MailSecurity::StartTls => {
            // Mandatory upgrade before any credential is sent; no plaintext fallback.
            let mut tcp = tcp;
            let greeting = read_plain_line(&mut tcp)?;
            if !greeting.starts_with("* OK") {
                return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.server_not_ready"));
            }
            tcp.write_all(b"A00 STARTTLS\r\n")
                .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
            loop {
                let line = read_plain_line(&mut tcp)?;
                if line.starts_with("A00 OK") {
                    break;
                }
                if line.starts_with("A00 ") {
                    return Err(CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.starttls_unsupported"));
                }
            }
            let tls_stream = connector
                .connect(host, tcp)
                .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;
            BufReader::new(net::MailStream::Tls(tls_stream))
        }
        MailSecurity::Plaintext => {
            // Chosen explicitly by the user after a warning (net.rs); the login
            // below travels readable. The server's STARTTLS offer is not used,
            // because the user asked for no encryption at all (old servers
            // often offer it with a broken certificate).
            let mut stream = BufReader::new(net::MailStream::Plain(tcp));
            let mut greeting = String::new();
            stream
                .read_line(&mut greeting)
                .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.greeting_failed"))?;
            if !greeting.starts_with("* OK") {
                return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.server_not_ready"));
            }
            stream
        }
    };

    let (login_cmd, is_xoauth2) = match auth {
        MailAuth::Password(password) => {
            let clean_email = email.replace('\\', "\\\\").replace('"', "\\\"");
            let clean_pwd = password.replace('\\', "\\\\").replace('"', "\\\"");
            (format!("A01 LOGIN \"{}\" \"{}\"\r\n", clean_email, clean_pwd), false)
        }
        MailAuth::XOAuth2 { user, access_token } => {
            (format!("A01 AUTHENTICATE XOAUTH2 {}\r\n", oauth::xoauth2_initial_response(user, access_token)), true)
        }
    };

    stream
        .get_mut()
        .write_all(login_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut login_ok = false;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("A01 OK") {
            login_ok = true;
            break;
        } else if line.starts_with("A01 NO") || line.starts_with("A01 BAD") {
            break;
        } else if is_xoauth2 && line.starts_with('+') {
            // XOAUTH2 failure: the server sends an error challenge; reply with an
            // empty line to receive the tagged NO (RFC 7628 / Google, Microsoft).
            let _ = stream.get_mut().write_all(b"\r\n");
            let _ = stream.get_mut().flush();
        }
    }

    if !login_ok {
        // For OAuth accounts a rejected token means: sign in again (never a password).
        let key = if is_xoauth2 { "oauth.reauth_required" } else { "imap.auth_rejected" };
        let code = if is_xoauth2 { ErrorCode::TokenExpired } else { ErrorCode::AuthRejected };
        return Err(CoreError::new_code(code, key));
    }

    Ok(stream)
}

/// What one sync of an account covers besides INBOX and Sent (§6.1).
#[derive(Debug, Clone, Default)]
pub struct SyncOptions {
    /// Only this folder (on-demand open of Trash, Junk or a custom folder).
    pub only_folder: Option<String>,
    /// Further folders synchronised in the same connection (the open folder on F5).
    pub extra_folders: Vec<String>,
    /// sync.folder with `role: "sent"`: only the account's Sent folder, found
    /// in this connection's LIST and stored under the Sent role.
    pub only_sent: bool,
    /// Setting "synchronise all folders": every other selectable folder too,
    /// after Inbox, Sent and the extra folders, in the same connection.
    pub all_folders: bool,
    /// Folder names already stored locally, and the stored ones that hold
    /// messages with their UIDVALIDITY: used to recognise renamed folders.
    pub known_names: std::collections::HashSet<String>,
    pub cached_folders: Vec<(String, u32)>,
}

/// The remaining folders for "synchronise all folders": every selectable
/// listed folder not already a target, in LIST order (never `\Noselect`).
fn all_folder_targets(folders: &[DiscoveredFolder], taken: &[(String, &'static str)]) -> Vec<(String, &'static str)> {
    folders
        .iter()
        .filter(|f| f.selectable && !f.remote_name.eq_ignore_ascii_case("INBOX"))
        .filter(|f| !taken.iter().any(|(n, _)| n == &f.remote_name))
        .map(|f| (f.remote_name.clone(), imap_folders::ROLE_FOLDER))
        .collect()
}

impl SyncOptions {
    /// Options from command params: `folder` (sync.folder), `extra_folders`
    /// and `folder_inventory` keyed by account id.
    pub fn from_params(params: &serde_json::Value, account_id: &str, only_folder: Option<String>) -> Self {
        let strings = |v: Option<&serde_json::Value>| -> Vec<String> {
            v.and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).map(str::to_string).collect())
                .unwrap_or_default()
        };
        let inventory = params.get("folder_inventory").and_then(|i| i.get(account_id));
        let only_sent =
            only_folder.is_none() && params.get("role").and_then(|v| v.as_str()) == Some(imap_folders::ROLE_SENT);
        Self {
            only_folder,
            only_sent,
            extra_folders: strings(params.get("extra_folders").and_then(|e| e.get(account_id))),
            all_folders: params.get("all_folders").and_then(|v| v.as_bool()).unwrap_or(false),
            known_names: strings(inventory.and_then(|i| i.get("names"))).into_iter().collect(),
            cached_folders: inventory
                .and_then(|i| i.get("cached"))
                .and_then(|c| c.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|c| {
                            Some((c.get("name")?.as_str()?.to_string(), c.get("uidvalidity")?.as_u64()? as u32))
                        })
                        .filter(|(_, uv)| *uv != 0)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// Renamed folders: a stored folder with cached mail is no longer listed and
/// exactly one newly listed folder has the same UIDVALIDITY (RFC 3501 keeps it
/// on RENAME). `status_of` asks the server; it is called only when a cached
/// folder vanished, and only for folders that are new to us.
pub fn detect_renames(
    listed: &[DiscoveredFolder],
    opts: &SyncOptions,
    mut status_of: impl FnMut(&str) -> Option<u32>,
) -> Vec<(String, String)> {
    let listed_names: std::collections::HashSet<&str> = listed.iter().map(|f| f.remote_name.as_str()).collect();
    let vanished: Vec<&(String, u32)> = opts
        .cached_folders
        .iter()
        .filter(|(n, _)| !listed_names.contains(n.as_str()) && !n.eq_ignore_ascii_case("INBOX"))
        .collect();
    if vanished.is_empty() {
        return Vec::new();
    }
    let candidates: Vec<(String, u32)> = listed
        .iter()
        .filter(|f| {
            f.selectable && !opts.known_names.contains(&f.remote_name) && !f.remote_name.eq_ignore_ascii_case("INBOX")
        })
        .filter_map(|f| status_of(&f.remote_name).map(|uv| (f.remote_name.clone(), uv)))
        .collect();
    vanished
        .iter()
        .filter_map(|(old, uv)| {
            let mut matches = candidates.iter().filter(|(_, c)| c == uv);
            match (matches.next(), matches.next()) {
                (Some((new, _)), None) => Some((old.clone(), new.clone())),
                _ => None, // none or ambiguous: treat as removed
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct ImapSyncResult {
    pub folders: Vec<DiscoveredFolder>,
    /// Pairs (old remote name, new remote name) of renamed folders.
    pub renamed: Vec<(String, String)>,
    /// The server finished LIST with OK: `folders` is the complete list.
    pub folders_complete: bool,
    pub headers: Vec<FetchedHeader>,
    pub remaining_count: usize,
    pub has_more: bool,
}

fn fetch_headers_by_uids(
    stream: &mut net::MailConn,
    uids: &[u32],
    uidvalidity: u32,
    tag_seq: usize,
) -> Result<Vec<FetchedHeader>, CoreError> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }

    let uid_list_str: Vec<String> = uids.iter().map(|u| u.to_string()).collect();
    let uid_sequence = uid_list_str.join(",");

    let tag = format!("FU{:04}", tag_seq);
    let fetch_cmd = format!(
        "{} UID FETCH {} (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS (SUBJECT FROM TO DATE MESSAGE-ID CONTENT-TYPE IN-REPLY-TO REFERENCES)])\r\n",
        tag, uid_sequence
    );

    stream
        .get_mut()
        .write_all(fetch_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut headers = Vec::new();
    // State of the FETCH response being read: UID/size/flags from the FETCH
    // line, header bytes from the literal that follows (folded lines included).
    let mut current: Option<(u32, u32, Vec<String>)> = None;
    let mut header_buf: Vec<u8> = Vec::new();

    let ok_tag = format!("{} OK", tag);
    let no_tag = format!("{} NO", tag);
    let bad_tag = format!("{} BAD", tag);

    let finish = |current: &mut Option<(u32, u32, Vec<String>)>, buf: &mut Vec<u8>, out: &mut Vec<FetchedHeader>| {
        if let Some((uid, size, flags)) = current.take()
            && uid > 0
        {
            out.push(header_from_block(uid, uidvalidity, size, flags, buf));
        }
        buf.clear();
    };

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }

        if line.starts_with(&ok_tag) || line.starts_with(&no_tag) || line.starts_with(&bad_tag) {
            finish(&mut current, &mut header_buf, &mut headers);
            break;
        }

        if line.starts_with("* ") && line.contains("FETCH") {
            finish(&mut current, &mut header_buf, &mut headers);
            let mut state = parse_fetch_line(&line);
            // The header block is a literal `{n}`: read exactly n bytes, then
            // the rest of the response, which may still carry UID / FLAGS.
            if let Some(len) = trailing_literal(&line) {
                if let Ok(data) = read_imap_literal_data(stream, len) {
                    header_buf = data;
                }
                let mut tail = String::new();
                if stream.read_line(&mut tail).is_ok() {
                    let more = parse_fetch_line(&tail);
                    state.0 = state.0.or(more.0);
                    state.1 = state.1.or(more.1);
                    state.2 = state.2.or(more.2);
                }
            }
            current = Some((state.0.unwrap_or(0), state.1.unwrap_or(1024), state.2.unwrap_or_default()));
            continue;
        }

        if current.is_some() {
            header_buf.extend_from_slice(line.as_bytes());
        }
    }

    Ok(headers)
}

/// Header block size limit (§9.1); larger literals are not read as headers.
const MAX_HEADER_LITERAL: usize = 64 * 1024;

/// Length of a literal `{n}` that ends a response line.
fn trailing_literal(line: &str) -> Option<usize> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if !trimmed.ends_with('}') {
        return None;
    }
    let open = trimmed.rfind('{')?;
    let n = trimmed[open + 1..trimmed.len() - 1].parse::<usize>().ok()?;
    (n > 0 && n <= MAX_HEADER_LITERAL).then_some(n)
}

/// UID, RFC822.SIZE and FLAGS present on a FETCH response line. Only response
/// lines are parsed, never header text, so "UID 5" in a subject cannot change
/// the message identity.
fn parse_fetch_line(line: &str) -> (Option<u32>, Option<u32>, Option<Vec<String>>) {
    let number_after = |key: &str| -> Option<u32> {
        let pos = line.find(key)?;
        let rest = &line[pos + key.len()..];
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        rest[..end].parse().ok()
    };
    let flags = line.find("FLAGS (").and_then(|pos| {
        let rest = &line[pos + 7..];
        rest.find(')').map(|end| rest[..end].split_whitespace().map(str::to_string).collect())
    });
    (number_after("UID ").filter(|u| *u > 0), number_after("RFC822.SIZE "), flags)
}

/// Build a header record from the raw header block (RFC 5322, folded lines
/// unfolded and RFC 2047 decoded by the parser). Malformed input gives defaults.
pub(crate) fn header_from_block(
    uid: u32,
    uidvalidity: u32,
    size: u32,
    flags: Vec<String>,
    block: &[u8],
) -> FetchedHeader {
    // The literal ends with the closing ")" of the FETCH response.
    let trimmed: &[u8] = {
        let mut end = block.len();
        while end > 0 && matches!(block[end - 1], b'\r' | b'\n' | b')' | b' ') {
            end -= 1;
        }
        &block[..end]
    };
    let mut with_end = trimmed.to_vec();
    with_end.extend_from_slice(b"\r\n\r\n");
    let parsed = mailparse::parse_headers(&with_end).map(|(h, _)| h).unwrap_or_default();
    let get = |name: &str| {
        parsed
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case(name))
            .map(|h| clean_header_value(&h.get_value()))
            .filter(|v| !v.is_empty())
    };
    FetchedHeader {
        uid,
        uidvalidity,
        sender: get("From").unwrap_or_else(|| "Neznámý odesílatel".to_string()),
        subject: get("Subject").unwrap_or_else(|| "(Bez předmětu)".to_string()),
        date: get("Date").unwrap_or_default(),
        size,
        flags,
        message_id: get("Message-ID"),
        body_preview: None,
        recipients: get("To").unwrap_or_default(),
        folder: String::new(),
        folder_role: String::new(),
        content_type: get("Content-Type").unwrap_or_default(),
        in_reply_to: get("In-Reply-To").unwrap_or_default(),
        references: get("References").unwrap_or_default(),
        has_attachments: None,
        pop3_uidl: String::new(),
    }
}

/// Whether a BODYSTRUCTURE describes real attachments: a part with the
/// disposition `attachment` or with a file name (`filename`, or `name` of a
/// non-text part). Signatures (`smime.p7s`, `signature.asc`) do not count.
pub fn bodystructure_has_attachments(bodystructure: &str) -> bool {
    let upper = bodystructure.to_ascii_uppercase();
    let is_signature = |name: &str| {
        let n = name.trim().to_ascii_lowercase();
        n.ends_with(".p7s") || n == "signature.asc" || n.ends_with(".sig")
    };
    // `"FILENAME" "x.pdf"`, `"FILENAME*" "utf-8''x"`, `"NAME" "x"`, or a literal `{n}`.
    for key in ["\"FILENAME\" ", "\"FILENAME*\" ", "\"NAME\" ", "\"NAME*\" "] {
        let mut from = 0;
        while let Some(pos) = upper[from..].find(key) {
            let start = from + pos + key.len();
            from = start;
            let rest = &bodystructure[start..];
            if rest.starts_with('{') {
                return true; // a name sent as a literal (non-ASCII file names)
            }
            if let Some(value) = rest.strip_prefix('"').and_then(|r| r.split('"').next())
                && !value.is_empty()
                && !is_signature(value)
            {
                // A NAME parameter on a text part (charset with a name) is not enough on its own.
                let before = &upper[..from - key.len()];
                let part_type = before.rfind("(\"").map(|p| &before[p + 2..]).unwrap_or("");
                if key.contains("FILENAME") || !part_type.starts_with("TEXT\"") {
                    return true;
                }
            }
        }
    }
    upper.contains("(\"ATTACHMENT\" NIL)")
}

/// Attachment state of the given messages from `UID FETCH (BODYSTRUCTURE)`:
/// `uid → has attachments`. A failed or unreadable answer gives no entries,
/// so nothing is claimed about those messages.
fn fetch_attachment_flags(stream: &mut net::MailConn, uids: &[u32], tag_seq: usize) -> HashMap<u32, bool> {
    let mut out = HashMap::new();
    if uids.is_empty() {
        return out;
    }
    let tag = format!("FB{tag_seq:04}");
    let list: Vec<String> = uids.iter().map(u32::to_string).collect();
    let cmd = format!("{tag} UID FETCH {} (UID BODYSTRUCTURE)\r\n", list.join(","));
    if stream.get_mut().write_all(cmd.as_bytes()).is_err() || stream.get_mut().flush().is_err() {
        return out;
    }
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            return out;
        }
        if line.starts_with(&format!("{tag} ")) {
            return out;
        }
        // One response may continue after literals `{n}`: read them in.
        let mut response = line.clone();
        while let Some(len) = trailing_literal(&response) {
            match read_imap_literal_data(stream, len) {
                Ok(data) => response.push_str(&String::from_utf8_lossy(&data)),
                Err(_) => return out,
            }
            let mut more = String::new();
            if stream.read_line(&mut more).is_err() || more.is_empty() {
                return out;
            }
            response.push_str(&more);
        }
        if response.starts_with("* ") && response.contains(" FETCH ") {
            let upper = response.to_ascii_uppercase();
            let uid = upper.find("UID ").and_then(|p| {
                let digits: String = upper[p + 4..].chars().take_while(char::is_ascii_digit).collect();
                digits.parse::<u32>().ok()
            });
            if let (Some(uid), Some(pos)) = (uid, upper.find("BODYSTRUCTURE")) {
                out.insert(uid, bodystructure_has_attachments(&response[pos..]));
            }
        }
    }
}

/// `UID SEARCH <criteria>` in the selected folder. `None` unless the server
/// finished with OK, so an interrupted answer is never taken as complete.
fn search_uids(stream: &mut net::MailConn, tag: &str, criteria: &str) -> Result<Option<Vec<u32>>, CoreError> {
    let search_cmd = format!("{tag} UID SEARCH {criteria}\r\n");
    stream
        .get_mut()
        .write_all(search_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut uids = Vec::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("* SEARCH") {
            uids.extend(rest.split_whitespace().filter_map(|t| t.parse::<u32>().ok()));
        }
        if line.starts_with(&format!("{tag} OK")) {
            return Ok(Some(uids));
        }
        if line.starts_with(&format!("{tag} NO")) || line.starts_with(&format!("{tag} BAD")) {
            return Ok(None);
        }
    }
}

/// Read / star state and removals of the stored messages of one folder,
/// as the server has them now (§6.3 `syncing_flags`): changes made by other
/// programs or devices, found without downloading anything per message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FolderFlagState {
    pub folder: String,
    pub role: String,
    pub uidvalidity: u32,
    /// Stored UIDs that are unread on the server (all others are read).
    pub unseen: Vec<u32>,
    /// Stored UIDs that carry a star on the server.
    pub flagged: Vec<u32>,
    /// Stored UIDs the server no longer has (deleted or moved elsewhere).
    pub removed: Vec<u32>,
}

/// Compare the server's UNSEEN / FLAGGED / ALL answers with the stored UIDs.
/// `all`: `None` when the list of the folder's UIDs is not known to be
/// complete; nothing is reported as removed then.
pub fn folder_flag_state(
    folder: &str,
    role: &str,
    uidvalidity: u32,
    known: &imap_folders::KnownFolder,
    all: Option<&[u32]>,
    unseen: &[u32],
    flagged: &[u32],
) -> FolderFlagState {
    let only_known = |uids: &[u32]| {
        let mut v: Vec<u32> = uids.iter().copied().filter(|u| known.uids.contains(u)).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let removed = all
        .map(|all| {
            let present: std::collections::HashSet<u32> = all.iter().copied().collect();
            let mut v: Vec<u32> = known.uids.iter().copied().filter(|u| !present.contains(u)).collect();
            v.sort_unstable();
            v
        })
        .unwrap_or_default();
    FolderFlagState {
        folder: folder.to_string(),
        role: role.to_string(),
        uidvalidity,
        unseen: only_known(unseen),
        flagged: only_known(flagged),
        removed,
    }
}

/// Report a folder's server-side read / star state as `folder.flags`.
fn push_flag_state(queue: &EventQueue, request_id: &str, account_id: &str, state: FolderFlagState) {
    let mut payload = serde_json::to_value(&state).unwrap_or_default();
    payload["account_id"] = serde_json::json!(account_id);
    queue.push(
        EventEnvelope::new("folder.flags", Some(request_id.to_string()))
            .with_account_id(account_id.to_string())
            .with_payload(payload),
    );
}

/// Synchronise an account's incoming mail: IMAP folders, or the local Inbox
/// of a POP3 account (which also remembers the UIDLs for later body fetches).
#[allow(clippy::too_many_arguments)]
fn sync_incoming_progressive<F>(
    acct: &AccountItem,
    auth: &MailAuth,
    known: Option<&HashMap<String, imap_folders::KnownFolder>>,
    cancel_flag: &AtomicBool,
    opts: &SyncOptions,
    names: &imap_folders::FolderNames,
    on_batch: F,
    on_flags: &mut dyn FnMut(FolderFlagState),
) -> Result<ImapSyncResult, CoreError>
where
    F: FnMut(&[DiscoveredFolder], &[FetchedHeader], usize, bool) -> Result<(), CoreError>,
{
    if !acct.is_pop3() {
        return sync_imap_account_progressive(
            &acct.imap_host,
            acct.imap_port,
            acct.imap_security(),
            acct.login_name(),
            auth,
            known,
            cancel_flag,
            opts,
            on_batch,
            on_flags,
        );
    }
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::new_code(ErrorCode::Cancelled, "sync.cancelled"));
    }
    let known_uidls = known.and_then(|k| k.get(imap_folders::ROLE_INBOX)).map(|k| k.uidls.clone()).unwrap_or_default();
    let mut session =
        pop3::connect_and_login(&acct.imap_host, acct.imap_port, acct.imap_security(), acct.login_name(), auth)?;
    let result = pop3::sync_inbox(&mut session, &known_uidls, cancel_flag, on_batch);
    session.quit();
    let result = result?;
    names.set_pop3_uidls(&acct.id, result.uidls);
    Ok(ImapSyncResult {
        folders: vec![pop3::inbox_folder()],
        renamed: Vec::new(),
        folders_complete: true,
        headers: result.headers,
        remaining_count: 0,
        has_more: false,
    })
}

#[allow(clippy::too_many_arguments)]
fn sync_imap_account_progressive<F>(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
    known: Option<&HashMap<String, imap_folders::KnownFolder>>,
    cancel_flag: &AtomicBool,
    opts: &SyncOptions,
    mut on_batch: F,
    on_flags: &mut dyn FnMut(FolderFlagState),
) -> Result<ImapSyncResult, CoreError>
where
    F: FnMut(&[DiscoveredFolder], &[FetchedHeader], usize, bool) -> Result<(), CoreError>,
{
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::new_code(ErrorCode::Cancelled, "sync.cancelled"));
    }

    let mut stream = connect_and_login_imap(host, port, security, email, auth)?;

    // §6.1 steps 2–3: discover folders and their special-use roles.
    let _ = stream.get_mut().write_all(b"A02 LIST \"\" \"*\"\r\n");
    let _ = stream.get_mut().flush();

    let mut folders: Vec<DiscoveredFolder> = Vec::new();
    let mut folders_complete = false;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        // Mailbox name sent as a literal: `* LIST (...) "/" {n}` + n bytes + CRLF.
        if let Some((n, prefix)) = imap_folders::list_literal(&line) {
            let mut name = vec![0u8; n];
            if std::io::Read::read_exact(&mut stream, &mut name).is_err() {
                break;
            }
            let mut rest = String::new();
            let _ = stream.read_line(&mut rest);
            let name = String::from_utf8_lossy(&name).into_owned();
            line = format!("{prefix} {}\r\n", imap_folders::quote_mailbox(&name));
        }
        if let Some(entry) = imap_folders::parse_list_line(&line) {
            let role = imap_folders::folder_role(&entry);
            let special_use = imap_folders::special_use(&entry).map(str::to_string);
            folders.push(DiscoveredFolder {
                display_name: imap_folders::decode_imap_utf7(&entry.raw_name),
                delimiter: entry.delimiter.map(String::from),
                selectable: entry.selectable(),
                remote_name: entry.raw_name,
                special_use,
                role: role.map(str::to_string),
            });
        }
        if line.starts_with("A02 OK") {
            folders_complete = true;
        }
        if line.starts_with("A02 OK") || line.starts_with("A02 NO") || line.starts_with("A02 BAD") {
            break;
        }
    }
    if !folders.iter().any(|f| f.role.as_deref() == Some(imap_folders::ROLE_INBOX)) {
        folders.insert(
            0,
            DiscoveredFolder {
                remote_name: "INBOX".to_string(),
                display_name: "INBOX".to_string(),
                special_use: Some("\\Inbox".to_string()),
                role: Some(imap_folders::ROLE_INBOX.to_string()),
                delimiter: None,
                selectable: true,
            },
        );
    }

    // Synchronised folders: INBOX first, then the (first) Sent folder; or only
    // the one folder the user opened (Trash, Junk, custom), which must exist.
    // A STATUS per new folder, only when a folder with cached mail vanished.
    let mut status_tag = 0u32;
    let renamed = if folders_complete {
        detect_renames(&folders, opts, |name| {
            status_tag += 1;
            let tag = format!("RN{status_tag:03}");
            let cmd = format!("{tag} STATUS {} (UIDVALIDITY)\r\n", imap_folders::quote_mailbox(name));
            stream.get_mut().write_all(cmd.as_bytes()).ok()?;
            stream.get_mut().flush().ok()?;
            let mut uv = None;
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                if let Some(pos) = line.to_ascii_uppercase().find("UIDVALIDITY ") {
                    let rest = &line[pos + 12..];
                    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
                    uv = rest[..end].parse().ok();
                }
                if line.starts_with(&format!("{tag} ")) {
                    return if line.starts_with(&format!("{tag} OK")) { uv } else { None };
                }
            }
        })
    } else {
        Vec::new()
    };

    let only_folder = opts.only_folder.as_deref();
    let sent_folder = folders.iter().find(|f| f.role.as_deref() == Some(imap_folders::ROLE_SENT));
    let targets: Vec<(String, &'static str)> = match only_folder {
        // Opening Sent: only that folder, under its role (same ids as in every sync).
        None if opts.only_sent => match sent_folder {
            Some(sent) => vec![(sent.remote_name.clone(), imap_folders::ROLE_SENT)],
            None => {
                let _ = stream.get_mut().write_all(b"Z98 LOGOUT\r\n");
                return Err(CoreError::new_code(ErrorCode::MessageNotFound, "folder.sent_unknown"));
            }
        },
        Some(name) => {
            if !folders.iter().any(|f| f.remote_name == name) {
                let _ = stream.get_mut().write_all(b"Z98 LOGOUT\r\n");
                return Err(CoreError::new_code(ErrorCode::MessageNotFound, "folder.unknown_mailbox"));
            }
            // The Sent folder keeps its role also when it is opened by name.
            let role = if sent_folder.is_some_and(|s| s.remote_name == name) {
                imap_folders::ROLE_SENT
            } else {
                imap_folders::ROLE_FOLDER
            };
            vec![(name.to_string(), role)]
        }
        None => {
            let mut t = vec![("INBOX".to_string(), imap_folders::ROLE_INBOX)];
            if let Some(sent) = sent_folder {
                t.push((sent.remote_name.clone(), imap_folders::ROLE_SENT));
            }
            // The folder open in the UI, in the same connection (no second login).
            for extra in &opts.extra_folders {
                let listed = folders.iter().any(|f| &f.remote_name == extra && f.selectable);
                if listed && !t.iter().any(|(n, _)| n == extra) {
                    t.push((extra.clone(), imap_folders::ROLE_FOLDER));
                }
            }
            if opts.all_folders {
                t.extend(all_folder_targets(&folders, &t));
            }
            t
        }
    };

    const CHUNK_SIZE: usize = 200;
    let mut all_fetched_headers: Vec<FetchedHeader> = Vec::new();
    let mut tag_counter = 10;

    for (index, (mailbox, role)) in targets.iter().enumerate() {
        if cancel_flag.load(Ordering::SeqCst) {
            break;
        }
        let tag = format!("SL{:02}", index);
        let select_cmd = format!("{tag} SELECT {}\r\n", imap_folders::quote_mailbox(mailbox));
        let _ = stream.get_mut().write_all(select_cmd.as_bytes());
        let _ = stream.get_mut().flush();

        let mut exists_count: u32 = 0;
        let mut uidvalidity: u32 = 0;
        let mut selected = false;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).is_err() || line.is_empty() {
                break;
            }
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("* ")
                && upper.contains(" EXISTS")
                && let Some(n) = line.split_whitespace().nth(1).and_then(|t| t.parse::<u32>().ok())
            {
                exists_count = n;
            }
            if let Some(pos) = upper.find("UIDVALIDITY ") {
                let rest = &line[pos + 12..];
                let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
                if let Ok(uv) = rest[..end].parse::<u32>() {
                    uidvalidity = uv;
                }
            }
            if line.starts_with(&format!("{tag} OK")) {
                selected = true;
                break;
            }
            if line.starts_with(&format!("{tag} NO")) || line.starts_with(&format!("{tag} BAD")) {
                break;
            }
        }
        if !selected {
            continue;
        }
        // Known state is keyed by role, or by the remote name for on-demand folders.
        let known_key = if *role == imap_folders::ROLE_FOLDER { mailbox.as_str() } else { *role };
        let known_same = known.and_then(|k| k.get(known_key)).filter(|k| k.uidvalidity == uidvalidity);
        if exists_count == 0 {
            // An empty folder: every stored message was removed elsewhere.
            if let Some(k) = known_same.filter(|k| !k.uids.is_empty()) {
                on_flags(folder_flag_state(mailbox, role, uidvalidity, k, Some(&[]), &[], &[]));
            }
            continue;
        }

        let all_complete = search_uids(&mut stream, "S01", "ALL")?;
        let mut server_uids = all_complete.clone().unwrap_or_default();
        if server_uids.is_empty() {
            let uid_cmd = format!("S02 FETCH 1:{} (UID)\r\n", exists_count);
            let _ = stream.get_mut().write_all(uid_cmd.as_bytes());
            let _ = stream.get_mut().flush();
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).is_err() || line.is_empty() {
                    break;
                }
                if let Some(pos) = line.find("UID ") {
                    let rest = &line[pos + 4..];
                    let end_idx = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
                    if let Ok(u) = rest[..end_idx].parse::<u32>()
                        && u > 0
                    {
                        server_uids.push(u);
                    }
                }
                if line.starts_with("S02 OK") || line.starts_with("S02 NO") || line.starts_with("S02 BAD") {
                    break;
                }
            }
        }

        // Only what is not stored locally yet (UIDVALIDITY-aware, §4.2).
        let missing = imap_folders::missing_uids(&server_uids, uidvalidity, known.and_then(|k| k.get(known_key)));
        let total_missing = missing.len();
        let mut processed_so_far = 0;

        for chunk in missing.chunks(CHUNK_SIZE) {
            if cancel_flag.load(Ordering::SeqCst) {
                break;
            }
            tag_counter += 1;
            let mut batch_headers = fetch_headers_by_uids(&mut stream, chunk, uidvalidity, tag_counter)?;
            let attachments = fetch_attachment_flags(&mut stream, chunk, tag_counter);
            for h in &mut batch_headers {
                h.folder = mailbox.clone();
                h.folder_role = role.to_string();
                h.has_attachments = attachments.get(&h.uid).copied();
            }
            batch_headers.sort_unstable_by_key(|h| std::cmp::Reverse(h.uid));

            processed_so_far += chunk.len();
            let remaining_count = total_missing.saturating_sub(processed_so_far);
            let has_more = remaining_count > 0;

            if !batch_headers.is_empty() {
                on_batch(&folders, &batch_headers, remaining_count, has_more)?;
                all_fetched_headers.extend(batch_headers);
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // Headers of older stored messages that lack the newer fields
        // (Content-Type, In-Reply-To, References), only when UIDVALIDITY is unchanged.
        let known_folder = known.and_then(|k| k.get(known_key));
        let server_set: std::collections::HashSet<u32> = server_uids.iter().copied().collect();
        let refresh: Vec<u32> = known_folder
            .filter(|k| k.uidvalidity == uidvalidity)
            .map(|k| k.refresh.iter().copied().filter(|u| server_set.contains(u)).take(MAX_HEADER_REFRESH).collect())
            .unwrap_or_default();
        for chunk in refresh.chunks(CHUNK_SIZE) {
            if cancel_flag.load(Ordering::SeqCst) {
                break;
            }
            tag_counter += 1;
            let mut batch_headers = fetch_headers_by_uids(&mut stream, chunk, uidvalidity, tag_counter)?;
            let attachments = fetch_attachment_flags(&mut stream, chunk, tag_counter);
            for h in &mut batch_headers {
                h.folder = mailbox.clone();
                h.folder_role = role.to_string();
                h.has_attachments = attachments.get(&h.uid).copied();
            }
            if !batch_headers.is_empty() {
                on_batch(&folders, &batch_headers, 0, false)?;
            }
        }

        // Read / star changes and removals made by other programs, for the
        // messages stored before this sync: two short searches per folder.
        if let Some(k) = known_same.filter(|k| !k.uids.is_empty())
            && !cancel_flag.load(Ordering::SeqCst)
        {
            let unseen = search_uids(&mut stream, "F01", "UNSEEN")?;
            let flagged = search_uids(&mut stream, "F02", "FLAGGED")?;
            if let (Some(unseen), Some(flagged)) = (unseen, flagged) {
                let all = all_complete.as_deref();
                on_flags(folder_flag_state(mailbox, role, uidvalidity, k, all, &unseen, &flagged));
            }
        }
    }

    let _ = stream.get_mut().write_all(b"Z99 LOGOUT\r\n");
    let _ = stream.get_mut().flush();

    all_fetched_headers.sort_unstable_by_key(|h| std::cmp::Reverse(h.uid));
    Ok(ImapSyncResult {
        folders,
        renamed,
        folders_complete,
        headers: all_fetched_headers,
        remaining_count: 0,
        has_more: false,
    })
}

pub fn update_imap_message_flag(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
    mailbox: &str,
    uid: u32,
    flag: &str,
    add: bool,
) -> Result<(), CoreError> {
    let mut stream = connect_and_login_imap(host, port, security, email, auth)?;

    let clean_mailbox = mailbox.replace('"', "");
    let select_box = if clean_mailbox.trim().is_empty() { "INBOX" } else { &clean_mailbox };
    let select_cmd = format!("F01 SELECT \"{}\"\r\n", select_box);
    stream
        .get_mut()
        .write_all(select_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("F01 OK") {
            break;
        } else if line.starts_with("F01 NO") || line.starts_with("F01 BAD") {
            let _ = stream.get_mut().write_all(b"F01_EX LOGOUT\r\n");
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "imap.folder_select_failed"));
        }
    }

    let op = if add { "+FLAGS" } else { "-FLAGS" };
    let store_cmd = format!("F02 UID STORE {} {} ({})\r\n", uid, op, flag);
    stream
        .get_mut()
        .write_all(store_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("F02 OK") || line.starts_with("F02 NO") || line.starts_with("F02 BAD") {
            break;
        }
    }

    if flag.eq_ignore_ascii_case("\\Deleted") && add {
        let _ = stream.get_mut().write_all(b"F03 EXPUNGE\r\n");
        let _ = stream.get_mut().flush();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).is_err() || line.is_empty() {
                break;
            }
            if line.starts_with("F03 OK") || line.starts_with("F03 NO") || line.starts_with("F03 BAD") {
                break;
            }
        }
    }

    let _ = stream.get_mut().write_all(b"F04 LOGOUT\r\n");
    let _ = stream.get_mut().flush();
    Ok(())
}

fn read_imap_literal_data(stream: &mut net::MailConn, literal_len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; literal_len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

/// Exact bytes of a message from its account's incoming server: IMAP by
/// mailbox and UID, POP3 by the message's UIDL (`uidl_hint` from the stored
/// message, else the map filled by the last sync).
fn fetch_raw_for_account(
    acct: &AccountItem,
    auth: &MailAuth,
    names: &imap_folders::FolderNames,
    mailbox: &str,
    uid: u32,
    uidl_hint: Option<&str>,
) -> Result<Vec<u8>, CoreError> {
    if acct.is_pop3() {
        let uidl = uidl_hint
            .filter(|u| !u.is_empty())
            .map(str::to_string)
            .or_else(|| names.pop3_uidl(&acct.id, uid))
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "pop3.unknown_message"))?;
        let mut session =
            pop3::connect_and_login(&acct.imap_host, acct.imap_port, acct.imap_security(), acct.login_name(), auth)?;
        let raw = pop3::fetch_by_uidl(&mut session, &uidl);
        session.quit();
        return raw;
    }
    fetch_imap_message_raw(&acct.imap_host, acct.imap_port, acct.imap_security(), acct.login_name(), auth, mailbox, uid)
}

/// The same as text (lossy UTF-8), for the MIME parser.
fn fetch_body_for_account(
    acct: &AccountItem,
    auth: &MailAuth,
    names: &imap_folders::FolderNames,
    mailbox: &str,
    uid: u32,
    uidl_hint: Option<&str>,
) -> Result<String, CoreError> {
    fetch_raw_for_account(acct, auth, names, mailbox, uid, uidl_hint)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Exact bytes of one message (`BODY.PEEK[]`, so it is not marked read).
fn fetch_imap_message_raw(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
    mailbox: &str,
    uid: u32,
) -> Result<Vec<u8>, CoreError> {
    let mut stream = connect_and_login_imap(host, port, security, email, auth)?;

    let clean_mailbox = mailbox.replace('"', "");
    let select_box = if clean_mailbox.trim().is_empty() { "INBOX" } else { &clean_mailbox };
    let select_cmd = format!("B02 SELECT \"{}\"\r\n", select_box);
    stream
        .get_mut()
        .write_all(select_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("B02 OK") {
            break;
        } else if line.starts_with("B02 NO") || line.starts_with("B02 BAD") {
            let _ = stream.get_mut().write_all(b"B02_EXIT LOGOUT\r\n");
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "imap.folder_select_failed"));
        }
    }

    let fetch_cmd = format!("B03 UID FETCH {} (BODY.PEEK[])\r\n", uid);
    stream
        .get_mut()
        .write_all(fetch_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut body_bytes: Vec<u8> = Vec::new();
    let mut got_body = false;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }

        if line.starts_with("* ")
            && (line.contains("FETCH") || line.contains("BODY"))
            && line.trim_end().ends_with('}')
            && let Some(brace_start) = line.rfind('{')
        {
            let size_str = &line[brace_start + 1..line.trim_end().len() - 1];
            if let Ok(len) = size_str.parse::<usize>()
                && let Ok(data) = read_imap_literal_data(&mut stream, len)
            {
                body_bytes = data;
            }
        }

        if line.starts_with("B03 OK") {
            if !body_bytes.is_empty() {
                got_body = true;
            }
            break;
        } else if line.starts_with("B03 NO") || line.starts_with("B03 BAD") {
            break;
        }
    }

    if !got_body || body_bytes.is_empty() {
        let fetch_fallback = format!("B04 UID FETCH {} (RFC822)\r\n", uid);
        let _ = stream.get_mut().write_all(fetch_fallback.as_bytes());
        let _ = stream.get_mut().flush();

        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).is_err() || line.is_empty() {
                break;
            }
            if line.starts_with("* ")
                && line.contains("FETCH")
                && line.trim_end().ends_with('}')
                && let Some(brace_start) = line.rfind('{')
            {
                let size_str = &line[brace_start + 1..line.trim_end().len() - 1];
                if let Ok(len) = size_str.parse::<usize>()
                    && let Ok(data) = read_imap_literal_data(&mut stream, len)
                {
                    body_bytes = data;
                }
            }
            if line.starts_with("B04 OK") || line.starts_with("B04 NO") || line.starts_with("B04 BAD") {
                break;
            }
        }
    }

    let _ = stream.get_mut().write_all(b"B05 LOGOUT\r\n");
    let _ = stream.get_mut().flush();

    if body_bytes.is_empty() {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "imap.body_empty_or_not_found"));
    }

    Ok(body_bytes)
}

/// Exact bytes of several messages of one mailbox over one connection that is
/// already logged in. A missing message is an error for that message only; a
/// lost connection fails the rest.
fn fetch_imap_messages_raw(
    stream: &mut net::MailConn,
    mailbox: &str,
    uids: &[u32],
) -> Vec<(u32, Result<Vec<u8>, CoreError>)> {
    let lost = || CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.connection_lost");
    let send = |stream: &mut net::MailConn, cmd: &str| {
        stream.get_mut().write_all(cmd.as_bytes()).and_then(|_| stream.get_mut().flush())
    };
    if send(stream, &format!("X0001 SELECT {}\r\n", imap_folders::quote_mailbox(mailbox))).is_err() {
        return uids.iter().map(|u| (*u, Err(lost()))).collect();
    }
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).unwrap_or(0) == 0 {
            return uids.iter().map(|u| (*u, Err(lost()))).collect();
        }
        if line.starts_with("X0001 OK") {
            break;
        }
        if line.starts_with("X0001 ") {
            let err = || CoreError::new_code(ErrorCode::MessageNotFound, "imap.folder_select_failed");
            return uids.iter().map(|u| (*u, Err(err()))).collect();
        }
    }
    let mut out = Vec::with_capacity(uids.len());
    for (i, uid) in uids.iter().enumerate() {
        let tag = format!("X{:04}", i + 2);
        if send(stream, &format!("{tag} UID FETCH {uid} (BODY.PEEK[])\r\n")).is_err() {
            out.extend(uids[i..].iter().map(|u| (*u, Err(lost()))));
            return out;
        }
        let mut body: Option<Vec<u8>> = None;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).unwrap_or(0) == 0 {
                out.extend(uids[i..].iter().map(|u| (*u, Err(lost()))));
                return out;
            }
            if line.starts_with("* ")
                && line.contains("FETCH")
                && line.trim_end().ends_with('}')
                && let Some(open) = line.rfind('{')
                && let Ok(len) = line.trim_end()[open + 1..line.trim_end().len() - 1].parse::<usize>()
            {
                body = read_imap_literal_data(stream, len).ok();
            }
            if line.starts_with(&format!("{tag} ")) {
                break;
            }
        }
        out.push((
            *uid,
            body.filter(|b| !b.is_empty())
                .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "imap.body_empty_or_not_found")),
        ));
    }
    let _ = send(stream, "X9999 LOGOUT\r\n");
    out
}

/// Older messages whose headers are refreshed per folder and sync.
const MAX_HEADER_REFRESH: usize = 2000;

/// TLS for IMAP and SMTP: certificate chain and host name are always
/// validated against the system trust store (§17, no downgrade).
///
/// Only a build with the `integration-tests` feature (never a release build)
/// additionally trusts the one test CA named by `EASYMAIL_TEST_CA_PEM`, so the
/// tests against a local server run with full validation too.
pub(crate) fn mail_tls_connector() -> Result<native_tls::TlsConnector, native_tls::Error> {
    #[allow(unused_mut)]
    let mut builder = native_tls::TlsConnector::builder();
    #[cfg(feature = "integration-tests")]
    if let Some(path) = std::env::var_os("EASYMAIL_TEST_CA_PEM") {
        let pem = std::fs::read(&path).unwrap_or_default();
        builder.add_root_certificate(native_tls::Certificate::from_pem(&pem)?);
    }
    builder.build()
}

/// Largest .eml file that is opened (§9.1 size limit).
pub const MAX_EML_BYTES: u64 = 50 * 1024 * 1024;

/// Read a saved message file; refuses files over [`MAX_EML_BYTES`].
pub fn read_eml_file(path: &Path) -> CoreResult<Vec<u8>> {
    let meta = std::fs::metadata(path).map_err(|_| CoreError::new_code(ErrorCode::MessageNotFound, "eml.not_found"))?;
    if !meta.is_file() {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "eml.not_found"));
    }
    if meta.len() > MAX_EML_BYTES {
        return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "eml.too_large"));
    }
    std::fs::read(path).map_err(|_| CoreError::new_code(ErrorCode::MessageNotFound, "eml.read_failed"))
}

/// Readable view of a raw RFC 5322 message (untrusted input, §9.1): decoded
/// headers, plain-text body and attachment list. Never fails; malformed input
/// gives empty fields.
pub fn message_view_from_raw(raw: &[u8]) -> serde_json::Value {
    let headers = mailparse::parse_headers(raw).map(|(h, _)| h).unwrap_or_default();
    let get = |name: &str| {
        headers
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case(name))
            .map(|h| clean_header_value(&h.get_value()))
            .unwrap_or_default()
    };
    let parsed = parse_raw_mime(&String::from_utf8_lossy(raw));
    let attachments: Vec<serde_json::Value> = parsed
        .attachments
        .iter()
        .enumerate()
        .map(|(i, a)| {
            serde_json::json!({
                "index": i, "filename": a.filename, "content_type": a.content_type, "size": a.size,
            })
        })
        .collect();
    serde_json::json!({
        "sender": get("From"),
        "recipients": get("To"),
        "cc": get("Cc"),
        "date": get("Date"),
        "subject": get("Subject"),
        "message_id": get("Message-ID"),
        "body": parsed.text_body,
        "attachments": attachments,
        "has_remote_images": parsed.has_remote_images,
        "is_html_only": parsed.is_html_only,
    })
}

/// Write attachment `index` of a parsed message to the user-chosen path
/// (a directory gets the sanitised original name; §9.4).
pub fn save_parsed_attachment(parsed: &ParsedMessage, index: usize, target_path: &Path) -> CoreResult<PathBuf> {
    let att = parsed
        .attachments
        .get(index)
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "attachment.not_found"))?;
    let safe_name = sanitize_attachment_filename(&att.filename);
    let final_path = if target_path.is_dir() {
        validate_safe_save_path(target_path, &safe_name)?
    } else {
        let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
        let filename = target_path.file_name().and_then(|n| n.to_str()).unwrap_or(&safe_name);
        validate_safe_save_path(parent, filename)?
    };
    std::fs::write(&final_path, &att.data)
        .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "attachment.write_failed"))?;
    Ok(final_path)
}

pub struct EasyMailCore {
    runtime: Option<tokio::runtime::Runtime>,
    event_queue: Arc<EventQueue>,
    cancellation_tokens: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    in_flight: Arc<InFlight>,
    shutdown_initiated: Arc<AtomicBool>,
    started: bool,
    secret_store: Arc<dyn SecretStore>,
    accounts: Arc<Mutex<HashMap<String, AccountItem>>>,
    cached_bodies: Arc<Mutex<HashMap<String, ParsedMessage>>>,
    drafts: Arc<Mutex<HashMap<String, DraftItem>>>,
    outbox: outbox_service::OutboxService,
    contacts: Arc<Mutex<HashMap<String, ContactItem>>>,
    rules: Arc<Mutex<HashMap<String, RuleItem>>>,
    oauth: Arc<oauth::OAuthRuntime>,
    folder_names: Arc<imap_folders::FolderNames>,
    /// Work offline (§6.4, §26.1): no network operation starts while set.
    offline: Arc<AtomicBool>,
    /// IMAP IDLE watchers, one per account (§6.2).
    idle: Arc<idle::IdleWatchers>,
    #[allow(dead_code)]
    config: CoreConfig,
}

impl EasyMailCore {
    pub fn new(config: CoreConfig) -> Self {
        let store = create_default_secret_store();
        let event_queue = Arc::new(EventQueue::new());
        // Without a database (unit tests) the queue lives in memory; the
        // application injects the encrypted store via `with_outbox_store`.
        let outbox = outbox_service::OutboxService::new(
            Arc::new(outbox_service::MemoryOutboxStore::default()),
            outbox_emitter(event_queue.clone()),
        );
        Self {
            runtime: None,
            event_queue,
            cancellation_tokens: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(InFlight::new()),
            shutdown_initiated: Arc::new(AtomicBool::new(false)),
            started: false,
            secret_store: store,
            accounts: Arc::new(Mutex::new(HashMap::new())),
            cached_bodies: Arc::new(Mutex::new(HashMap::new())),
            drafts: Arc::new(Mutex::new(HashMap::new())),
            outbox,
            contacts: Arc::new(Mutex::new(HashMap::new())),
            rules: Arc::new(Mutex::new(HashMap::new())),
            oauth: Arc::new(oauth::OAuthRuntime::default()),
            folder_names: Arc::new(imap_folders::FolderNames::default()),
            offline: Arc::new(AtomicBool::new(false)),
            idle: Arc::new(idle::IdleWatchers::default()),
            config,
        }
    }

    /// Write every backend event to this structured log (§16).
    pub fn set_logger(&self, logger: Arc<logging::Logger>) {
        *self.event_queue.logger.write().unwrap() = Some(logger);
    }

    pub fn with_secret_store(mut self, store: Arc<dyn SecretStore>) -> Self {
        self.secret_store = store;
        self
    }

    /// Durable storage for the outgoing queue (the encrypted database, §7.1).
    pub fn with_outbox_store(mut self, store: Arc<dyn outbox_service::OutboxStore>) -> Self {
        self.outbox = outbox_service::OutboxService::new(store, outbox_emitter(self.event_queue.clone()));
        self
    }

    /// Replace the OAuth runtime (tests inject a fake token endpoint / profiles).
    pub fn with_oauth_runtime(mut self, runtime: oauth::OAuthRuntime) -> Self {
        self.oauth = Arc::new(runtime);
        self
    }

    /// Account, remote mailbox and UID addressed by a local message id.
    fn account_and_mailbox(&self, message_id: &str) -> Result<(AccountItem, String, u32), CoreError> {
        resolve_message_target(&self.accounts, &self.folder_names, message_id)
    }

    /// IMAP/SMTP credential for an account (OAuth access token or password).
    fn mail_auth(&self, acct: &AccountItem) -> Option<MailAuth> {
        mail_auth_for(self.secret_store.as_ref(), &self.oauth, acct).ok()
    }

    /// Whether a credential for the account exists in the secret store.
    /// The secret itself never leaves the Rust core (§3.1, §5.2).
    pub fn has_account_credential(&self, account_id_or_email: &str) -> bool {
        self.get_account_password(account_id_or_email).is_some()
            || oauth::load_grant(self.secret_store.as_ref(), account_id_or_email.trim()).ok().flatten().is_some()
    }

    /// Retrieve the password for an account either by account id or lowercase email address.
    /// Crate-internal: secrets are never handed across the FFI boundary.
    pub(crate) fn get_account_password(&self, account_id_or_email: &str) -> Option<String> {
        let trimmed = account_id_or_email.trim();
        if trimmed.is_empty() {
            return None;
        }

        // Try direct key
        let key_by_id = account_credential_key(trimmed);
        if let Ok(Some(bytes)) = self.secret_store.retrieve(&key_by_id) {
            let s = String::from_utf8_lossy(&bytes).to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }

        // Try lowercase email key
        let lower = trimmed.to_ascii_lowercase();
        let key_by_email = account_credential_key(&lower);
        if let Ok(Some(bytes)) = self.secret_store.retrieve(&key_by_email) {
            let s = String::from_utf8_lossy(&bytes).to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }

        // Check if trimmed matches an account in memory
        if let Ok(guard) = self.accounts.lock() {
            for acct in guard.values() {
                if acct.id == trimmed || acct.email_address.eq_ignore_ascii_case(trimmed) {
                    let k1 = account_credential_key(&acct.id);
                    if let Ok(Some(b)) = self.secret_store.retrieve(&k1) {
                        return Some(String::from_utf8_lossy(&b).to_string());
                    }
                    let k2 = account_credential_key(&acct.email_address.to_ascii_lowercase());
                    if let Ok(Some(b)) = self.secret_store.retrieve(&k2) {
                        return Some(String::from_utf8_lossy(&b).to_string());
                    }
                }
            }
        }

        None
    }

    pub fn start(&mut self) -> CoreResult<()> {
        if self.started {
            return Ok(());
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "core.start_failed"))?;
        self.runtime = Some(runtime);
        self.started = true;
        Ok(())
    }

    /// Delete account by ID and clean up credentials and associated in-memory records.
    pub fn delete_account(&self, account_id: &str) -> CoreResult<()> {
        let trimmed = account_id.trim();
        if trimmed.is_empty() {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"));
        }

        let email_addr = {
            let mut map = self.accounts.lock().unwrap();
            map.remove(trimmed).map(|a| a.email_address)
        };

        let cred_key_id = account_credential_key(trimmed);
        let _ = self.secret_store.delete(&cred_key_id);
        // Delete locally stored OAuth tokens; remote consent is not revoked (§27.6).
        self.oauth.forget_account(self.secret_store.as_ref(), trimmed);

        if let Some(email) = email_addr {
            let cred_key_email = account_credential_key(&email.to_ascii_lowercase());
            let _ = self.secret_store.delete(&cred_key_email);
        }

        let evt = EventEnvelope::new("account.deleted", None)
            .with_payload(serde_json::json!({ "id": trimmed, "status": "deleted" }));
        self.event_queue.push(evt);

        Ok(())
    }

    /// Alias for delete_account.
    pub fn remove_account(&self, account_id: &str) -> CoreResult<()> {
        self.idle.stop(account_id);
        self.delete_account(account_id)
    }

    /// Watch the account's inbox with IMAP IDLE (§6.2): `mailbox.changed`
    /// when the server reports a change. Returns false when a watcher already
    /// runs. Offline: an error, nothing starts.
    pub fn start_idle(&self, account_id: &str) -> CoreResult<bool> {
        // POP3 has no IDLE: its mail comes with the periodic sync.
        if self.accounts.lock().unwrap().get(account_id).is_some_and(AccountItem::is_pop3) {
            return Ok(false);
        }
        self.start_watcher(account_id, false, idle::NOOP_EVERY)
    }

    /// The `NOOP` fallback of servers without IDLE, with a short interval
    /// (tests against a server that offers IDLE).
    #[cfg(feature = "integration-tests")]
    pub fn start_idle_noop_for_tests(&self, account_id: &str, every: Duration) -> CoreResult<bool> {
        self.start_watcher(account_id, true, every)
    }

    fn start_watcher(&self, account_id: &str, force_noop: bool, noop_every: Duration) -> CoreResult<bool> {
        self.ensure_online()?;
        self.account(account_id)?;
        Ok(idle::start(idle::WatcherContext {
            force_noop,
            noop_every,
            account_id: account_id.to_string(),
            accounts: self.accounts.clone(),
            secrets: self.secret_store.clone(),
            oauth: self.oauth.clone(),
            offline: self.offline.clone(),
            queue: self.event_queue.clone(),
            watchers: self.idle.clone(),
        }))
    }

    pub fn stop_idle(&self, account_id: &str) {
        self.idle.stop(account_id);
    }

    pub fn stop_all_idle(&self) {
        self.idle.stop_all();
    }

    /// Accounts whose inbox is watched now.
    pub fn idle_accounts(&self) -> Vec<String> {
        self.idle.running_accounts()
    }

    pub fn get_or_fetch_message_body(&self, message_id_or_uid: &str) -> Result<String, CoreError> {
        let cached = self.cached_bodies.lock().unwrap().get(message_id_or_uid.trim()).map(|p| p.text_body.clone());
        if let Some(text) = cached.filter(|t| !t.trim().is_empty()) {
            return Ok(text);
        }
        self.ensure_online()?;
        let msg_id = message_id_or_uid.trim();

        {
            let cache = self.cached_bodies.lock().unwrap();
            if let Some(parsed) = cache.get(msg_id) {
                let trimmed = parsed.text_body.trim();
                let is_corrupt = trimmed.contains('\u{FFFD}')
                    || trimmed.contains("=?")
                    || trimmed.contains("This is a multi-part message in MIME format")
                    || (trimmed.starts_with("Content-Type:") && trimmed.contains("boundary="));
                if !trimmed.is_empty() && !is_corrupt {
                    return Ok(parsed.text_body.clone());
                }
            }
        }

        let parsed_uid = if let Some(last_colon) = msg_id.rfind(':') {
            msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
        } else {
            msg_id.parse::<u32>().unwrap_or(0)
        };

        if parsed_uid == 0 {
            return Ok("Obsah zprávy není k dispozici (neplatný identifikátor UID).".to_string());
        }

        let (acct_item, mailbox, _uid) = self.account_and_mailbox(msg_id)?;
        let acct = &acct_item;
        let password = self.mail_auth(acct).ok_or_else(|| {
            CoreError::new_code(
                ErrorCode::AuthRequired,
                "Chyba při načítání textu zprávy: v úložišti hesel nebylo nalezeno heslo k účtu.",
            )
        })?;

        let raw_body = fetch_body_for_account(acct, &password, &self.folder_names, &mailbox, parsed_uid, None)?;

        let parsed = parse_raw_mime(&raw_body);
        let text = if !parsed.text_body.trim().is_empty() { parsed.text_body.clone() } else { raw_body.clone() };

        self.cached_bodies.lock().unwrap().insert(msg_id.to_string(), parsed);

        Ok(text)
    }

    pub fn ensure_message_parsed(&self, message_id_or_uid: &str) -> Result<ParsedMessage, CoreError> {
        if let Some(parsed) = self.cached_bodies.lock().unwrap().get(message_id_or_uid.trim()) {
            return Ok(parsed.clone());
        }
        self.ensure_online()?;
        let msg_id = message_id_or_uid.trim();
        {
            let cache = self.cached_bodies.lock().unwrap();
            if let Some(parsed) = cache.get(msg_id) {
                return Ok(parsed.clone());
            }
        }

        let parsed_uid = if let Some(last_colon) = msg_id.rfind(':') {
            msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
        } else {
            msg_id.parse::<u32>().unwrap_or(0)
        };

        if parsed_uid == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "attachment.invalid_uid"));
        }

        let (acct_item, mailbox, _uid) = self.account_and_mailbox(msg_id)?;
        let acct = &acct_item;
        let password = self
            .mail_auth(acct)
            .ok_or_else(|| CoreError::new_code(ErrorCode::AuthRequired, "attachment.no_password"))?;

        let raw_body = fetch_body_for_account(acct, &password, &self.folder_names, &mailbox, parsed_uid, None)?;

        let parsed = parse_raw_mime(&raw_body);
        self.cached_bodies.lock().unwrap().insert(msg_id.to_string(), parsed.clone());

        Ok(parsed)
    }

    pub fn list_message_attachments(&self, message_id_or_uid: &str) -> Result<Vec<serde_json::Value>, CoreError> {
        let parsed = self.ensure_message_parsed(message_id_or_uid)?;
        let mut list = Vec::new();
        for (idx, att) in parsed.attachments.iter().enumerate() {
            let sanitized_name = sanitize_attachment_filename(&att.filename);
            list.push(serde_json::json!({
                "index": idx,
                "filename": sanitized_name,
                "content_type": att.content_type,
                "size": att.size,
                "is_inline": att.is_inline,
            }));
        }
        Ok(list)
    }

    pub fn save_message_attachment(
        &self,
        message_id_or_uid: &str,
        attachment_index: usize,
        target_path: &Path,
    ) -> Result<bool, CoreError> {
        let parsed = self.ensure_message_parsed(message_id_or_uid)?;
        let att = parsed
            .attachments
            .get(attachment_index)
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "attachment.not_found"))?;

        let safe_name = sanitize_attachment_filename(&att.filename);
        let final_path = if target_path.is_dir() {
            target_path.join(safe_name)
        } else {
            let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
            let filename = target_path.file_name().and_then(|n| n.to_str()).unwrap_or(&safe_name);
            validate_safe_save_path(parent, filename)?
        };

        std::fs::write(&final_path, &att.data)
            .map_err(|e| CoreError::new_code(ErrorCode::StorageCorrupt, &e.to_string()))?;

        Ok(true)
    }

    /// Queue a composed message for sending (§7.1, §7.2).
    ///
    /// Builds the exact RFC 5322 bytes once, stores them as `QUEUED` in the
    /// durable outbox and schedules the send after the undo-send delay. Returns
    /// only after the message is stored; any error leaves nothing queued.
    /// Attachment files are read now, so a file changed or deleted later can
    /// never alter what is sent; an unreadable file is an error, not an empty
    /// attachment.
    pub fn enqueue_outbox(&self, params: &serde_json::Value, request_id: Option<String>) -> CoreResult<OutboxItem> {
        let text = |k: &str| params.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let opt_text = |k: &str| params.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
        let list = |k: &str| -> Vec<String> {
            params
                .get(k)
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(str::to_string).collect())
                .unwrap_or_default()
        };

        let account_id = text("account_id");
        let acct = self
            .accounts
            .lock()
            .unwrap()
            .get(&account_id)
            .cloned()
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"))?;

        let (to, cc, bcc) = (list("to"), list("cc"), list("bcc"));
        let all_recipients: Vec<String> = to.iter().chain(&cc).chain(&bcc).cloned().collect();
        let envelope_recipients = split_and_extract_email_addresses(&all_recipients);
        if envelope_recipients.is_empty() {
            return Err(CoreError::new_code(ErrorCode::SmtpRejected, "smtp.no_recipients"));
        }

        // An attachment the user added is never dropped silently: malformed
        // descriptors and unreadable files are errors.
        let mut attachments: Vec<DraftAttachment> = match params.get("attachments") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|_| CoreError::new_code(ErrorCode::AttachmentBlocked, "attachment.invalid"))?,
        };
        for att in &mut attachments {
            let data = match att.data_base64.as_deref() {
                Some(b64) => decode_base64_safely(b64),
                None => {
                    let path = att
                        .file_path
                        .as_deref()
                        .ok_or_else(|| CoreError::new_code(ErrorCode::AttachmentBlocked, "attachment.missing_file"))?;
                    std::fs::read(path)
                        .map_err(|_| CoreError::new_code(ErrorCode::AttachmentBlocked, "attachment.read_failed"))?
                }
            };
            // Re-encode with 76-character lines (RFC 2045); callers may pass one long line.
            att.size = data.len();
            att.data_base64 = Some(encode_base64_mime(&data));
        }

        let subject = text("subject");
        // Sender name in the From header only; the SMTP envelope uses the address.
        let from_header = outbox::format_from_header(&acct.display_name, &acct.email_address);
        let bytes = build_outgoing_mime_message(
            &from_header,
            &to,
            &cc,
            &subject,
            &text("body"),
            opt_text("in_reply_to"),
            opt_text("references"),
            &attachments,
            None,
        );
        let delay = params
            .get("send_delay_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_SEND_DELAY_SECONDS as u64)
            .min(outbox_service::MAX_SEND_DELAY_SECONDS as u64) as u32;

        let mut item =
            OutboxItem::new(acct.id.clone(), acct.email_address.clone(), envelope_recipients, subject, bytes, delay);
        item.draft_id = opt_text("draft_id").map(str::to_string);
        let item = self.outbox.enqueue(item, request_id)?;
        self.schedule_send(item.id.clone(), Duration::from_secs(delay as u64));
        Ok(item)
    }

    /// Synchronous outbox commands (see `execute`).
    fn execute_outbox_command(&self, command: &CommandDto, request_id: &str) -> CoreResult<()> {
        let params = &command.params;
        let id = params.get("outbox_id").and_then(|v| v.as_str()).unwrap_or("");
        let rid = Some(request_id.to_string());
        match command.command_type.as_str() {
            "outbox.enqueue" => self.enqueue_outbox(params, rid).map(|_| ()),
            "outbox.cancel_send" => self.outbox.cancel(id, rid).map(|_| ()),
            "outbox.retry" => {
                let confirmed = params.get("confirm_possible_duplicate").and_then(|v| v.as_bool()).unwrap_or(false);
                self.outbox.requeue_by_user(id, confirmed, rid)?;
                self.schedule_send(id.to_string(), Duration::ZERO);
                Ok(())
            }
            "outbox.discard" => self.outbox.discard(id, rid),
            "outbox.send_pending" => {
                // Ctrl+M: send what is due now; messages still inside their
                // undo-send window keep it.
                let now = chrono::Utc::now();
                let due: Vec<String> = self
                    .outbox
                    .list(None)
                    .into_iter()
                    .filter(|i| match i.state {
                        OutboxState::FailedRetryable => true,
                        OutboxState::Queued => chrono::DateTime::parse_from_rfc3339(&i.created_at)
                            .map(|c| c + chrono::Duration::seconds(i.send_delay_seconds as i64) <= now)
                            .unwrap_or(true),
                        _ => false,
                    })
                    .map(|i| i.id)
                    .collect();
                for id in &due {
                    self.schedule_send(id.clone(), Duration::ZERO);
                }
                self.event_queue.push(
                    EventEnvelope::new("outbox.send_pending", rid)
                        .with_payload(serde_json::json!({ "count": due.len() })),
                );
                Ok(())
            }
            _ => Err(CoreError::new_code(ErrorCode::InternalError, "command.unknown")),
        }
    }

    /// Run the send of one queued message after `initial_delay`, then any
    /// automatic retries the outbox allows. Safe to call twice for the same
    /// message: only one attempt can move it to `SENDING`.
    fn schedule_send(&self, id: String, initial_delay: Duration) {
        let Some(runtime) = self.runtime.as_ref() else {
            return; // not started: the message stays queued on disk
        };
        let outbox = self.outbox.clone();
        let accounts = self.accounts.clone();
        let secrets = self.secret_store.clone();
        let oauth_rt = self.oauth.clone();
        let offline = self.offline.clone();
        runtime.spawn(async move {
            let mut delay = initial_delay;
            loop {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if offline.load(Ordering::SeqCst) {
                    break; // stays QUEUED; sent when going online (set_offline)
                }
                let (svc, id_c, acc, sec, oa) =
                    (outbox.clone(), id.clone(), accounts.clone(), secrets.clone(), oauth_rt.clone());
                let outcome = tokio::task::spawn_blocking(move || {
                    svc.attempt(&id_c, |item| deliver_outbox_item(&acc, sec.as_ref(), &oa, item))
                })
                .await;
                match outcome {
                    Ok(outbox_service::AttemptOutcome::RetryAfter(d)) => delay = d,
                    _ => break,
                }
            }
        });
    }

    /// Load the stored outbox after start (§18.2, §29 step 10). Interrupted
    /// sends become `DELIVERY_UNKNOWN`; queued messages get their undo-send
    /// window again (at least a few seconds, so persisted accounts are
    /// registered first); safe retries keep their schedule. Returns the number
    /// of messages scheduled.
    pub fn restore_outbox(&self) -> CoreResult<usize> {
        let ids = self.outbox.restore()?;
        let now = chrono::Utc::now();
        for id in &ids {
            let Some(item) = self.outbox.get(id) else { continue };
            let wait = match item.state {
                OutboxState::FailedRetryable => item
                    .next_retry_at
                    .as_deref()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .and_then(|t| (t.with_timezone(&chrono::Utc) - now).to_std().ok())
                    .unwrap_or(Duration::ZERO),
                _ => Duration::from_secs(item.send_delay_seconds as u64),
            };
            self.schedule_send(id.clone(), wait.max(RESTORE_MIN_DELAY));
        }
        Ok(ids.len())
    }

    pub fn execute(&self, command: CommandDto) -> CoreResult<String> {
        if self.shutdown_initiated.load(Ordering::SeqCst) {
            return Err(CoreError::new_code(ErrorCode::InternalError, "core.shutdown_in_progress"));
        }
        let runtime =
            self.runtime.as_ref().ok_or_else(|| CoreError::new_code(ErrorCode::InternalError, "core.not_started"))?;

        let request_id = Uuid::new_v4().to_string();

        // Outbox commands change durable state: they complete (or fail) before
        // `execute` returns, so the caller never reports an unsaved success.
        let needs_network =
            matches!(command.command_type.as_str(), "sync.all" | "sync.account" | "sync.folder" | "account.test")
                || (command.command_type == "account.create"
                    && !command.params.get("register_only").and_then(|v| v.as_bool()).unwrap_or(false));
        if needs_network && self.is_offline() {
            return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "app.offline"));
        }

        if command.command_type.starts_with("outbox.") {
            self.execute_outbox_command(&command, &request_id)?;
            return Ok(request_id);
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancellation_tokens.lock().unwrap().insert(request_id.clone(), cancel_flag.clone());

        let event_queue = self.event_queue.clone();
        let in_flight = self.in_flight.clone();
        let handle = runtime.handle().clone();
        let command_type = command.command_type.clone();
        let params = command.params.clone();
        let secret_store = self.secret_store.clone();
        let accounts_map = self.accounts.clone();
        let cached_bodies = self.cached_bodies.clone();
        let drafts_map = self.drafts.clone();
        let contacts_map = self.contacts.clone();
        let rules_map = self.rules.clone();
        let oauth_rt = self.oauth.clone();
        let folder_names = self.folder_names.clone();

        self.in_flight.increment();
        let request_id_task = request_id.clone();

        handle.spawn(async move {
            let _guard = InFlightGuard(in_flight);

            if let Some(delay_ms) = params.get("delay_ms").and_then(|v| v.as_u64()) {
                let start = Instant::now();
                let duration = Duration::from_millis(delay_ms);
                while Instant::now() - start < duration {
                    if cancel_flag.load(Ordering::SeqCst) {
                        let evt = EventEnvelope::new("command.cancelled", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({
                                "code": ErrorCode::Cancelled.as_str(),
                                "request_id": request_id_task.clone(),
                            }));
                        event_queue.push(evt);
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }

            if cancel_flag.load(Ordering::SeqCst) {
                let evt = EventEnvelope::new("command.cancelled", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({
                        "code": ErrorCode::Cancelled.as_str(),
                        "request_id": request_id_task.clone(),
                    }));
                event_queue.push(evt);
                return;
            }

            if command_type == "oauth.start" || command_type == "oauth.confirm_identity" {
                // Blocking: loopback listener + HTTPS token endpoint (§8, §27.2).
                let eq = event_queue.clone();
                let rid = request_id_task.clone();
                let store = secret_store.clone();
                let rt = oauth_rt.clone();
                let cf = cancel_flag.clone();
                let p = params.clone();
                let is_start = command_type == "oauth.start";
                let _ = tokio::task::spawn_blocking(move || {
                    let emit = |event_type: &str, payload: serde_json::Value| {
                        eq.push(EventEnvelope::new(event_type, Some(rid.clone())).with_payload(payload));
                    };
                    if is_start {
                        rt.start(store.as_ref(), &rid, &p, &cf, &emit);
                    } else {
                        rt.confirm_identity(store.as_ref(), &p, &emit);
                    }
                })
                .await;
                return;
            }

            if command_type == "vcf.import" {
                let vcf_content = params.get("content").and_then(|v| v.as_str()).unwrap_or("");
                let imported = parse_vcf_contacts(vcf_content);
                let count = imported.len();
                {
                    let mut map = contacts_map.lock().unwrap();
                    for c in &imported {
                        map.insert(c.id.clone(), c.clone());
                    }
                }
                let evt = EventEnvelope::new("vcf.imported", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({
                        "imported_count": count,
                        "contacts": imported
                    }));
                event_queue.push(evt);
                return;
            }

            if command_type == "mbox.import" {
                let content = params.get("content").and_then(|v| v.as_str()).unwrap_or("");
                let msgs = parse_mbox_messages(content);
                let count = msgs.len();
                let evt = EventEnvelope::new("mbox.imported", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({
                        "imported_count": count
                    }));
                event_queue.push(evt);
                return;
            }

            if command_type == "contact.create" || command_type == "contact.update" {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let email = params.get("email_address").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let name = params.get("display_name").or_else(|| params.get("name")).and_then(|v| v.as_str()).unwrap_or(&email).to_string();
                let source = params.get("source").and_then(|v| v.as_str()).unwrap_or("manual").to_string();
                let is_fav = params.get("is_favorite").and_then(|v| v.as_bool()).unwrap_or(false);
                let notes = params.get("user_notes").or_else(|| params.get("notes")).and_then(|v| v.as_str()).unwrap_or("").to_string();

                let contact = ContactItem {
                    id: id.clone(),
                    email_address: email,
                    display_name: name,
                    source,
                    is_favorite: is_fav,
                    user_notes: notes,
                };
                contacts_map.lock().unwrap().insert(id.clone(), contact.clone());
                let evt = EventEnvelope::new(if command_type == "contact.create" { "contact.created" } else { "contact.updated" }, Some(request_id_task.clone()))
                    .with_payload(serde_json::to_value(&contact).unwrap_or(serde_json::json!({})));
                event_queue.push(evt);
                return;
            }

            if command_type == "contact.delete" {
                let id = params.get("id").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("");
                contacts_map.lock().unwrap().remove(id);
                let evt = EventEnvelope::new("contact.deleted", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "id": id }));
                event_queue.push(evt);
                return;
            }

            if command_type == "rule.create" {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let conditions = params.get("conditions").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let actions = params.get("actions").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let execution_order = params.get("execution_order").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                let is_enabled = params.get("is_enabled").and_then(|v| v.as_bool()).unwrap_or(true);

                let rule = RuleItem {
                    id: id.clone(),
                    conditions,
                    actions,
                    execution_order,
                    is_enabled,
                };
                rules_map.lock().unwrap().insert(id.clone(), rule.clone());
                let evt = EventEnvelope::new("rule.created", Some(request_id_task.clone()))
                    .with_payload(serde_json::to_value(&rule).unwrap_or(serde_json::json!({})));
                event_queue.push(evt);
                return;
            }

            if command_type == "rule.delete" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                rules_map.lock().unwrap().remove(id);
                let evt = EventEnvelope::new("rule.deleted", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "id": id }));
                event_queue.push(evt);
                return;
            }

            if command_type == "composer.save_draft" {
                let draft_id = params
                    .get("draft_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let account_id = params
                    .get("account_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let to: Vec<String> = params
                    .get("to")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(|s| s.to_string()).collect())
                    .unwrap_or_default();
                let cc: Vec<String> = params
                    .get("cc")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(|s| s.to_string()).collect())
                    .unwrap_or_default();
                let bcc: Vec<String> = params
                    .get("bcc")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(|s| s.to_string()).collect())
                    .unwrap_or_default();
                let subject = params.get("subject").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let body = params.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let in_reply_to = params.get("in_reply_to").and_then(|v| v.as_str()).map(|s| s.to_string());
                let references = params.get("references").and_then(|v| v.as_str()).map(|s| s.to_string());

                let attachments: Vec<DraftAttachment> = params
                    .get("attachments")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();

                let mut drafts = drafts_map.lock().unwrap();
                let revision = if let Some(existing) = drafts.get(&draft_id) {
                    existing.revision + 1
                } else {
                    1
                };

                let now = chrono::Utc::now().to_rfc3339();
                let draft_item = DraftItem {
                    id: draft_id.clone(),
                    account_id: account_id.clone(),
                    revision,
                    to,
                    cc,
                    bcc,
                    subject,
                    body,
                    attachments,
                    in_reply_to,
                    references,
                    autosave_at: now.clone(),
                    updated_at: now,
                };
                drafts.insert(draft_id.clone(), draft_item.clone());

                let payload = serde_json::json!({
                    "draft_id": draft_id,
                    "account_id": account_id,
                    "revision": revision,
                    "autosaved": true
                });
                let evt = EventEnvelope::new("draft.saved", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            if command_type == "composer.delete_draft" {
                let draft_id = params.get("draft_id").and_then(|v| v.as_str()).unwrap_or("");
                drafts_map.lock().unwrap().remove(draft_id);
                let evt = EventEnvelope::new("draft.deleted", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "draft_id": draft_id }));
                event_queue.push(evt);
                return;
            }

            if command_type == "composer.prepare_reply" {
                let account_id = params.get("account_id").and_then(|v| v.as_str()).unwrap_or("");
                let my_address = params.get("my_address").and_then(|v| v.as_str()).unwrap_or("");
                let sender = params.get("original_sender").and_then(|v| v.as_str()).unwrap_or("");
                let subject = params.get("original_subject").and_then(|v| v.as_str()).unwrap_or("");
                let date = params.get("original_date").and_then(|v| v.as_str()).unwrap_or("");
                let body = params.get("original_body").and_then(|v| v.as_str()).unwrap_or("");
                let msg_id = params.get("original_message_id").and_then(|v| v.as_str());
                let refs = params.get("original_references").and_then(|v| v.as_str());
                let is_reply_all = params.get("is_reply_all").and_then(|v| v.as_bool()).unwrap_or(false);

                let draft = if is_reply_all {
                    let to: Vec<String> = params
                        .get("original_to")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(|s| s.to_string()).collect())
                        .unwrap_or_default();
                    let cc: Vec<String> = params
                        .get("original_cc")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(|s| s.to_string()).collect())
                        .unwrap_or_default();

                    prepare_reply_all(account_id, my_address, sender, &to, &cc, subject, date, body, msg_id, refs)
                } else {
                    prepare_reply(account_id, sender, subject, date, body, msg_id, refs)
                };

                let draft_id = draft.id.clone();
                drafts_map.lock().unwrap().insert(draft_id.clone(), draft.clone());

                let payload = serde_json::to_value(&draft).unwrap_or(serde_json::json!({}));
                let evt = EventEnvelope::new("draft.prepared", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            if command_type == "attachment.save_to_disk" {
                let target_dir = params.get("target_directory").and_then(|v| v.as_str()).unwrap_or("");
                let filename = params.get("filename").and_then(|v| v.as_str()).unwrap_or("priloha.dat");
                let b64_data = params.get("data_base64").and_then(|v| v.as_str()).unwrap_or("");

                match validate_safe_save_path(Path::new(target_dir), filename) {
                    Ok(dest_path) => {
                        let decoded = decode_base64_safely(b64_data);
                        match std::fs::write(&dest_path, &decoded) {
                            Ok(_) => {
                                let payload = serde_json::json!({
                                    "status": "saved",
                                    "saved_path": dest_path.to_string_lossy(),
                                    "bytes_written": decoded.len()
                                });
                                let evt = EventEnvelope::new("attachment.saved", Some(request_id_task.clone()))
                                    .with_payload(payload);
                                event_queue.push(evt);
                            }
                            Err(e) => {
                                let payload = serde_json::json!({
                                    "code": "STORAGE_CORRUPT",
                                    "error": e.to_string()
                                });
                                let evt = EventEnvelope::new("attachment.save_failed", Some(request_id_task.clone()))
                                    .with_payload(payload);
                                event_queue.push(evt);
                            }
                        }
                    }
                    Err(e) => {
                        let payload = serde_json::json!({
                            "code": e.code,
                            "message_key": e.message_key
                        });
                        let evt = EventEnvelope::new("attachment.save_failed", Some(request_id_task.clone()))
                            .with_payload(payload);
                        event_queue.push(evt);
                    }
                }
                return;
            }

            if command_type == "message.get_body" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let account_id = params.get("account_id").and_then(|v| v.as_str()).unwrap_or("");
                let mut uid = params.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;

                if uid == 0 {
                    if let Some(last_colon) = msg_id.rfind(':') {
                        uid = msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0);
                    } else {
                        uid = msg_id.parse::<u32>().unwrap_or(0);
                    }
                }

                {
                    let cache = cached_bodies.lock().unwrap();
                    if let Some(parsed) = cache.get(msg_id)
                        && !parsed.text_body.trim().is_empty() {
                            let payload = serde_json::json!({
                                "message_id": msg_id,
                                "account_id": account_id,
                                "text_body": parsed.text_body,
                                "html_body_sanitized": parsed.html_body_sanitized,
                                "attachments": parsed.attachments,
                                "has_remote_images": parsed.has_remote_images,
                                "is_cached": true,
                            });
                            let evt = EventEnvelope::new("message.body_loaded", Some(request_id_task.clone()))
                                .with_account_id(account_id)
                                .with_payload(payload);
                            event_queue.push(evt);
                            return;
                        }
                }

                let msg_ref = imap_folders::parse_message_ref(msg_id);
                let acct_opt = if !account_id.is_empty() {
                    accounts_map.lock().unwrap().get(account_id).cloned()
                } else {
                    account_for_message(&accounts_map, &msg_ref)
                };
                // Explicit folder from the message list, else the folder named by the id.
                let folder: String = match params.get("folder").and_then(|v| v.as_str()).filter(|f| !f.is_empty()) {
                    Some(f) => f.to_string(),
                    None => acct_opt
                        .as_ref()
                        .and_then(|a| folder_names.mailbox_for(&a.id, &msg_ref))
                        .unwrap_or_default(),
                };
                if folder.is_empty() {
                    let evt = EventEnvelope::new("message.body_failed", Some(request_id_task.clone()))
                        .with_payload(serde_json::json!({
                            "message_id": msg_id,
                            "code": "MESSAGE_NOT_FOUND",
                            "message_key": "folder.unknown_mailbox",
                        }));
                    event_queue.push(evt);
                    return;
                }

                if let Some(acct) = acct_opt {
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    // Only the account's own provider is trusted for SPF / DKIM / DMARC (§9.3).
                    let trusted = auth_results::trusted_authserv_domains(&acct.imap_host, &acct.email_address);
                    if let Ok(pwd) = pwd_opt {
                        let folder_str = folder.to_string();
                        let names_c = folder_names.clone();
                        let uidl_hint =
                            params.get("pop3_uidl").and_then(|v| v.as_str()).unwrap_or("").to_string();

                        let res = tokio::task::spawn_blocking(move || {
                            fetch_body_for_account(&acct, &pwd, &names_c, &folder_str, uid, Some(&uidl_hint))
                        })
                        .await;

                        match res {
                            Ok(Ok(raw_mime_str)) => {
                                let parsed = parse_raw_mime(&raw_mime_str);
                                let authentication = auth_results::summarize(raw_mime_str.as_bytes(), &trusted);
                                cached_bodies
                                    .lock()
                                    .unwrap()
                                    .insert(msg_id.to_string(), parsed.clone());

                                let payload = serde_json::json!({
                                    "message_id": msg_id,
                                    "account_id": account_id,
                                    "text_body": parsed.text_body,
                                    "html_body_sanitized": parsed.html_body_sanitized,
                                    "attachments": parsed.attachments,
                                    "has_remote_images": parsed.has_remote_images,
                                    "authentication": authentication,
                                    "is_cached": false,
                                });
                                let evt = EventEnvelope::new("message.body_loaded", Some(request_id_task.clone()))
                                    .with_account_id(account_id)
                                    .with_payload(payload);
                                event_queue.push(evt);
                                return;
                            }
                            Ok(Err(e)) => {
                                let payload = serde_json::json!({
                                    "code": e.code,
                                    "message_id": msg_id,
                                    "error": format!("Chyba při stahování ze serveru: {}", e.message_key)
                                });
                                let evt = EventEnvelope::new("message.body_failed", Some(request_id_task.clone()))
                                    .with_payload(payload);
                                event_queue.push(evt);
                                return;
                            }
                            Err(_) => {
                                let payload = serde_json::json!({
                                    "code": "INTERNAL_ERROR",
                                    "message_id": msg_id,
                                    "error": "Interní chyba při provádění úlohy stažení zprávy."
                                });
                                let evt = EventEnvelope::new("message.body_failed", Some(request_id_task.clone()))
                                    .with_payload(payload);
                                event_queue.push(evt);
                                return;
                            }
                        }
                    }
                }

                let evt = EventEnvelope::new("message.body_failed", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({
                        "code": "MESSAGE_NOT_FOUND",
                        "message_id": msg_id,
                        "error": "Nebyl nalezen platný účet nebo heslo pro stažení těla zprávy."
                    }));
                event_queue.push(evt);
                return;
            }

            if command_type == "message.mark_read" || command_type == "message.set_read" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let is_read = params.get("is_read").and_then(|v| v.as_bool()).unwrap_or(true);

                // The id names the account and folder (`acc:…:SENT:uid`).
                let target = resolve_message_target(&accounts_map, &folder_names, msg_id);
                if let Err(err) = &target {
                    event_queue.push(remote_failed_event(msg_id, err, &request_id_task));
                }

                if let Ok((acct, mailbox, parsed_uid)) = target {
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = pwd_opt
                        && parsed_uid > 0
                        && !acct.is_pop3() {
                            let _ = tokio::task::spawn_blocking(move || {
                                update_imap_message_flag(
                                    &acct.imap_host,
                                    acct.imap_port,
                                    acct.imap_security(),
                                    acct.login_name(),
                                    &pwd,
                                    &mailbox,
                                    parsed_uid,
                                    "\\Seen",
                                    is_read,
                                )
                            }).await;
                        }
                }

                let payload = serde_json::json!({
                    "message_id": msg_id,
                    "is_read": is_read,
                    "flag": "\\Seen",
                });
                let evt = EventEnvelope::new("message.flags_changed", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            if command_type == "message.set_flagged" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let is_flagged = params.get("is_flagged").and_then(|v| v.as_bool()).unwrap_or(true);

                // The id names the account and folder (`acc:…:SENT:uid`).
                let target = resolve_message_target(&accounts_map, &folder_names, msg_id);
                if let Err(err) = &target {
                    event_queue.push(remote_failed_event(msg_id, err, &request_id_task));
                }

                if let Ok((acct, mailbox, parsed_uid)) = target {
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = pwd_opt
                        && parsed_uid > 0
                        && !acct.is_pop3() {
                            let _ = tokio::task::spawn_blocking(move || {
                                update_imap_message_flag(
                                    &acct.imap_host,
                                    acct.imap_port,
                                    acct.imap_security(),
                                    acct.login_name(),
                                    &pwd,
                                    &mailbox,
                                    parsed_uid,
                                    "\\Flagged",
                                    is_flagged,
                                )
                            }).await;
                        }
                }

                let payload = serde_json::json!({
                    "message_id": msg_id,
                    "is_flagged": is_flagged,
                    "flag": "\\Flagged",
                });
                let evt = EventEnvelope::new("message.flags_changed", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            if command_type == "sync.account" || command_type == "sync.all" || command_type == "sync.folder" {
                let evt_prog = EventEnvelope::new("folder.sync_progress", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "phase": "connecting" }));
                event_queue.push(evt_prog);

                let only_account = params
                    .get("account_id")
                    .and_then(|v| v.as_str())
                    .filter(|_| command_type == "sync.account" || command_type == "sync.folder")
                    .map(str::to_string);
                // sync.folder: only the folder the user opened (§6.1 on demand).
                let only_folder: Option<String> = params
                    .get("folder")
                    .and_then(|v| v.as_str())
                    .filter(|f| command_type == "sync.folder" && !f.is_empty())
                    .map(str::to_string);
                let accounts: Vec<AccountItem> = accounts_map
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|a| only_account.as_deref().is_none_or(|id| a.id == id))
                    .cloned()
                    .collect();


                for acct in accounts {
                    let password_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = password_opt {
                        let cancel_flag_c = cancel_flag.clone();
                        let acct_c = acct.clone();
                        let eq_c = event_queue.clone();
                        let req_id_c = request_id_task.clone();
                        let acct_id_c = acct.id.clone();
                        // Locally stored UIDs per folder for this account only (§4.2).
                        let known_c = imap_folders::parse_known(&params, &acct.id);
                        let opts_c = SyncOptions::from_params(&params, &acct.id, only_folder.clone());
                        let (flags_q, flags_req, flags_acct) =
                            (event_queue.clone(), request_id_task.clone(), acct.id.clone());

                        let names_c = folder_names.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            sync_incoming_progressive(
                                &acct_c,
                                &pwd,
                                Some(&known_c),
                                &cancel_flag_c,
                                &opts_c,
                                &names_c,
                                |folders, batch_headers, remaining, has_more| {
                                    let payload = serde_json::json!({
                                        "account_id": acct_id_c,
                                        "folders": folders,
                                        "messages": batch_headers,
                                        "remaining_count": remaining,
                                        "has_more": has_more,
                                    });
                                    let evt = EventEnvelope::new("folder.synced", Some(req_id_c.clone()))
                                        .with_account_id(acct_id_c.clone())
                                        .with_payload(payload);
                                    eq_c.push(evt);
                                    Ok(())
                                },
                                &mut |state| push_flag_state(&flags_q, &flags_req, &flags_acct, state),
                            )
                        })
                        .await;

                        if let Ok(Ok(result)) = &res {
                            remember_folder_names(&folder_names, &acct.id, &result.folders);
                            // The full folder list, also when no folder had new mail,
                            // so folders created on the server appear (§10.2).
                            event_queue.push(
                                EventEnvelope::new("folders.discovered", Some(request_id_task.clone()))
                                    .with_account_id(acct.id.clone())
                                    .with_payload(serde_json::json!({ "account_id": acct.id, "folders": result.folders,
                                                                      "complete": result.folders_complete,
                                                                      "renamed": result.renamed.iter()
                                                                          .map(|(f, t)| serde_json::json!({ "from": f, "to": t }))
                                                                          .collect::<Vec<_>>() })),
                            );
                            // POP3 has no Sent folder on the server; nothing to report.
                            if !acct.is_pop3()
                                && let Some(evt) = sent_folder_report(&acct.id, &result.folders, &request_id_task)
                            {
                                event_queue.push(evt);
                            }
                        }
                        match res {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => {
                                if acct.auth_method == "oauth2" && err.code == ErrorCode::TokenExpired.as_str() {
                                    // The server rejected the token: sign in again (§27.6).
                                    event_queue.push(reauth_required_event(&acct, &err, &request_id_task));
                                }
                                let err_payload = serde_json::json!({
                                    "code": err.code,
                                    "message_key": err.message_key,
                                    "account_id": acct.id
                                });
                                let evt = EventEnvelope::new("folder.sync_failed", Some(request_id_task.clone()))
                                    .with_account_id(acct.id.clone())
                                    .with_payload(err_payload);
                                event_queue.push(evt);
                            }
                            Err(_) => {
                                let evt = EventEnvelope::new("folder.sync_failed", Some(request_id_task.clone()))
                                    .with_account_id(acct.id.clone())
                                    .with_payload(serde_json::json!({ "code": "INTERNAL_ERROR" }));
                                event_queue.push(evt);
                            }
                        }
                    } else if let Err(err) = password_opt
                        && acct.auth_method == "oauth2" {
                            // Refresh failed (revoked/expired consent, missing grant): never
                            // skip silently and never try a password instead (§27.6).
                            event_queue.push(reauth_required_event(&acct, &err, &request_id_task));
                        }
                }

                let evt_done = EventEnvelope::new("sync.completed", Some(request_id_task.clone()));
                event_queue.push(evt_done);
                return;
            }

            if command_type == "account.create" {
                let email = params
                    .get("email_address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let email_lower = email.to_ascii_lowercase();

                // Check if account already exists by lowercase email to deduplicate
                let existing_id = {
                    let map = accounts_map.lock().unwrap();
                    map.values()
                        .find(|a| a.email_address.to_ascii_lowercase() == email_lower)
                        .map(|a| a.id.clone())
                };

                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or(existing_id)
                    .unwrap_or_else(|| deterministic_account_id(&email_lower));

                // OAuth2 accounts never carry or store a password (§8, §27.6).
                let auth_method = match params.get("auth_method").and_then(|v| v.as_str()) {
                    Some("oauth2") => "oauth2".to_string(),
                    _ => "password".to_string(),
                };
                let is_oauth = auth_method == "oauth2";
                let incoming_protocol =
                    clean_protocol(params.get("incoming_protocol").and_then(|v| v.as_str()).unwrap_or(""));
                let password = if is_oauth {
                    String::new()
                } else {
                    params
                        .get("password")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                };
                let name = params
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&email)
                    .to_string();
                let provider = params
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("custom")
                    .to_string();
                let imap_host = params
                    .get("imap_host")
                    .and_then(|v| v.as_str())
                    .unwrap_or("imap.seznam.cz")
                    .to_string();
                let imap_port = params
                    .get("imap_port")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(993) as u16;
                let smtp_host = params
                    .get("smtp_host")
                    .and_then(|v| v.as_str())
                    .unwrap_or("smtp.seznam.cz")
                    .to_string();
                let smtp_port = params
                    .get("smtp_port")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(465) as u16;

                // Transport security: explicit choice honoured, default by port;
                // there is no unencrypted mode (§1, §8).
                let imap_security = MailSecurity::from_config(
                    params.get("imap_tls").and_then(|v| v.as_str()).unwrap_or(""),
                    imap_port,
                    if incoming_protocol == "pop3" { 995 } else { 993 },
                );
                let smtp_security = MailSecurity::from_config(
                    params.get("smtp_tls").and_then(|v| v.as_str()).unwrap_or(""),
                    smtp_port,
                    465,
                );
                // Unencrypted only after the user's explicit confirmation; an
                // account loaded from the database already carries it.
                let register_only = params.get("register_only").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Err(err) =
                    check_plaintext_choice(&params, is_oauth, register_only, &[imap_security, smtp_security])
                {
                    let evt = EventEnvelope::new("account.create_failed", Some(request_id_task.clone())).with_payload(
                        serde_json::json!({ "code": err.code, "message_key": err.message_key, "email_address": email }),
                    );
                    event_queue.push(evt);
                    return;
                }
                if incoming_protocol == "pop3" && is_oauth {
                    // Gmail and Microsoft 365 are set up with OAuth over IMAP only.
                    let evt = EventEnvelope::new("account.create_failed", Some(request_id_task.clone())).with_payload(
                        serde_json::json!({ "code": "AUTH_REJECTED", "message_key": "pop3.oauth_unsupported",
                                            "email_address": email }),
                    );
                    event_queue.push(evt);
                    return;
                }

                let username = if is_oauth {
                    String::new()
                } else {
                    clean_username(params.get("username").and_then(|v| v.as_str()).unwrap_or(""))
                };

                let cred_key_id = account_credential_key(&id);
                let cred_key_email = account_credential_key(&email_lower);

                let effective_password = if is_oauth {
                    String::new()
                } else if password.is_empty() {
                    secret_store
                        .retrieve(&cred_key_id)
                        .unwrap_or(None)
                        .or_else(|| secret_store.retrieve(&cred_key_email).unwrap_or(None))
                        .map(|b| String::from_utf8_lossy(&b).to_string())
                        .unwrap_or_default()
                } else {
                    // Secrets go only to the OS credential store (§5.2). A failure is
                    // reported to the UI; there is no fallback storage (§5.4).
                    let stored = easymail_crypto::store_verified(
                        secret_store.as_ref(),
                        &cred_key_id,
                        password.as_bytes(),
                    )
                    .and_then(|_| {
                        easymail_crypto::store_verified(
                            secret_store.as_ref(),
                            &cred_key_email,
                            password.as_bytes(),
                        )
                    });
                    if let Err(e) = stored {
                        let evt = EventEnvelope::new(
                            "account.credential_store_failed",
                            Some(request_id_task.clone()),
                        )
                        .with_payload(serde_json::json!({
                            "id": id,
                            "code": e.code,
                            "message_key": e.message_key,
                        }));
                        event_queue.push(evt);
                        return;
                    }
                    password.clone()
                };

                let item = AccountItem {
                    id: id.clone(),
                    provider: provider.clone(),
                    display_name: name.clone(),
                    email_address: email.clone(),
                    status: "active".to_string(),
                    auth_method: auth_method.clone(),
                    imap_host: imap_host.clone(),
                    imap_port,
                    imap_tls: imap_security.as_config().to_string(),
                    smtp_host: smtp_host.clone(),
                    smtp_port,
                    smtp_tls: smtp_security.as_config().to_string(),
                    username: username.clone(),
                    incoming_protocol: incoming_protocol.to_string(),
                };
                // Credential for the initial sync: OAuth access token or password.
                let initial_auth: Option<MailAuth> = if is_oauth {
                    match mail_auth_for(secret_store.as_ref(), &oauth_rt, &item) {
                        Ok(auth) => Some(auth),
                        Err(err) => {
                            let evt = EventEnvelope::new(
                                "account.reauth_required",
                                Some(request_id_task.clone()),
                            )
                            .with_account_id(id.clone())
                            .with_payload(serde_json::json!({
                                "id": id,
                                "code": err.code,
                                "message_key": err.message_key,
                            }));
                            event_queue.push(evt);
                            None
                        }
                    }
                } else if effective_password.is_empty() {
                    None
                } else {
                    Some(MailAuth::Password(effective_password.clone()))
                };
                // Folder names already known locally (e.g. the Sent folder) so that
                // operations work before the first sync of this session.
                if let Some(sent) = params
                    .get("known_folders")
                    .and_then(|k| k.get(imap_folders::ROLE_SENT))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    folder_names.set(&id, imap_folders::ROLE_SENT, sent);
                }
                let acct_for_sync = item.clone();
                accounts_map.lock().unwrap().insert(id.clone(), item);

                // Loading a persisted account at startup: register only. The UI then
                // runs an incremental `sync.all`; nothing is downloaded twice.
                if params.get("register_only").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let evt = EventEnvelope::new("account.registered", Some(request_id_task.clone()))
                        .with_account_id(id.clone())
                        .with_payload(serde_json::json!({ "id": id, "auth_method": auth_method }));
                    event_queue.push(evt);
                    return;
                }

                let imap_cfg_json = serde_json::json!({
                    "host": imap_host,
                    "port": imap_port,
                    "tls": imap_security.as_config(),
                    "username": username,
                    "protocol": incoming_protocol,
                });
                let smtp_cfg_json = serde_json::json!({
                    "host": smtp_host,
                    "port": smtp_port,
                    "tls": smtp_security.as_config(),
                    "username": username,
                });

                if let Some(pwd_clone) = initial_auth {
                    let email_clone = email.clone();
                    let auth_method_c = auth_method.clone();
                    let cancel_flag_c = cancel_flag.clone();
                    let eq_c = event_queue.clone();
                    let req_id_c = request_id_task.clone();
                    let acct_id_c = id.clone();
                    let name_clone = name.clone();
                    let provider_clone = provider.clone();
                    let imap_cfg_clone = imap_cfg_json.clone();
                    let smtp_cfg_clone = smtp_cfg_json.clone();

                    let known_c = imap_folders::parse_known(&params, &id);
                    let names_c = folder_names.clone();
                    let test_res = tokio::task::spawn_blocking(move || {
                        let mut first_pass = true;
                        sync_incoming_progressive(
                            &acct_for_sync,
                            &pwd_clone,
                            Some(&known_c),
                            &cancel_flag_c,
                            &SyncOptions::default(),
                            &names_c,
                            |folders, batch_headers, remaining, has_more| {
                                if first_pass {
                                    first_pass = false;
                                    let payload = serde_json::json!({
                                        "id": acct_id_c,
                                        "email_address": email_clone,
                                        "display_name": name_clone,
                                        "provider": provider_clone,
                                        "imap_config": imap_cfg_clone,
                                        "smtp_config": smtp_cfg_clone,
                                        "auth_method": auth_method_c,
                                        "folders": folders,
                                        "messages": batch_headers,
                                        "remaining_count": remaining,
                                        "has_more": has_more,
                                        "status": "active"
                                    });
                                    let evt = EventEnvelope::new("account.created", Some(req_id_c.clone()))
                                        .with_account_id(acct_id_c.clone())
                                        .with_payload(payload);
                                    eq_c.push(evt);
                                } else {
                                    let payload = serde_json::json!({
                                        "account_id": acct_id_c,
                                        "folders": folders,
                                        "messages": batch_headers,
                                        "remaining_count": remaining,
                                        "has_more": has_more,
                                    });
                                    let evt = EventEnvelope::new("folder.synced", Some(req_id_c.clone()))
                                        .with_account_id(acct_id_c.clone())
                                        .with_payload(payload);
                                    eq_c.push(evt);
                                }
                                Ok(())
                            },
                            // A new account has nothing stored to compare with.
                            &mut |_| {},
                        )
                    })
                    .await;

                    if let Ok(Ok(result)) = &test_res {
                        remember_folder_names(&folder_names, &id, &result.folders);
                    }
                    match test_res {
                        Ok(Ok(sync_res)) => {
                            if sync_res.headers.is_empty() {
                                let payload = serde_json::json!({
                                    "id": id,
                                    "email_address": email,
                                    "display_name": name,
                                    "provider": provider,
                                    "imap_config": imap_cfg_json,
                                    "smtp_config": smtp_cfg_json,
                                    "auth_method": auth_method,
                                    "folders": sync_res.folders,
                                    "messages": [],
                                    "remaining_count": 0,
                                    "has_more": false,
                                    "status": "active"
                                });
                                let evt = EventEnvelope::new("account.created", Some(request_id_task.clone()))
                                    .with_account_id(id.clone())
                                    .with_payload(payload);
                                event_queue.push(evt);
                            }
                        }
                        Ok(Err(err)) => {
                            let err_payload = serde_json::json!({
                                "code": err.code,
                                "message_key": err.message_key,
                                "email_address": email
                            });
                            let evt = EventEnvelope::new("account.create_failed", Some(request_id_task.clone()))
                                .with_payload(err_payload);
                            event_queue.push(evt);
                        }
                        Err(_) => {
                            let err_payload = serde_json::json!({
                                "code": "INTERNAL_ERROR",
                                "message_key": "task_failed",
                                "email_address": email
                            });
                            let evt = EventEnvelope::new("account.create_failed", Some(request_id_task.clone()))
                                .with_payload(err_payload);
                            event_queue.push(evt);
                        }
                    }
                } else {
                    let payload = serde_json::json!({
                        "id": id,
                        "email_address": email,
                        "display_name": name,
                        "provider": provider,
                        "imap_config": imap_cfg_json,
                        "smtp_config": smtp_cfg_json,
                        "auth_method": auth_method,
                        "status": "active"
                    });
                    let evt = EventEnvelope::new("account.created", Some(request_id_task.clone()))
                        .with_account_id(id.clone())
                        .with_payload(payload);
                    event_queue.push(evt);
                }
                return;
            }

            if command_type == "account.update" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let mut map = accounts_map.lock().unwrap();
                if let Some(item) = map.get_mut(id) {
                    // Switching a server to "no encryption" needs the user's
                    // confirmation (keeping an already unencrypted one does not);
                    // nothing is changed when it is missing.
                    let newly_plaintext: Vec<MailSecurity> = [("imap_tls", &item.imap_tls), ("smtp_tls", &item.smtp_tls)]
                        .into_iter()
                        .filter_map(|(k, current)| {
                            let t = params.get(k).and_then(|v| v.as_str())?;
                            let wanted = MailSecurity::from_config(t, 0, 1);
                            (wanted == MailSecurity::Plaintext && current.as_str() != "plaintext").then_some(wanted)
                        })
                        .collect();
                    if let Err(err) = check_plaintext_choice(&params, item.auth_method == "oauth2", false, &newly_plaintext)
                    {
                        let evt = EventEnvelope::new("account.update_failed", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({ "id": id, "code": err.code, "message_key": err.message_key }));
                        event_queue.push(evt);
                        return;
                    }
                    if let Some(name) = params.get("display_name").and_then(|v| v.as_str()) {
                        item.display_name = name.to_string();
                    }
                    // Manual server settings (§8). OAuth accounts keep the provider's
                    // official servers; a non-empty host is required.
                    if item.auth_method != "oauth2" {
                        let host = |k: &str| {
                            params.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|h| !h.is_empty())
                        };
                        let port = |k: &str| {
                            params.get(k).and_then(|v| v.as_u64()).filter(|p| (1..=65535).contains(p)).map(|p| p as u16)
                        };
                        if let Some(h) = host("imap_host") {
                            item.imap_host = h.to_string();
                        }
                        if let Some(p) = port("imap_port") {
                            item.imap_port = p;
                        }
                        if let Some(t) = params.get("imap_tls").and_then(|v| v.as_str()) {
                            item.imap_tls = MailSecurity::from_config(t, item.imap_port, 993).as_config().to_string();
                        }
                        if let Some(h) = host("smtp_host") {
                            item.smtp_host = h.to_string();
                        }
                        if let Some(p) = port("smtp_port") {
                            item.smtp_port = p;
                        }
                        if let Some(t) = params.get("smtp_tls").and_then(|v| v.as_str()) {
                            item.smtp_tls = MailSecurity::from_config(t, item.smtp_port, 465).as_config().to_string();
                        }
                        if let Some(u) = params.get("username").and_then(|v| v.as_str()) {
                            item.username = clean_username(u);
                        }
                        if let Some(p) = params.get("incoming_protocol").and_then(|v| v.as_str()) {
                            item.incoming_protocol = clean_protocol(p).to_string();
                        }
                    }
                    if let Some(pwd) = params.get("password").and_then(|v| v.as_str()) {
                        // OAuth accounts never store a password (§8).
                        if !pwd.is_empty() && item.auth_method != "oauth2" {
                            let cred_key_id = account_credential_key(id);
                            let cred_key_email = account_credential_key(&item.email_address.to_ascii_lowercase());
                            let stored = easymail_crypto::store_verified(
                                secret_store.as_ref(),
                                &cred_key_id,
                                pwd.as_bytes(),
                            )
                            .and_then(|_| {
                                easymail_crypto::store_verified(
                                    secret_store.as_ref(),
                                    &cred_key_email,
                                    pwd.as_bytes(),
                                )
                            });
                            if let Err(e) = stored {
                                let evt = EventEnvelope::new(
                                    "account.credential_store_failed",
                                    Some(request_id_task.clone()),
                                )
                                .with_payload(serde_json::json!({
                                    "id": id,
                                    "code": e.code,
                                    "message_key": e.message_key,
                                }));
                                event_queue.push(evt);
                                return;
                            }
                        }
                    }
                    // Full non-secret configuration so the facade can persist it.
                    let payload = serde_json::json!({
                        "id": id,
                        "status": "updated",
                        "display_name": item.display_name,
                        "email_address": item.email_address,
                        "provider": item.provider,
                        "auth_method": item.auth_method,
                        "imap_config": {
                            "host": item.imap_host, "port": item.imap_port, "tls": item.imap_tls,
                            "username": item.username, "protocol": clean_protocol(&item.incoming_protocol),
                        },
                        "smtp_config": {
                            "host": item.smtp_host, "port": item.smtp_port, "tls": item.smtp_tls,
                            "username": item.username,
                        },
                    });
                    let evt = EventEnvelope::new("account.updated", Some(request_id_task.clone()))
                        .with_payload(payload);
                    event_queue.push(evt);
                } else {
                    let evt = EventEnvelope::new("account.update_failed", Some(request_id_task.clone()))
                        .with_payload(serde_json::json!({ "code": "MESSAGE_NOT_FOUND" }));
                    event_queue.push(evt);
                }
                return;
            }

            if command_type == "account.delete" || command_type == "account.remove" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let email_addr = {
                    let mut map = accounts_map.lock().unwrap();
                    map.remove(id).map(|a| a.email_address)
                };

                let cred_key_id = account_credential_key(id);
                let _ = secret_store.delete(&cred_key_id);
                oauth_rt.forget_account(secret_store.as_ref(), id);

                if let Some(email) = email_addr {
                    let cred_key_email = account_credential_key(&email.to_ascii_lowercase());
                    let _ = secret_store.delete(&cred_key_email);
                }

                let payload = serde_json::json!({ "id": id, "status": "deleted" });
                let evt = EventEnvelope::new("account.deleted", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            if command_type == "account.test" {
                // Connection test for manual setup (§8): incoming and outgoing servers,
                // login only, nothing downloaded or sent. The password given here is
                // used for the test only and never stored. Credentials are sent only
                // after the TLS handshake validated the server certificate.
                let text = |k: &str, d: &str| {
                    params.get(k).and_then(|v| v.as_str()).unwrap_or(d).trim().to_string()
                };
                let port_of = |k: &str, d: u64| params.get(k).and_then(|v| v.as_u64()).unwrap_or(d) as u16;
                let imap_host = text("imap_host", "");
                let smtp_host = text("smtp_host", "");
                let imap_port = port_of("imap_port", 993);
                let smtp_port = port_of("smtp_port", 465);
                let test_pop3 = clean_protocol(&text("incoming_protocol", "")) == "pop3";
                let imap_security =
                    MailSecurity::from_config(&text("imap_tls", ""), imap_port, if test_pop3 { 995 } else { 993 });
                let smtp_security = MailSecurity::from_config(&text("smtp_tls", ""), smtp_port, 465);
                let email = text("email_address", "");
                let username = clean_username(&text("username", ""));
                let login = if username.is_empty() { email.clone() } else { username };
                let password = params.get("password").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let test_account_id = text("id", "");
                let stored_account = accounts_map.lock().unwrap().get(&test_account_id).cloned();

                let fail = |stage: &str, code: &str, key: &str| {
                    EventEnvelope::new("account.test_failed", Some(request_id_task.clone()))
                        .with_payload(serde_json::json!({ "stage": stage, "code": code, "message_key": key }))
                };
                if imap_host.is_empty() || smtp_host.is_empty() || imap_port == 0 || smtp_port == 0 {
                    event_queue.push(fail("settings", "INTERNAL_ERROR", "account.invalid_server_settings"));
                    return;
                }
                // A test also sends the password: unencrypted only when confirmed.
                let test_is_oauth = stored_account.as_ref().is_some_and(|a| a.auth_method == "oauth2");
                if let Err(err) =
                    check_plaintext_choice(&params, test_is_oauth, false, &[imap_security, smtp_security])
                {
                    event_queue.push(fail("settings", &err.code, &err.message_key));
                    return;
                }

                // OAuth accounts always log in with the identity from their grant.
                let login = match &stored_account {
                    Some(acct) if acct.auth_method == "oauth2" => acct.email_address.clone(),
                    _ => login,
                };
                let auth = match stored_account {
                    Some(acct) if acct.auth_method == "oauth2" || password.is_empty() => {
                        match mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct) {
                            Ok(auth) => auth,
                            Err(err) => {
                                event_queue.push(fail("credentials", &err.code, &err.message_key));
                                return;
                            }
                        }
                    }
                    _ if password.is_empty() => {
                        event_queue.push(fail("credentials", "AUTH_REQUIRED", "account.no_password"));
                        return;
                    }
                    _ => MailAuth::Password(password),
                };

                let cf = cancel_flag.clone();
                let res = tokio::task::spawn_blocking(move || {
                    if test_pop3 {
                        pop3::test_login(&imap_host, imap_port, imap_security, &login, &auth).map_err(|e| ("pop3", e))?;
                    } else {
                        test_imap_login(&imap_host, imap_port, imap_security, &login, &auth)
                            .map_err(|e| ("imap", e))?;
                    }
                    if cf.load(Ordering::SeqCst) {
                        return Err(("cancelled", CoreError::new_code(ErrorCode::Cancelled, "account.test_cancelled")));
                    }
                    test_smtp_login(&smtp_host, smtp_port, smtp_security, &login, &auth)
                        .map_err(|e| ("smtp", e))
                })
                .await;

                if cancel_flag.load(Ordering::SeqCst) {
                    let evt = EventEnvelope::new("command.cancelled", Some(request_id_task.clone()))
                        .with_payload(serde_json::json!({ "code": ErrorCode::Cancelled.as_str() }));
                    event_queue.push(evt);
                    return;
                }
                match res {
                    Ok(Ok(())) => {
                        let evt = EventEnvelope::new("account.test_ok", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({ "status": "ok", "imap": "ok", "smtp": "ok" }));
                        event_queue.push(evt);
                    }
                    Ok(Err((stage, e))) => event_queue.push(fail(stage, &e.code, &e.message_key)),
                    Err(_) => event_queue.push(fail("internal", "INTERNAL_ERROR", "task_failed")),
                }
                return;
            }

            let evt = EventEnvelope::new(
                format!("{}.completed", command_type),
                Some(request_id_task.clone()),
            );
            event_queue.push(evt);
        });

        Ok(request_id)
    }

    pub fn cancel(&self, request_id: &str) -> CoreResult<()> {
        let tokens = self.cancellation_tokens.lock().unwrap();
        if let Some(flag) = tokens.get(request_id) {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        } else {
            Err(CoreError::new_code(ErrorCode::InternalError, "core.request_not_found"))
        }
    }

    pub fn poll_events(&self, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelope> {
        self.event_queue.poll(max_items, timeout_ms, &self.shutdown_initiated)
    }

    pub fn query(&self, query: QueryDto) -> CoreResult<serde_json::Value> {
        if query.query_type == "oauth.providers" {
            // Which OAuth providers this build can use, with the permissions text (§27.2).
            let list: Vec<serde_json::Value> = [oauth::OAuthProvider::Google, oauth::OAuthProvider::Microsoft]
                .iter()
                .map(|p| {
                    let profile = (self.oauth.resolve)(*p);
                    serde_json::json!({
                        "provider": p.as_str(),
                        "configured": profile.is_some(),
                        "permissions": profile.as_ref().map(|pr| pr.permissions_description_cs.clone()),
                        "publishing_status": profile.as_ref().map(|pr| pr.publishing_status.as_str()),
                    })
                })
                .collect();
            return Ok(serde_json::Value::Array(list));
        }
        if query.query_type == "account.list" {
            let map = self.accounts.lock().unwrap();
            let items: Vec<AccountItem> = map.values().cloned().collect();
            return Ok(serde_json::to_value(items).unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "message.list" {
            return Ok(serde_json::json!([]));
        }
        if query.query_type == "contact.list" {
            let map = self.contacts.lock().unwrap();
            let items: Vec<ContactItem> = map.values().cloned().collect();
            return Ok(serde_json::to_value(items).unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "rule.list" {
            let map = self.rules.lock().unwrap();
            let mut items: Vec<RuleItem> = map.values().cloned().collect();
            items.sort_by_key(|r| r.execution_order);
            return Ok(serde_json::to_value(items).unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "message.parse_mime" {
            let raw = query.params.get("raw_mime").and_then(|v| v.as_str()).unwrap_or("");
            let parsed = parse_raw_mime(raw);
            return Ok(serde_json::to_value(parsed).unwrap_or(serde_json::json!({})));
        }
        if query.query_type == "message.clean_header" {
            let raw = query.params.get("header_value").and_then(|v| v.as_str()).unwrap_or("");
            let cleaned = clean_header_value(raw);
            return Ok(serde_json::json!({ "cleaned": cleaned }));
        }
        if query.query_type == "security.check_link" {
            let display_text = query.params.get("display_text").and_then(|v| v.as_str()).unwrap_or("");
            let destination_url = query.params.get("destination_url").and_then(|v| v.as_str()).unwrap_or("");
            let res = analyze_link_security(display_text, destination_url);
            return Ok(serde_json::to_value(res).unwrap_or(serde_json::json!({})));
        }
        if query.query_type == "contact.export_vcf" {
            let map = self.contacts.lock().unwrap();
            let items: Vec<ContactItem> = map.values().cloned().collect();
            let vcf = export_contacts_to_vcf(&items);
            return Ok(serde_json::json!({ "vcf": vcf, "count": items.len() }));
        }
        if query.query_type == "message.search" {
            let q = query.params.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let folder = query.params.get("folder_id").and_then(|v| v.as_str());
            let limit = query.params.get("limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
            let results = self.search_messages(folder.unwrap_or(""), q)?;
            return Ok(serde_json::to_value(results.into_iter().take(limit).collect::<Vec<_>>())
                .unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "draft.get" {
            let id = query.params.get("draft_id").and_then(|v| v.as_str()).unwrap_or("");
            let drafts = self.drafts.lock().unwrap();
            if let Some(draft) = drafts.get(id) {
                return Ok(serde_json::to_value(draft).unwrap_or(serde_json::json!({})));
            }
            return Ok(serde_json::json!(null));
        }
        if query.query_type == "draft.list" {
            let account_id = query.params.get("account_id").and_then(|v| v.as_str());
            let drafts = self.drafts.lock().unwrap();
            let items: Vec<DraftItem> =
                drafts.values().filter(|d| account_id.is_none_or(|acc| d.account_id == acc)).cloned().collect();
            return Ok(serde_json::to_value(items).unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "outbox.get" {
            let id = query.params.get("outbox_id").and_then(|v| v.as_str()).unwrap_or("");
            return Ok(self.outbox.get(id).map(|i| outbox_item_json(&i)).unwrap_or(serde_json::Value::Null));
        }
        if query.query_type == "outbox.list" {
            let account = query.params.get("account_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let items: Vec<serde_json::Value> = self.outbox.list(account).iter().map(outbox_item_json).collect();
            return Ok(serde_json::Value::Array(items));
        }
        Ok(serde_json::json!({}))
    }

    /// Run `f` on an authenticated IMAP connection of the account (blocking).
    fn with_imap<T>(
        &self,
        acct: &AccountItem,
        f: impl FnOnce(&mut dyn imap_ops::ImapCommandRunner) -> CoreResult<T>,
    ) -> CoreResult<T> {
        self.ensure_online()?;
        if acct.is_pop3() {
            return Err(CoreError::new_code(ErrorCode::ImapConflict, "pop3.no_server_folders"));
        }
        let auth = mail_auth_for(self.secret_store.as_ref(), &self.oauth, acct)?;
        let stream =
            connect_and_login_imap(&acct.imap_host, acct.imap_port, acct.imap_security(), acct.login_name(), &auth)?;
        let mut runner = imap_ops::TlsImapRunner::new(stream);
        f(&mut runner)
    }

    fn account(&self, account_id: &str) -> CoreResult<AccountItem> {
        self.accounts
            .lock()
            .unwrap()
            .get(account_id)
            .cloned()
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"))
    }

    /// Move, copy or delete one message on the server (§4.3). Blocking; the
    /// caller runs it off the GUI thread and changes the local cache only after
    /// this returned `Ok`.
    pub fn apply_remote_message_op(
        &self,
        message_id: &str,
        op: &RemoteMessageOp,
    ) -> CoreResult<imap_ops::RemoteOutcome> {
        let (acct, mailbox, uid) = resolve_message_target(&self.accounts, &self.folder_names, message_id.trim())?;
        if acct.is_pop3() {
            // Mail stays on a POP3 server; deleting removes only the local copy.
            return match op {
                RemoteMessageOp::Trash { .. } | RemoteMessageOp::Permanent => {
                    self.cached_bodies.lock().unwrap().remove(message_id.trim());
                    Ok(imap_ops::RemoteOutcome::Done)
                }
                _ => Err(CoreError::new_code(ErrorCode::ImapConflict, "pop3.no_server_folders")),
            };
        }
        let outcome = self.with_imap(&acct, |imap| match op {
            RemoteMessageOp::Move { target } => imap_ops::move_message(imap, &mailbox, uid, target),
            RemoteMessageOp::Copy { target } => imap_ops::copy_message(imap, &mailbox, uid, target),
            RemoteMessageOp::Trash { trash } => imap_ops::delete_to_trash(imap, &mailbox, uid, trash.as_deref()),
            RemoteMessageOp::Permanent => imap_ops::delete_permanently(imap, &mailbox, uid),
        })?;
        if !matches!(op, RemoteMessageOp::Copy { .. }) {
            self.cached_bodies.lock().unwrap().remove(message_id.trim());
        }
        Ok(outcome)
    }

    /// Exact bytes of many messages (MBOX export), one connection per account
    /// and folder. Results are in the order of `ids`.
    pub fn fetch_message_sources(&self, ids: &[String]) -> Vec<(String, CoreResult<Vec<u8>>)> {
        if let Err(e) = self.ensure_online() {
            return ids.iter().map(|id| (id.clone(), Err(e.clone()))).collect();
        }
        let mut groups: Vec<((String, String), Vec<(String, u32)>)> = Vec::new();
        let mut results: HashMap<String, CoreResult<Vec<u8>>> = HashMap::new();
        for id in ids {
            match resolve_message_target(&self.accounts, &self.folder_names, id) {
                Ok((acct, mailbox, uid)) => {
                    let key = (acct.id.clone(), mailbox);
                    match groups.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, list)) => list.push((id.clone(), uid)),
                        None => groups.push((key, vec![(id.clone(), uid)])),
                    }
                }
                Err(e) => {
                    results.insert(id.clone(), Err(e));
                }
            }
        }
        for ((account_id, mailbox), list) in groups {
            let fetched = self.account(&account_id).and_then(|acct| {
                let auth = mail_auth_for(self.secret_store.as_ref(), &self.oauth, &acct)?;
                if acct.is_pop3() {
                    return Ok(list
                        .iter()
                        .map(|(_, uid)| {
                            (*uid, fetch_raw_for_account(&acct, &auth, &self.folder_names, &mailbox, *uid, None))
                        })
                        .collect::<Vec<_>>());
                }
                let mut stream = connect_and_login_imap(
                    &acct.imap_host,
                    acct.imap_port,
                    acct.imap_security(),
                    acct.login_name(),
                    &auth,
                )?;
                let uids: Vec<u32> = list.iter().map(|(_, u)| *u).collect();
                Ok(fetch_imap_messages_raw(&mut stream, &mailbox, &uids))
            });
            match fetched {
                Ok(per_uid) => {
                    for ((id, _), (_, res)) in list.iter().zip(per_uid) {
                        results.insert(id.clone(), res);
                    }
                }
                Err(e) => {
                    for (id, _) in &list {
                        results.insert(id.clone(), Err(e.clone()));
                    }
                }
            }
        }
        ids.iter()
            .map(|id| {
                (
                    id.clone(),
                    results
                        .remove(id)
                        .unwrap_or_else(|| Err(CoreError::new_code(ErrorCode::InternalError, "fetch.missing"))),
                )
            })
            .collect()
    }

    /// Exact bytes of a synced message from the server (Ctrl+U, Save as .eml).
    /// The experimental HTML view of a message (ADR 0010): the sanitized HTML
    /// part as a complete page with a no-load Content-Security-Policy, or
    /// `None` when the message has no HTML part. From the parsed message in
    /// memory, otherwise from the message source on the server.
    pub fn message_html_document(&self, message_id: &str) -> CoreResult<Option<String>> {
        let id = message_id.trim();
        let cached = self.cached_bodies.lock().unwrap().get(id).cloned();
        let parsed = match cached {
            Some(p) => p,
            None => {
                let raw = self.fetch_message_source(id)?;
                let parsed = parse_raw_mime(&String::from_utf8_lossy(&raw));
                self.cached_bodies.lock().unwrap().insert(id.to_string(), parsed.clone());
                parsed
            }
        };
        Ok(parsed.html_body_sanitized.filter(|h| !h.trim().is_empty()).map(|h| mime::safe_html_document(&h)))
    }

    pub fn fetch_message_source(&self, message_id: &str) -> CoreResult<Vec<u8>> {
        self.ensure_online()?;
        let (acct, mailbox, uid) = resolve_message_target(&self.accounts, &self.folder_names, message_id.trim())?;
        let auth = mail_auth_for(self.secret_store.as_ref(), &self.oauth, &acct)?;
        fetch_raw_for_account(&acct, &auth, &self.folder_names, &mailbox, uid, None)
    }

    /// Whether "Work offline" is on.
    pub fn is_offline(&self) -> bool {
        self.offline.load(Ordering::SeqCst)
    }

    fn ensure_online(&self) -> CoreResult<()> {
        if self.is_offline() { Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "app.offline")) } else { Ok(()) }
    }

    /// Switch "Work offline" (§6.4). Going online sends queued messages whose
    /// undo-send window is over; nothing else starts automatically here.
    pub fn set_offline(&self, offline: bool) -> CoreResult<()> {
        let was = self.offline.swap(offline, Ordering::SeqCst);
        if offline {
            self.idle.stop_all(); // no connection stays open while offline
        }
        self.event_queue.push(
            EventEnvelope::new(if offline { "app.offline" } else { "app.online" }, None)
                .with_payload(serde_json::json!({ "offline": offline })),
        );
        if was && !offline {
            self.execute_outbox_command(
                &CommandDto::with_params("outbox.send_pending", serde_json::json!({})),
                "online",
            )?;
        }
        Ok(())
    }

    /// Create a folder on the server; returns its encoded remote name.
    /// Create a folder on the server, at the top level or inside `parent`
    /// (remote name; the server's delimiter joins the names). Returns the new
    /// folder's encoded remote name.
    pub fn create_remote_folder(
        &self,
        account_id: &str,
        display_name: &str,
        parent: Option<&str>,
    ) -> CoreResult<String> {
        let name = display_name.trim();
        if name.is_empty() || name.chars().any(|c| c.is_control()) {
            return Err(CoreError::new_code(ErrorCode::ImapConflict, "folder.invalid_name"));
        }
        let leaf = imap_folders::encode_imap_utf7(name);
        let acct = self.account(account_id)?;
        self.with_imap(&acct, |imap| {
            let remote = match parent.filter(|p| !p.is_empty()) {
                Some(p) => imap_ops::child_mailbox_name(imap, p, &leaf)?,
                None => leaf.clone(),
            };
            imap_ops::create_mailbox(imap, &remote)?;
            Ok(remote)
        })
    }

    /// Delete a folder on the server (confirmed by the user).
    pub fn delete_remote_folder(&self, account_id: &str, remote_name: &str) -> CoreResult<()> {
        let acct = self.account(account_id)?;
        self.with_imap(&acct, |imap| imap_ops::delete_mailbox(imap, remote_name))
    }

    /// Rename a folder on the server, keeping it at its level of the
    /// hierarchy. Returns the folder's new encoded remote name.
    pub fn rename_remote_folder(
        &self,
        account_id: &str,
        remote_name: &str,
        new_display_name: &str,
    ) -> CoreResult<String> {
        let name = new_display_name.trim();
        if name.is_empty() || name.chars().any(|c| c.is_control()) {
            return Err(CoreError::new_code(ErrorCode::ImapConflict, "folder.invalid_name"));
        }
        let leaf = imap_folders::encode_imap_utf7(name);
        let acct = self.account(account_id)?;
        self.with_imap(&acct, |imap| {
            let to = imap_ops::sibling_mailbox_name(imap, remote_name, &leaf)?;
            if to != remote_name {
                imap_ops::rename_mailbox(imap, remote_name, &to)?;
            }
            Ok(to)
        })
    }

    /// Look for a DELIVERY_UNKNOWN message in the account's Sent folder by its
    /// Message-ID. Found: the server accepted it, so it becomes SENT. Not
    /// found proves nothing (not every server files sent mail) and changes
    /// nothing. Returns whether it was found.
    pub fn reconcile_outbox(&self, outbox_id: &str) -> CoreResult<bool> {
        let item = self
            .outbox
            .get(outbox_id)
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "outbox.not_found"))?;
        if item.state != OutboxState::DeliveryUnknown {
            return Err(CoreError::new_code(ErrorCode::InternalError, "outbox.not_delivery_unknown"));
        }
        let message_id = item
            .message_id_header()
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "message.no_message_id"))?;
        let acct = self.account(&item.account_id)?;
        let sent = self
            .folder_names
            .mailbox(&acct.id, imap_folders::ROLE_SENT)
            .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "folder.sent_unknown"))?;
        let found = self.with_imap(&acct, |imap| imap_ops::mailbox_has_message_id(imap, &sent, &message_id))?;
        if found {
            self.outbox.confirm_sent_by_reconciliation(outbox_id, None)?;
        }
        Ok(found)
    }

    /// Put an event on the queue (used by the persistence layer to tell the
    /// UI that stored data changed).
    pub fn push_event(&self, evt: EventEnvelope) {
        self.event_queue.push(evt);
    }

    /// Server-side counts of one folder (folder properties).
    pub fn remote_folder_status(&self, account_id: &str, remote_name: &str) -> CoreResult<imap_ops::MailboxStatus> {
        let acct = self.account(account_id)?;
        self.with_imap(&acct, |imap| imap_ops::mailbox_status(imap, remote_name))
    }

    /// Set or clear one flag on the server; `Ok` only when the server confirmed it.
    pub fn set_remote_flag(&self, message_id: &str, flag: &str, add: bool) -> CoreResult<()> {
        let (acct, mailbox, uid) = resolve_message_target(&self.accounts, &self.folder_names, message_id.trim())?;
        if acct.is_pop3() {
            return Ok(()); // POP3 has no flags on the server: local only
        }
        self.with_imap(&acct, |imap| imap_ops::store_flag(imap, &mailbox, uid, flag, add))
    }

    /// Apply a flag change made offline after checking the server's current
    /// state (§6.4 conflict detection).
    pub fn set_remote_flag_checked(
        &self,
        message_id: &str,
        flag: &str,
        add: bool,
    ) -> CoreResult<imap_ops::FlagOutcome> {
        let (acct, mailbox, uid) = resolve_message_target(&self.accounts, &self.folder_names, message_id.trim())?;
        if acct.is_pop3() {
            return Ok(imap_ops::FlagOutcome::Stored); // POP3: local only
        }
        self.with_imap(&acct, |imap| imap_ops::store_flag_checked(imap, &mailbox, uid, flag, add))
    }

    /// Run rule actions for messages on the runtime (never on the caller's
    /// thread). Each result is reported as `rule.applied` with `ok` and, on
    /// failure, the error code; the local cache is updated by the receiver of
    /// that event only after the server confirmed the change.
    pub fn run_rule_actions(&self, work: Vec<(String, Vec<(String, rules::RuleAction)>)>) {
        let Some(runtime) = self.runtime.as_ref() else { return };
        let core_parts = (
            self.accounts.clone(),
            self.folder_names.clone(),
            self.secret_store.clone(),
            self.oauth.clone(),
            self.offline.clone(),
            self.event_queue.clone(),
        );
        runtime.spawn_blocking(move || {
            let (accounts, folder_names, secrets, oauth_rt, offline, queue) = core_parts;
            for (message_id, actions) in work {
                for (rule_id, action) in actions {
                    let result = (|| -> CoreResult<()> {
                        if offline.load(Ordering::SeqCst) {
                            return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "app.offline"));
                        }
                        let (acct, mailbox, uid) = resolve_message_target(&accounts, &folder_names, &message_id)?;
                        if acct.is_pop3() {
                            return match &action {
                                rules::RuleAction::Move { .. } => {
                                    Err(CoreError::new_code(ErrorCode::ImapConflict, "pop3.no_server_folders"))
                                }
                                _ => Ok(()), // flags of a POP3 account are local only
                            };
                        }
                        let auth = mail_auth_for(secrets.as_ref(), &oauth_rt, &acct)?;
                        let stream = connect_and_login_imap(
                            &acct.imap_host,
                            acct.imap_port,
                            acct.imap_security(),
                            acct.login_name(),
                            &auth,
                        )?;
                        let mut imap = imap_ops::TlsImapRunner::new(stream);
                        match &action {
                            rules::RuleAction::MarkRead => {
                                imap_ops::store_flag(&mut imap, &mailbox, uid, "\\Seen", true)
                            }
                            rules::RuleAction::Star => {
                                imap_ops::store_flag(&mut imap, &mailbox, uid, "\\Flagged", true)
                            }
                            rules::RuleAction::Move { folder } => {
                                imap_ops::move_message(&mut imap, &mailbox, uid, folder).map(|_| ())
                            }
                        }
                    })();
                    let (kind, folder) = match &action {
                        rules::RuleAction::MarkRead => ("mark_read", None),
                        rules::RuleAction::Star => ("star", None),
                        rules::RuleAction::Move { folder } => ("move", Some(folder.clone())),
                    };
                    queue.push(EventEnvelope::new("rule.applied", None).with_payload(serde_json::json!({
                        "message_id": message_id, "rule_id": rule_id, "action": kind, "folder": folder,
                        "ok": result.is_ok(), "code": result.as_ref().err().map(|e| e.code.clone()),
                    })));
                    if matches!(action, rules::RuleAction::Move { .. }) && result.is_ok() {
                        break;
                    }
                }
            }
        });
    }

    /// Store messages in a server folder over one connection (MBOX import, §15).
    /// A refused message is counted and skipped; a lost connection stops the
    /// import (`aborted`) because later results would be unknown. Progress is
    /// reported as `import.progress` events.
    pub fn append_messages(
        &self,
        account_id: &str,
        mailbox: &str,
        messages: &[Vec<u8>],
        request_id: Option<String>,
    ) -> CoreResult<serde_json::Value> {
        let acct = self.account(account_id)?;
        let queue = self.event_queue.clone();
        self.with_imap(&acct, |imap| {
            let (mut imported, mut failed, mut aborted) = (0usize, 0usize, None::<String>);
            for (i, raw) in messages.iter().enumerate() {
                match imap_ops::append_message(imap, mailbox, raw, true) {
                    Ok(()) => imported += 1,
                    Err(e) if e.message_key == "imap.result_unknown" => {
                        aborted = Some(e.message_key);
                        break;
                    }
                    Err(_) => failed += 1,
                }
                if (i + 1) % 25 == 0 || i + 1 == messages.len() {
                    queue.push(
                        EventEnvelope::new("import.progress", request_id.clone())
                            .with_payload(serde_json::json!({ "done": i + 1, "total": messages.len() })),
                    );
                }
            }
            Ok(serde_json::json!({ "imported": imported, "failed": failed, "aborted": aborted,
                                   "not_attempted": messages.len() - imported - failed - usize::from(aborted.is_some()) }))
        })
    }

    /// Permanently empty the account's Trash folder (confirmed by the user).
    pub fn empty_remote_folder(&self, account_id: &str, remote_name: &str) -> CoreResult<u32> {
        let acct = self.account(account_id)?;
        self.with_imap(&acct, |imap| imap_ops::empty_mailbox(imap, remote_name))
    }

    pub fn mark_message_read(&self, message_id: &str, is_read: bool) -> CoreResult<()> {
        let msg_id = message_id.trim();
        if let Ok((acct, mailbox, uid)) = self.account_and_mailbox(msg_id) {
            let pwd_opt = self.mail_auth(&acct);

            if let Some(pwd) = pwd_opt
                && uid > 0
                && !acct.is_pop3()
            {
                let _ = update_imap_message_flag(
                    &acct.imap_host,
                    acct.imap_port,
                    acct.imap_security(),
                    acct.login_name(),
                    &pwd,
                    &mailbox,
                    uid,
                    "\\Seen",
                    is_read,
                );
            }
        }

        let evt = EventEnvelope::new("message.flags_changed", None).with_payload(serde_json::json!({
            "message_id": msg_id,
            "is_read": is_read,
            "flag": "\\Seen",
        }));
        self.event_queue.push(evt);

        Ok(())
    }

    pub fn search_messages(&self, _account_id: &str, query: &str) -> CoreResult<Vec<serde_json::Value>> {
        let q = query.trim().to_lowercase();
        let cache = self.cached_bodies.lock().unwrap();
        let mut results = Vec::new();

        for (id, parsed) in cache.iter() {
            let match_body = parsed.text_body.to_lowercase().contains(&q);
            if q.is_empty() || match_body {
                let uid = if let Some(last_colon) = id.rfind(':') {
                    id[last_colon + 1..].parse::<u32>().unwrap_or(0)
                } else {
                    id.parse::<u32>().unwrap_or(0)
                };
                results.push(serde_json::json!({
                    "id": id,
                    "uid": uid,
                    "status": "Přečteno",
                    "sender": "",
                    "subject": if parsed.text_body.len() > 60 { &parsed.text_body[..60] } else { &parsed.text_body },
                    "date": "",
                    "size": parsed.text_body.len(),
                    "body": parsed.text_body,
                    "body_loaded": true,
                    "attachments": parsed.attachments,
                }));
            }
        }

        Ok(results)
    }

    pub fn shutdown(&mut self, timeout_ms: u64) -> CoreResult<()> {
        self.shutdown_initiated.store(true, Ordering::SeqCst);
        self.idle.stop_all();
        self.event_queue.wake_all();
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        // Half of the time for running commands to finish on their own; then
        // they are cancelled and stop at their next check (a sync between two
        // batches of headers). Without that a sync of a large mailbox ran on
        // for hours after the window had closed.
        self.in_flight.wait_idle(timeout_ms / 2);
        for flag in self.cancellation_tokens.lock().unwrap().values() {
            flag.store(true, Ordering::SeqCst);
        }
        self.in_flight.wait_idle(deadline.saturating_duration_since(Instant::now()).as_millis() as u64);

        if let Some(rt) = self.runtime.take() {
            // Dropping the runtime waits for blocking tasks without a limit;
            // one blocked in a socket read would keep the process alive with
            // no window. Whatever is still running is abandoned at process exit.
            rt.shutdown_timeout(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100)));
        }

        self.cancellation_tokens.lock().unwrap().clear();
        self.started = false;

        Ok(())
    }
}

impl Default for EasyMailCore {
    fn default() -> Self {
        Self::new(CoreConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_account_and_credential_persistence_roundtrip() {
        let store = Arc::new(easymail_crypto::InMemorySecretStore::new());
        let mut core =
            EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() }).with_secret_store(store.clone());

        core.start().unwrap();

        let q_acc = core.query(QueryDto::new("account.list")).unwrap();
        assert_eq!(q_acc.as_array().unwrap().len(), 0);

        let params = serde_json::json!({
            "id": "acc-pers-1",
            "email_address": "test@seznam.cz",
            "display_name": "Test User",
            "password": "SuperSecretPassword123",
            "provider": "seznam",
            "imap_host": "imap.seznam.cz",
            "imap_port": 993,
            "smtp_host": "smtp.seznam.cz",
            "smtp_port": 465,
        });
        core.execute(CommandDto::with_params("account.create", params)).unwrap();

        let cred_key = easymail_crypto::account_credential_key("acc-pers-1");
        let cred_key_email = easymail_crypto::account_credential_key("test@seznam.cz");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(3000);
        let mut found = false;
        while std::time::Instant::now() < deadline {
            let _ = core.poll_events(10, 50);
            if let Ok(Some(stored_pwd)) = store.retrieve(&cred_key) {
                assert_eq!(String::from_utf8(stored_pwd).unwrap(), "SuperSecretPassword123");
                found = true;
                break;
            }
        }
        assert!(found, "credential must exist in secret store within timeout");

        // Verify lookup by id and email address
        assert_eq!(core.get_account_password("acc-pers-1").as_deref(), Some("SuperSecretPassword123"));
        assert_eq!(core.get_account_password("TEST@seznam.cz").as_deref(), Some("SuperSecretPassword123"));

        let pwd_by_email = store.retrieve(&cred_key_email).unwrap();
        assert_eq!(pwd_by_email.map(|b| String::from_utf8(b).unwrap()), Some("SuperSecretPassword123".to_string()));

        // Test delete_account
        core.delete_account("acc-pers-1").unwrap();
        assert!(core.get_account_password("acc-pers-1").is_none());
        assert!(core.get_account_password("test@seznam.cz").is_none());

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn sync_account_emits_structured_events_and_handles_empty_accounts() {
        let mut core = EasyMailCore::default();
        core.start().unwrap();

        let cmd = CommandDto::new("sync.all");
        let req_id = core.execute(cmd).unwrap();
        assert!(!req_id.is_empty());

        let mut collected = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2000);
        while std::time::Instant::now() < deadline {
            let evts = core.poll_events(10, 100);
            collected.extend(evts);
            if collected.iter().any(|e| e.event_type == "sync.completed") {
                break;
            }
        }

        assert!(collected.iter().any(|e| e.event_type == "folder.sync_progress"));
        assert!(collected.iter().any(|e| e.event_type == "sync.completed"));

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn vcf_import_and_export_roundtrip() {
        let vcf_data = concat!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\n",
            "FN:Karel Novak\r\n",
            "EMAIL;TYPE=INTERNET:karel@firma.cz\r\n",
            "END:VCARD\r\n"
        );
        let contacts = parse_vcf_contacts(vcf_data);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].display_name, "Karel Novak");
        assert_eq!(contacts[0].email_address, "karel@firma.cz");

        let exported = export_contacts_to_vcf(&contacts);
        assert!(exported.contains("FN:Karel Novak"));
        assert!(exported.contains("EMAIL;TYPE=INTERNET:karel@firma.cz"));
    }

    #[test]
    fn mbox_parsing_and_export_roundtrip() {
        let msg1 = "From: a@test.cz\r\nSubject: Test 1\r\n\r\nTelo 1";
        let msg2 = "From: b@test.cz\r\nSubject: Test 2\r\n\r\nTelo 2";
        let mbox = export_messages_to_mbox(&[msg1.to_string(), msg2.to_string()]);

        let parsed = parse_mbox_messages(&mbox);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].contains("Subject: Test 1"));
        assert!(parsed[1].contains("Subject: Test 2"));
    }

    #[test]
    fn link_security_analysis_detects_phishing_and_unsafe_schemes() {
        let safe = analyze_link_security("Oficialni web", "https://easymail.local/info");
        assert!(!safe.is_suspicious);

        let mismatch = analyze_link_security("https://mojebanka.cz", "https://utocnik-banka.com/login");
        assert!(mismatch.is_suspicious);
        assert!(mismatch.reasons.iter().any(|r| r.contains("Text odkazu zobrazuje jinou doménu")));

        let ip_link = analyze_link_security("Prihlaseni", "http://192.168.1.100/admin");
        assert!(ip_link.is_suspicious);
        assert!(ip_link.reasons.iter().any(|r| r.contains("přímá číselná IP adresa")));

        let js_link = analyze_link_security("Kliknete zde", "javascript:alert(1)");
        assert!(js_link.is_suspicious);
        assert!(js_link.reasons.iter().any(|r| r.contains("Nepovolené nebo aktivní schéma")));
    }

    #[test]
    fn contacts_and_rules_commands_and_queries_work() {
        let mut core = EasyMailCore::default();
        core.start().unwrap();

        let c_params = serde_json::json!({
            "email_address": "kolega@firma.cz",
            "display_name": "Kolega Petr",
            "is_favorite": true
        });
        core.execute(CommandDto::with_params("contact.create", c_params)).unwrap();

        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
        while std::time::Instant::now() < deadline {
            events.extend(core.poll_events(10, 50));
            if events.iter().any(|e| e.event_type == "contact.created") {
                break;
            }
        }
        assert!(events.iter().any(|e| e.event_type == "contact.created"));

        let list_q = QueryDto::new("contact.list");
        let contacts_res = core.query(list_q).unwrap();
        assert!(!contacts_res.as_array().unwrap().is_empty());

        core.shutdown(1000).unwrap();
    }

    fn wait_for_event(core: &EasyMailCore, event_type: &str, timeout_ms: u64) -> Option<EventEnvelope> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        while std::time::Instant::now() < deadline {
            for evt in core.poll_events(50, 50) {
                if evt.event_type == event_type {
                    return Some(evt);
                }
            }
        }
        None
    }

    #[test]
    fn oauth_account_end_to_end_without_any_password() {
        use crate::oauth::tests::{FakeTokenEndpoint, browser_redirect, google};
        use crate::oauth::{OAuthRuntime, load_grant, parse_query};

        let store = Arc::new(easymail_crypto::InMemorySecretStore::new());
        let endpoint = Arc::new(FakeTokenEndpoint::new(google()));
        let runtime = OAuthRuntime::new(
            endpoint.clone(),
            Arc::new(|p| (p == oauth::OAuthProvider::Google).then(google)),
            std::time::Duration::from_secs(10),
        );
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(store.clone())
            .with_oauth_runtime(runtime);
        core.start().unwrap();

        let providers = core.query(QueryDto::new("oauth.providers")).unwrap();
        assert_eq!(providers[0]["provider"], "google");
        assert_eq!(providers[0]["configured"], true);
        assert_eq!(providers[1]["configured"], false);
        assert_eq!(providers[0]["publishing_status"], "testing");

        let req = core
            .execute(CommandDto::with_params(
                "oauth.start",
                serde_json::json!({"provider": "gmail", "email_hint": "jan@gmail.com"}),
            ))
            .unwrap();
        let ready = wait_for_event(&core, "oauth.browser_ready", 3000).expect("browser_ready");
        assert_eq!(ready.request_id.as_deref(), Some(req.as_str()));
        let url = ready.payload["authorization_url"].as_str().unwrap().to_string();
        let q = parse_query(url.split_once('?').unwrap().1);
        *endpoint.expected_challenge.lock().unwrap() = Some(q["code_challenge"].clone());
        *endpoint.nonce.lock().unwrap() = Some(q["nonce"].clone());

        // A second attempt while the first is active is refused.
        core.execute(CommandDto::with_params("oauth.start", serde_json::json!({"provider": "google"}))).unwrap();
        let refused = wait_for_event(&core, "oauth.failed", 3000).expect("concurrent attempt refused");
        assert_eq!(refused.payload["state"], "already_in_progress");

        std::thread::spawn(move || browser_redirect(&url, None));
        let stored = wait_for_event(&core, "oauth.token_stored", 5000).expect("token_stored");
        assert_eq!(stored.payload["account_id"], "acc:jan@gmail.com");
        assert!(!stored.payload.to_string().contains("rt-1"));

        // Create the account as the UI does after `token_stored` (unreachable IMAP host
        // so the test never touches the network). A password in params is ignored.
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:jan@gmail.com", "email_address": "jan@gmail.com",
                "auth_method": "oauth2", "provider": "google", "password": "must-be-ignored",
                "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
            }),
        ))
        .unwrap();
        wait_for_event(&core, "account.create_failed", 15000).expect("IMAP unreachable in test");
        assert!(core.has_account_credential("acc:jan@gmail.com"));
        assert!(core.get_account_password("acc:jan@gmail.com").is_none(), "no password stored");
        let acct = core.accounts.lock().unwrap().get("acc:jan@gmail.com").cloned().unwrap();
        assert_eq!(acct.auth_method, "oauth2");
        match core.mail_auth(&acct) {
            Some(MailAuth::XOAuth2 { user, access_token }) => {
                assert_eq!(user, "Jan@gmail.com");
                assert_eq!(access_token, "at-1");
            }
            other => panic!("OAuth account must use XOAUTH2, got {other:?}"),
        }

        core.delete_account("acc:jan@gmail.com").unwrap();
        assert!(load_grant(store.as_ref(), "acc:jan@gmail.com").unwrap().is_none());
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn oauth_account_without_valid_grant_reports_reauth_on_create_and_sync() {
        let store = Arc::new(easymail_crypto::InMemorySecretStore::new());
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(store)
            .with_oauth_runtime(oauth::OAuthRuntime::new(
                Arc::new(crate::oauth::tests::FakeTokenEndpoint::new(crate::oauth::tests::google())),
                Arc::new(|p| (p == oauth::OAuthProvider::Google).then(crate::oauth::tests::google)),
                std::time::Duration::from_secs(1),
            ));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:bez@gmail.com", "email_address": "bez@gmail.com",
                "auth_method": "oauth2", "provider": "google",
                "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
            }),
        ))
        .unwrap();
        let on_create = wait_for_event(&core, "account.reauth_required", 3000).expect("reauth on create");
        assert_eq!(on_create.payload["id"], "acc:bez@gmail.com");

        core.execute(CommandDto::new("sync.all")).unwrap();
        let on_sync = wait_for_event(&core, "account.reauth_required", 3000).expect("reauth on sync");
        assert_eq!(on_sync.payload["code"], "TOKEN_EXPIRED");
        assert!(core.get_account_password("acc:bez@gmail.com").is_none());
        core.shutdown(1000).unwrap();
    }

    /// Plaintext fake server: plays `script` (a reply after each received line,
    /// starting with a greeting) and records everything the client sent.
    fn fake_plain_server(greeting: &'static str, replies: Vec<&'static str>) -> (u16, Arc<Mutex<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = Arc::new(Mutex::new(String::new()));
        let rec = received.clone();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                let _ = sock.write_all(greeting.as_bytes());
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                for reply in replies {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    rec.lock().unwrap().push_str(&line);
                    let _ = sock.write_all(reply.as_bytes());
                }
                let mut rest = String::new();
                let _ = reader.read_to_string(&mut rest);
                rec.lock().unwrap().push_str(&rest);
            }
        });
        (port, received)
    }

    fn secret() -> MailAuth {
        MailAuth::Password("Tajne-Heslo-123".to_string())
    }

    #[test]
    fn imap_starttls_refused_by_server_never_sends_credentials() {
        let (port, received) = fake_plain_server("* OK fake IMAP\r\n", vec!["A00 NO STARTTLS not supported\r\n"]);
        let err = test_imap_login("127.0.0.1", port, MailSecurity::StartTls, "jan@firma.cz", &secret()).unwrap_err();
        assert_eq!(err.message_key, "imap.starttls_unsupported");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert_eq!(sent, "A00 STARTTLS\r\n");
        assert!(!sent.contains("Tajne") && !sent.contains("LOGIN"));
    }

    #[test]
    fn imap_implicit_tls_against_plaintext_server_fails_without_leaking() {
        let (port, received) = fake_plain_server("* OK plaintext only\r\n", vec![]);
        let err = test_imap_login("127.0.0.1", port, MailSecurity::ImplicitTls, "jan@firma.cz", &secret()).unwrap_err();
        assert_eq!(err.code, "TLS_VALIDATION_FAILED");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!received.lock().unwrap().contains("Tajne"));
    }

    #[test]
    fn smtp_without_starttls_offer_is_refused_before_auth() {
        let (port, received) =
            fake_plain_server("220 fake ESMTP\r\n", vec!["250-fake\r\n250 AUTH LOGIN PLAIN\r\n", "221 bye\r\n"]);
        let err = test_smtp_login("127.0.0.1", port, MailSecurity::StartTls, "jan@firma.cz", &secret()).unwrap_err();
        assert_eq!(err.message_key, "smtp.starttls_unsupported");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert!(sent.starts_with("EHLO"));
        assert!(!sent.contains("AUTH") && !sent.contains("VGFqbmU"), "no credentials before TLS: {sent}");
    }

    #[test]
    fn imap_plaintext_logs_in_without_starttls() {
        let (port, received) =
            fake_plain_server("* OK old IMAP\r\n", vec!["A01 OK LOGIN done\r\n", "* BYE\r\nZ99 OK\r\n"]);
        test_imap_login("127.0.0.1", port, MailSecurity::Plaintext, "jan@firma.cz", &secret()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert!(sent.starts_with("A01 LOGIN \"jan@firma.cz\""), "the user chose no encryption: {sent}");
        assert!(!sent.contains("STARTTLS"));
    }

    #[test]
    fn smtp_plaintext_authenticates_without_starttls() {
        let (port, received) = fake_plain_server(
            "220 old ESMTP\r\n",
            vec![
                "250-old\r\n250 AUTH LOGIN PLAIN\r\n",
                "334 VXNlcm5hbWU6\r\n",
                "334 UGFzc3dvcmQ6\r\n",
                "235 ok\r\n",
                "221 bye\r\n",
            ],
        );
        test_smtp_login("127.0.0.1", port, MailSecurity::Plaintext, "jan@firma.cz", &secret()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert!(sent.starts_with("EHLO") && sent.contains("AUTH LOGIN") && !sent.contains("STARTTLS"), "{sent}");
    }

    #[test]
    fn pop3_account_syncs_opens_messages_and_keeps_flags_local() {
        use crate::pop3::tests::{M1, M2, fake_pop3};
        let (port, log) = fake_pop3(vec![("uid-a", M1), ("uid-b", M2)], "heslo-123");
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        let acct = "acc:eva@firma.cz";

        // Connection test through POP3 (stage "pop3"), then the account.
        core.execute(CommandDto::with_params(
            "account.test",
            serde_json::json!({
                "email_address": "eva@firma.cz", "password": "spatne", "incoming_protocol": "pop3",
                "imap_host": "127.0.0.1", "imap_port": port, "imap_tls": "plaintext", "allow_plaintext": true,
                "smtp_host": "127.0.0.1", "smtp_port": 1, "smtp_tls": "ssl_tls",
            }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.test_failed", 5000).expect("test result");
        assert_eq!(
            (evt.payload["stage"].as_str(), evt.payload["message_key"].as_str()),
            (Some("pop3"), Some("pop3.auth_rejected"))
        );

        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": acct, "email_address": "eva@firma.cz", "password": "heslo-123", "provider": "custom",
                "incoming_protocol": "pop3", "allow_plaintext": true,
                "imap_host": "127.0.0.1", "imap_port": port, "imap_tls": "plaintext",
                "smtp_host": "127.0.0.1", "smtp_port": 25, "smtp_tls": "plaintext",
            }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.created", 5000).expect("created");
        assert_eq!(evt.payload["imap_config"]["protocol"], "pop3");
        assert_eq!(evt.payload["folders"][0]["remote_name"], "INBOX");
        let msgs = evt.payload["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!((msgs[1]["uid"].as_u64(), msgs[1]["pop3_uidl"].as_str()), (Some(1), Some("uid-a")));
        assert!(core.accounts.lock().unwrap()[acct].is_pop3());

        // Opening a message fetches it by its UIDL.
        let id = imap_folders::message_id(acct, imap_folders::ROLE_INBOX, "INBOX", 1);
        core.execute(CommandDto::with_params(
            "message.get_body",
            // The facade adds the stored UIDL (account.created arrives with the
            // first batch, before the sync has filled the in-memory UIDL map).
            serde_json::json!({ "message_id": id, "account_id": acct, "uid": 1, "folder": "INBOX", "pop3_uidl": "uid-a" }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "message.body_loaded", 5000).expect("body");
        assert!(evt.payload["text_body"].as_str().unwrap().contains("Prvni zprava"));

        // Flags and deleting are local only; moving needs server folders.
        let before = log.lock().unwrap().len();
        core.execute(CommandDto::with_params(
            "message.set_read",
            serde_json::json!({ "message_id": id, "is_read": true }),
        ))
        .unwrap();
        wait_for_event(&core, "message.flags_changed", 3000).expect("local flag");
        assert!(core.set_remote_flag(&id, "\\Flagged", true).is_ok());
        assert!(matches!(
            core.apply_remote_message_op(&id, &RemoteMessageOp::Permanent),
            Ok(imap_ops::RemoteOutcome::Done)
        ));
        let err = core.apply_remote_message_op(&id, &RemoteMessageOp::Move { target: "Archiv".into() }).err().unwrap();
        assert_eq!(err.message_key, "pop3.no_server_folders");
        assert!(!core.start_idle(acct).unwrap(), "no IDLE for POP3");
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(log.lock().unwrap().len(), before, "no server connection for local changes");
        let all = log.lock().unwrap().clone();
        assert!(!all.iter().any(|c| c.to_ascii_uppercase().starts_with("DELE")), "mail stays on the server");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn smtp_server_without_auth_is_used_without_sending_the_password() {
        let (port, received) =
            fake_plain_server("220 old relay\r\n", vec!["250-old\r\n250 SIZE 10000000\r\n", "221 bye\r\n"]);
        test_smtp_login("127.0.0.1", port, MailSecurity::Plaintext, "jan@firma.cz", &secret()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert!(!sent.contains("AUTH") && !sent.contains("VGFqbmU"), "{sent}");

        // Only HELO (RFC 821): accepted for an unencrypted connection.
        let (port, received) =
            fake_plain_server("220 ancient\r\n", vec!["502 no EHLO\r\n", "250 hi\r\n", "221 bye\r\n"]);
        test_smtp_login("127.0.0.1", port, MailSecurity::Plaintext, "jan@firma.cz", &secret()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(received.lock().unwrap().contains("HELO localhost"));

        // ...but never instead of STARTTLS.
        let (port, _received) = fake_plain_server("220 ancient\r\n", vec!["502 no EHLO\r\n", "250 hi\r\n"]);
        let err = test_smtp_login("127.0.0.1", port, MailSecurity::StartTls, "jan@firma.cz", &secret()).unwrap_err();
        assert_eq!(err.message_key, "smtp.ehlo_rejected");
    }

    #[test]
    fn plaintext_needs_confirmation_and_never_applies_to_oauth() {
        let plain = [MailSecurity::Plaintext, MailSecurity::ImplicitTls];
        let none = serde_json::json!({});
        let yes = serde_json::json!({ "allow_plaintext": true });
        assert!(check_plaintext_choice(&none, false, false, &[MailSecurity::StartTls]).is_ok());
        assert_eq!(
            check_plaintext_choice(&none, false, false, &plain).unwrap_err().message_key,
            "account.plaintext_not_confirmed"
        );
        assert!(check_plaintext_choice(&yes, false, false, &plain).is_ok());
        assert!(check_plaintext_choice(&none, false, true, &plain).is_ok(), "stored after the confirmation");
        assert_eq!(
            check_plaintext_choice(&yes, true, false, &plain).unwrap_err().message_key,
            "account.plaintext_oauth_refused"
        );
    }

    #[test]
    fn unconfirmed_plaintext_is_refused_before_anything_is_sent() {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        let (port, received) = fake_plain_server("* OK old IMAP\r\n", vec!["A01 OK\r\n"]);
        let params = serde_json::json!({
            "email_address": "jan@firma.cz", "password": "Tajne-Heslo-123",
            "imap_host": "127.0.0.1", "imap_port": port, "imap_tls": "plaintext",
            "smtp_host": "127.0.0.1", "smtp_port": 25, "smtp_tls": "plaintext",
        });
        core.execute(CommandDto::with_params("account.test", params.clone())).unwrap();
        let evt = wait_for_event(&core, "account.test_failed", 3000).expect("refused");
        assert_eq!(evt.payload["message_key"], "account.plaintext_not_confirmed");
        core.execute(CommandDto::with_params("account.create", params)).unwrap();
        let evt = wait_for_event(&core, "account.create_failed", 3000).expect("refused");
        assert_eq!(evt.payload["message_key"], "account.plaintext_not_confirmed");
        assert!(core.accounts.lock().unwrap().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(received.lock().unwrap().is_empty(), "no connection without the confirmation");

        // Created with the confirmation (no password yet: nothing to sync), then
        // an update back to TLS needs nothing and back to plaintext needs it again.
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:x@firma.cz", "email_address": "x@firma.cz", "allow_plaintext": true,
                "imap_host": "127.0.0.1", "imap_port": 143, "imap_tls": "plaintext",
                "smtp_host": "127.0.0.1", "smtp_port": 25, "smtp_tls": "plaintext",
            }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.created", 3000).expect("created");
        assert_eq!(evt.payload["imap_config"]["tls"], "plaintext");
        core.execute(CommandDto::with_params(
            "account.update",
            serde_json::json!({ "id": "acc:x@firma.cz", "imap_tls": "starttls", "smtp_tls": "plaintext" }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.updated", 3000).expect("updated");
        assert_eq!(evt.payload["imap_config"]["tls"], "starttls");
        assert_eq!(evt.payload["smtp_config"]["tls"], "plaintext", "kept unencrypted needs no new confirmation");
        core.execute(CommandDto::with_params(
            "account.update",
            serde_json::json!({ "id": "acc:x@firma.cz", "imap_tls": "plaintext", "display_name": "Nové" }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.update_failed", 3000).expect("refused");
        assert_eq!(evt.payload["message_key"], "account.plaintext_not_confirmed");
        let acct = core.accounts.lock().unwrap().get("acc:x@firma.cz").cloned().unwrap();
        assert_eq!(acct.imap_security(), MailSecurity::StartTls, "nothing changed");
        assert_ne!(acct.display_name, "Nové");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn account_test_reports_failing_stage_and_stores_no_password() {
        let store = Arc::new(easymail_crypto::InMemorySecretStore::new());
        let mut core =
            EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() }).with_secret_store(store.clone());
        core.start().unwrap();
        let (port, _received) = fake_plain_server("* OK fake IMAP\r\n", vec!["A00 NO STARTTLS not supported\r\n"]);
        core.execute(CommandDto::with_params(
            "account.test",
            serde_json::json!({
                "email_address": "jan@firma.cz", "password": "Tajne-Heslo-123",
                "imap_host": "127.0.0.1", "imap_port": port, "imap_tls": "starttls",
                "smtp_host": "127.0.0.1", "smtp_port": 1, "smtp_tls": "ssl_tls",
            }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.test_failed", 5000).expect("test result");
        assert_eq!(evt.payload["stage"], "imap");
        assert_eq!(evt.payload["message_key"], "imap.starttls_unsupported");
        assert!(!evt.payload.to_string().contains("Tajne"));
        assert!(core.get_account_password("jan@firma.cz").is_none(), "test never stores the password");

        core.execute(CommandDto::with_params(
            "account.test",
            serde_json::json!({"email_address": "a@b.cz", "password": "x", "imap_host": "", "smtp_host": ""}),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.test_failed", 3000).expect("validation result");
        assert_eq!(evt.payload["stage"], "settings");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn account_create_keeps_chosen_tls_modes() {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:x@firma.cz", "email_address": "x@firma.cz", "provider": "custom",
                "imap_host": "127.0.0.1", "imap_port": 143, "imap_tls": "starttls",
                "smtp_host": "127.0.0.1", "smtp_port": 587, "smtp_tls": "starttls",
            }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.created", 3000).expect("created without credential");
        assert_eq!(evt.payload["imap_config"]["tls"], "starttls");
        assert_eq!(evt.payload["smtp_config"]["tls"], "starttls");
        let acct = core.accounts.lock().unwrap().get("acc:x@firma.cz").cloned().unwrap();
        assert_eq!(acct.imap_security(), MailSecurity::StartTls);
        assert_eq!(acct.smtp_security(), MailSecurity::StartTls);
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn account_update_changes_manual_servers_but_never_oauth_servers() {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        for (id, auth) in [("acc:m@firma.cz", "password"), ("acc:o@gmail.com", "oauth2")] {
            core.execute(CommandDto::with_params(
                "account.create",
                serde_json::json!({
                    "id": id, "email_address": id.trim_start_matches("acc:"), "auth_method": auth,
                    "imap_host": "127.0.0.1", "imap_port": 993, "smtp_host": "127.0.0.1", "smtp_port": 465,
                }),
            ))
            .unwrap();
            if auth == "password" {
                wait_for_event(&core, "account.created", 3000).expect("created");
            } else {
                wait_for_event(&core, "account.reauth_required", 3000).expect("oauth without grant");
            }
        }
        let changes = serde_json::json!({
            "imap_host": "imap.firma.cz", "imap_port": 143, "imap_tls": "starttls",
            "smtp_host": "smtp.firma.cz", "smtp_port": 587, "smtp_tls": "starttls",
        });
        let mut p = changes.clone();
        p["id"] = serde_json::json!("acc:m@firma.cz");
        core.execute(CommandDto::with_params("account.update", p)).unwrap();
        let evt = wait_for_event(&core, "account.updated", 3000).expect("updated");
        assert_eq!(
            evt.payload["imap_config"],
            serde_json::json!({"host": "imap.firma.cz", "port": 143, "tls": "starttls", "username": "", "protocol": "imap"})
        );
        assert_eq!(evt.payload["smtp_config"]["port"], 587);

        let mut p = changes;
        p["id"] = serde_json::json!("acc:o@gmail.com");
        core.execute(CommandDto::with_params("account.update", p)).unwrap();
        let evt = wait_for_event(&core, "account.updated", 3000).expect("updated");
        assert_eq!(evt.payload["imap_config"]["host"], "127.0.0.1", "OAuth servers are not editable");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn bodystructure_tells_real_attachments() {
        // multipart/mixed with a PDF
        let pdf = r#"BODYSTRUCTURE (("TEXT" "PLAIN" ("CHARSET" "utf-8") NIL NIL "7BIT" 4 1 NIL NIL NIL)("APPLICATION" "PDF" ("NAME" "a.pdf") NIL NIL "BASE64" 8 NIL ("ATTACHMENT" ("FILENAME" "a.pdf")) NIL) "MIXED" ("BOUNDARY" "B") NIL NIL)"#;
        assert!(bodystructure_has_attachments(pdf));
        // iPhone: multipart/alternative on top, the photo nested deeper
        let iphone = r#"BODYSTRUCTURE (("TEXT" "PLAIN" ("CHARSET" "us-ascii") NIL NIL "7BIT" 10 1 NIL NIL NIL)(("TEXT" "HTML" ("CHARSET" "us-ascii") NIL NIL "7BIT" 20 1 NIL NIL NIL)("IMAGE" "JPEG" ("NAME" "IMG_0001.jpeg") NIL NIL "BASE64" 99 NIL ("INLINE" ("FILENAME" "IMG_0001.jpeg")) NIL) "MIXED" ("BOUNDARY" "C") NIL NIL) "ALTERNATIVE" ("BOUNDARY" "A") NIL NIL)"#;
        assert!(bodystructure_has_attachments(iphone));
        // plain text and alternative only
        assert!(!bodystructure_has_attachments(
            r#"BODYSTRUCTURE ("TEXT" "PLAIN" ("CHARSET" "utf-8") NIL NIL "QUOTED-PRINTABLE" 12 1 NIL NIL NIL)"#
        ));
        assert!(!bodystructure_has_attachments(
            r#"BODYSTRUCTURE (("TEXT" "PLAIN" ("CHARSET" "utf-8") NIL NIL "7BIT" 4 1 NIL NIL NIL)("TEXT" "HTML" ("CHARSET" "utf-8") NIL NIL "7BIT" 9 1 NIL NIL NIL) "ALTERNATIVE" ("BOUNDARY" "x") NIL NIL)"#
        ));
        // a signature alone is not an attachment
        let signed = r#"BODYSTRUCTURE (("TEXT" "PLAIN" ("CHARSET" "utf-8") NIL NIL "7BIT" 4 1 NIL NIL NIL)("APPLICATION" "PKCS7-SIGNATURE" ("NAME" "smime.p7s") NIL NIL "BASE64" 9 NIL ("ATTACHMENT" ("FILENAME" "smime.p7s")) NIL) "SIGNED" ("BOUNDARY" "s") NIL NIL)"#;
        assert!(!bodystructure_has_attachments(signed));
        // a Czech file name sent as a literal
        assert!(bodystructure_has_attachments(
            "BODYSTRUCTURE ((\"APPLICATION\" \"PDF\" (\"NAME\" {9}\r\nsmlouva.pdf) NIL"
        ));
    }

    #[test]
    fn login_name_uses_username_only_for_password_accounts() {
        let mut acct = AccountItem {
            id: "acc:eva@firma.cz".into(),
            provider: "custom".into(),
            display_name: "Eva".into(),
            email_address: "eva@firma.cz".into(),
            status: "active".into(),
            auth_method: "password".into(),
            imap_host: "mail.firma.cz".into(),
            imap_port: 993,
            imap_tls: "ssl_tls".into(),
            smtp_host: "mail.firma.cz".into(),
            smtp_port: 465,
            smtp_tls: "ssl_tls".into(),
            username: String::new(),
            incoming_protocol: String::new(),
        };
        assert_eq!(acct.login_name(), "eva@firma.cz", "empty user name means the address");
        acct.username = "  FIRMA\\eva  ".into();
        assert_eq!(acct.login_name(), "FIRMA\\eva");
        acct.auth_method = "oauth2".into();
        assert_eq!(acct.login_name(), "eva@firma.cz", "OAuth uses the grant identity");
        assert_eq!(clean_username("a\u{0}b"), "", "control characters are rejected");
        assert_eq!(clean_username(&"x".repeat(400)), "");
    }

    #[test]
    fn username_is_stored_updated_and_ignored_for_oauth() {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:eva@firma.cz", "email_address": "eva@firma.cz", "username": " eva.novakova ",
                "imap_host": "127.0.0.1", "imap_port": 993, "smtp_host": "127.0.0.1", "smtp_port": 465,
            }),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.created", 3000).expect("created");
        assert_eq!(evt.payload["imap_config"]["username"], "eva.novakova");
        assert_eq!(evt.payload["smtp_config"]["username"], "eva.novakova");
        let acct = core.accounts.lock().unwrap().get("acc:eva@firma.cz").cloned().unwrap();
        assert_eq!(acct.login_name(), "eva.novakova");

        core.execute(CommandDto::with_params(
            "account.update",
            serde_json::json!({"id": "acc:eva@firma.cz", "username": ""}),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "account.updated", 3000).expect("updated");
        assert_eq!(evt.payload["imap_config"]["username"], "");
        let acct = core.accounts.lock().unwrap().get("acc:eva@firma.cz").cloned().unwrap();
        assert_eq!(acct.login_name(), "eva@firma.cz");

        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:o@gmail.com", "email_address": "o@gmail.com", "auth_method": "oauth2",
                "username": "jiny", "imap_host": "127.0.0.1", "imap_port": 993,
                "smtp_host": "127.0.0.1", "smtp_port": 465,
            }),
        ))
        .unwrap();
        wait_for_event(&core, "account.reauth_required", 3000).expect("oauth without grant");
        let acct = core.accounts.lock().unwrap().get("acc:o@gmail.com").cloned().unwrap();
        assert_eq!(acct.username, "", "OAuth accounts never take a user name");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn register_only_and_sent_operations_never_fall_back_to_inbox() {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        for (id, sent) in [("acc:a@firma.cz", ""), ("acc:b@firma.cz", "Odeslan&AOE-")] {
            core.execute(CommandDto::with_params(
                "account.create",
                serde_json::json!({
                    "id": id, "email_address": id.trim_start_matches("acc:"), "register_only": true,
                    "known_folders": {"sent": sent},
                    "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
                }),
            ))
            .unwrap();
            let evt = wait_for_event(&core, "account.registered", 3000).expect("registered");
            assert_eq!(evt.payload["id"], id);
        }

        // Sent folder of account a is unknown: refuse instead of touching INBOX uid 5.
        core.execute(CommandDto::with_params(
            "message.mark_read",
            serde_json::json!({"message_id": "acc:a@firma.cz:SENT:5", "is_read": true}),
        ))
        .unwrap();
        let evt = wait_for_event(&core, "message.remote_update_failed", 3000).expect("refused");
        assert_eq!(evt.payload["message_key"], "folder.unknown_mailbox");

        // Account b knows its Sent folder; targeting resolves to it (and the right account).
        let (acct, mailbox, uid) = core.account_and_mailbox("acc:b@firma.cz:SENT:7").unwrap();
        assert_eq!((acct.id.as_str(), mailbox.as_str(), uid), ("acc:b@firma.cz", "Odeslan&AOE-", 7));
        let (acct, mailbox, _) = core.account_and_mailbox("acc:a@firma.cz:INBOX:3").unwrap();
        assert_eq!((acct.id.as_str(), mailbox.as_str()), ("acc:a@firma.cz", "INBOX"));
        // Legacy plain UID with two accounts: ambiguous, so nothing is guessed.
        assert!(core.account_and_mailbox("3").is_err());
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn eml_view_decodes_headers_and_lists_attachments_safely() {
        let raw = b"From: =?UTF-8?Q?Eva_Nov=C3=A1kov=C3=A1?= <eva@firma.cz>\r\nTo: jan@seznam.cz\r\n\
Subject: =?UTF-8?B?UMWZw61sb2hh?=\r\nDate: Thu, 19 Nov 2026 10:00:00 +0100\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
Dobr\xc3\xbd den\r\n--b\r\nContent-Type: application/pdf; name=\"../../faktura.pdf\"\r\n\
Content-Disposition: attachment; filename=\"../../faktura.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n--b--\r\n";
        let view = message_view_from_raw(raw);
        assert_eq!(view["sender"], "Eva Nováková <eva@firma.cz>");
        assert_eq!(view["subject"], "Příloha");
        assert!(view["body"].as_str().unwrap().contains("Dobrý den"));
        assert_eq!(view["attachments"][0]["size"], 4);

        let dir = tempfile::tempdir().unwrap();
        let parsed = parse_raw_mime(&String::from_utf8_lossy(raw));
        let saved = save_parsed_attachment(&parsed, 0, dir.path()).unwrap();
        assert!(saved.starts_with(dir.path()), "path traversal in the file name is neutralised");
        assert_eq!(std::fs::read(saved).unwrap(), b"%PDF");

        // Garbage never panics.
        let junk = message_view_from_raw(b"\xff\xfe\x00not a message");
        assert_eq!(junk["subject"], "");
    }

    #[test]
    fn fetched_headers_unfold_and_never_take_uid_from_header_text() {
        let (uid, size, flags) = parse_fetch_line(
            "* 3 FETCH (UID 41 FLAGS (\\Seen \\Flagged) RFC822.SIZE 2048 BODY[HEADER.FIELDS (SUBJECT)] {180}\r\n",
        );
        assert_eq!((uid, size), (Some(41), Some(2048)));
        assert_eq!(flags.unwrap(), vec!["\\Seen", "\\Flagged"]);
        assert_eq!(trailing_literal("... {180}\r\n"), Some(180));
        assert_eq!(trailing_literal("... {999999}\r\n"), None, "oversized header block refused");

        let block = b"Subject: =?UTF-8?Q?Pozv=C3=A1nka?= UID 5\r\nFrom: Eva <eva@firma.cz>\r\n\
References: <a@x.cz>\r\n <b@x.cz>\r\nIn-Reply-To: <b@x.cz>\r\nContent-Type: multipart/mixed;\r\n boundary=\"q\"\r\n\r\n)";
        let h = header_from_block(41, 7, 2048, vec![], block);
        assert_eq!(h.uid, 41, "UID text in the subject is ignored");
        assert_eq!(h.subject, "Pozvánka UID 5");
        assert_eq!(h.sender, "Eva <eva@firma.cz>");
        assert!(h.references.contains("<a@x.cz>") && h.references.contains("<b@x.cz>"), "folded header unfolded");
        assert_eq!(h.in_reply_to, "<b@x.cz>");
        assert!(h.content_type.starts_with("multipart/mixed"));

        let empty = header_from_block(1, 1, 10, vec![], b"garbage without colon\r\n");
        assert_eq!(empty.subject, "(Bez předmětu)");
    }

    fn listed(name: &str) -> DiscoveredFolder {
        DiscoveredFolder {
            remote_name: name.into(),
            special_use: None,
            display_name: name.into(),
            role: None,
            delimiter: Some("/".into()),
            selectable: true,
        }
    }

    #[test]
    fn all_folders_adds_every_other_selectable_folder_after_the_usual_ones() {
        let mut archive = listed("Archiv");
        archive.selectable = false; // \Noselect parent
        let folders =
            vec![listed("INBOX"), listed("Sent"), archive, listed("Archiv/2025"), listed("Trash"), listed("Projekty")];
        let taken = vec![
            ("INBOX".to_string(), imap_folders::ROLE_INBOX),
            ("Sent".to_string(), imap_folders::ROLE_SENT),
            ("Projekty".to_string(), imap_folders::ROLE_FOLDER), // open folder
        ];
        let names: Vec<String> = all_folder_targets(&folders, &taken).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["Archiv/2025", "Trash"], "LIST order, no INBOX, no \\Noselect, no duplicates");
    }

    #[test]
    fn renamed_folders_are_recognised_by_uidvalidity_only_when_unambiguous() {
        let opts = SyncOptions {
            known_names: ["INBOX", "Staré", "Projekty", "Prázdná"].iter().map(|s| s.to_string()).collect(),
            cached_folders: vec![("Staré".into(), 77), ("Projekty".into(), 5)],
            ..Default::default()
        };
        let folders = vec![listed("INBOX"), listed("Archiv"), listed("Projekty"), listed("Nová")];
        let mut asked = Vec::new();
        let renamed = detect_renames(&folders, &opts, |n| {
            asked.push(n.to_string());
            Some(if n == "Archiv" { 77 } else { 1 })
        });
        assert_eq!(renamed, vec![("Staré".to_string(), "Archiv".to_string())]);
        assert_eq!(asked, vec!["Archiv", "Nová"], "only folders new to us are asked");

        // Two candidates with the same UIDVALIDITY: ambiguous, so not a rename.
        let amb = detect_renames(&folders, &opts, |_| Some(77));
        assert!(amb.is_empty());
        // Nothing vanished: no STATUS at all.
        let mut calls = 0;
        let none = detect_renames(&[listed("INBOX"), listed("Staré"), listed("Projekty")], &opts, |_| {
            calls += 1;
            Some(1)
        });
        assert!(none.is_empty() && calls == 0);
    }

    #[test]
    fn sync_options_come_from_params_per_account() {
        let params = serde_json::json!({
            "extra_folders": {"acc-1": ["Projekty"]},
            "folder_inventory": {"acc-1": {"names": ["INBOX", "Projekty"], "cached": [{"name": "Projekty", "uidvalidity": 9}]}},
        });
        let o = SyncOptions::from_params(&params, "acc-1", None);
        assert_eq!(o.extra_folders, vec!["Projekty"]);
        assert_eq!(o.cached_folders, vec![("Projekty".to_string(), 9)]);
        assert!(SyncOptions::from_params(&params, "acc-2", None).extra_folders.is_empty());
        assert!(!o.all_folders, "off unless asked for");
        assert!(SyncOptions::from_params(&serde_json::json!({"all_folders": true}), "acc-1", None).all_folders);
        let sent = SyncOptions::from_params(&serde_json::json!({"role": "sent"}), "acc-1", None);
        assert!(sent.only_sent && sent.only_folder.is_none());
        assert!(!SyncOptions::from_params(&serde_json::json!({"role": "sent"}), "acc-1", Some("X".into())).only_sent);
    }

    #[test]
    fn eml_files_over_the_limit_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.eml");
        let f = std::fs::File::create(&path).unwrap();
        f.set_len(MAX_EML_BYTES + 1).unwrap();
        assert_eq!(read_eml_file(&path).unwrap_err().message_key, "eml.too_large");
        assert_eq!(read_eml_file(&dir.path().join("none.eml")).unwrap_err().message_key, "eml.not_found");
    }

    fn core_with_account(id: &str) -> EasyMailCore {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": id, "email_address": id.trim_start_matches("acc:"), "register_only": true,
                "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
            }),
        ))
        .unwrap();
        wait_for_event(&core, "account.registered", 3000).expect("registered");
        core
    }

    /// Regression (Fedora 43): after the main window closed, a sync blocked in
    /// a socket read kept the process alive with no window (dropping the
    /// runtime waits for blocking tasks without a limit).
    #[test]
    fn shutdown_returns_while_a_sync_is_blocked_on_a_silent_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((sock, _)) = listener.accept() {
                let _ = accepted_tx.send(());
                std::thread::sleep(std::time::Duration::from_secs(40)); // never answers
                drop(sock);
            }
        });
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:jan@seznam.cz", "email_address": "jan@seznam.cz", "register_only": true,
                "password": "Tajne-Heslo-123", "imap_host": "127.0.0.1", "imap_port": port,
                "smtp_host": "127.0.0.1", "smtp_port": 1,
            }),
        ))
        .unwrap();
        wait_for_event(&core, "account.registered", 3000).expect("registered");
        core.execute(CommandDto::with_params("sync.account", serde_json::json!({ "account_id": "acc:jan@seznam.cz" })))
            .unwrap();
        accepted_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the sync connected");

        let started = Instant::now();
        core.shutdown(300).unwrap();
        assert!(started.elapsed() < Duration::from_secs(3), "shutdown took {:?}", started.elapsed());
    }

    fn outgoing(account: &str, delay: u64) -> serde_json::Value {
        serde_json::json!({
            "account_id": account, "to": ["Eva <eva@firma.cz>"], "cc": [], "bcc": ["skryta@firma.cz"],
            "subject": "Nabídka", "body": "Dobrý den", "send_delay_seconds": delay,
            "in_reply_to": "<puvodni@firma.cz>", "references": "<puvodni@firma.cz>",
        })
    }

    #[test]
    fn enqueue_keeps_bcc_in_the_envelope_only_and_threading_headers() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        let item = core.enqueue_outbox(&outgoing("acc:jan@seznam.cz", 30), None).unwrap();
        assert_eq!(item.state, OutboxState::Queued);
        assert_eq!(item.recipients, vec!["eva@firma.cz", "skryta@firma.cz"]);
        let raw = String::from_utf8_lossy(&item.serialized_message);
        assert!(!raw.contains("skryta@firma.cz"), "Bcc never appears in the message bytes");
        assert!(raw.contains("In-Reply-To: <puvodni@firma.cz>"));
        assert!(raw.contains("References: <puvodni@firma.cz>"));
        assert_eq!(item.send_delay_seconds, 30);

        let listed = core.query(QueryDto::with_params("outbox.list", serde_json::json!({}))).unwrap();
        assert_eq!(listed[0]["status"], "QUEUED");
        assert!(listed[0].get("serialized_message").is_none(), "the UI never gets raw bytes");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn sent_mail_carries_the_account_sender_name_and_the_envelope_only_the_address() {
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": "acc:jan@seznam.cz", "email_address": "jan@seznam.cz", "display_name": "Jan Novák",
                "register_only": true, "imap_host": "127.0.0.1", "imap_port": 1, "smtp_host": "127.0.0.1", "smtp_port": 1,
            }),
        ))
        .unwrap();
        wait_for_event(&core, "account.registered", 3000).expect("registered");
        let item = core.enqueue_outbox(&outgoing("acc:jan@seznam.cz", 30), None).unwrap();
        let raw = String::from_utf8_lossy(&item.serialized_message);
        let from = raw.lines().find(|l| l.starts_with("From: ")).unwrap();
        assert!(from.ends_with(" <jan@seznam.cz>") && from.contains("=?UTF-8?B?"), "{from}");
        let name = from.trim_start_matches("From: ").split(" <").next().unwrap();
        assert_eq!(crate::mime::decode_rfc2047(name), "Jan Novák");
        assert_eq!(item.sender, "jan@seznam.cz", "SMTP envelope: address only");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn enqueue_rejects_unknown_account_missing_recipients_and_unreadable_attachments() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        assert!(core.enqueue_outbox(&outgoing("acc:nikdo@x.cz", 30), None).is_err());

        let mut none = outgoing("acc:jan@seznam.cz", 30);
        none["to"] = serde_json::json!([]);
        none["bcc"] = serde_json::json!([]);
        assert_eq!(core.enqueue_outbox(&none, None).unwrap_err().code, "SMTP_REJECTED");

        let mut missing_file = outgoing("acc:jan@seznam.cz", 30);
        missing_file["attachments"] = serde_json::json!([{
            "id": "a", "filename": "x.pdf", "content_type": "application/pdf", "size": 1,
            "file_path": "Z:/neexistuje/x.pdf"
        }]);
        assert_eq!(core.enqueue_outbox(&missing_file, None).unwrap_err().code, "ATTACHMENT_BLOCKED");

        let mut malformed = outgoing("acc:jan@seznam.cz", 30);
        malformed["attachments"] = serde_json::json!([{"filename": "x.pdf"}]);
        assert_eq!(core.enqueue_outbox(&malformed, None).unwrap_err().code, "ATTACHMENT_BLOCKED");

        assert!(core.outbox.list(None).is_empty(), "nothing was queued");
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn attachment_base64_is_rewrapped_to_mime_line_length() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        let mut msg = outgoing("acc:jan@seznam.cz", 30);
        let one_line = encode_base64_mime(&[7u8; 3000]).replace("\r\n", "");
        msg["attachments"] = serde_json::json!([{
            "id": "a", "filename": "data.bin", "content_type": "application/octet-stream",
            "size": 3000, "data_base64": one_line,
        }]);
        let item = core.enqueue_outbox(&msg, None).unwrap();
        let raw = String::from_utf8_lossy(&item.serialized_message);
        assert!(raw.lines().all(|l| l.len() <= 998), "RFC 5322 line limit");
        assert!(raw.contains("data.bin"));
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn send_without_credentials_fails_and_is_never_reported_sent() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        let id = core.enqueue_outbox(&outgoing("acc:jan@seznam.cz", 0), None).unwrap().id;
        let failed = wait_for_event(&core, "outbox.failed", 5000).expect("failure reported");
        assert_eq!(failed.payload["outbox_id"], id.as_str());
        assert_eq!(failed.payload["status"], "FAILED_PERMANENT", "no automatic retries without a credential");
        let item = core.outbox.get(&id).unwrap();
        assert_eq!(item.state, OutboxState::FailedPermanent);
        assert!(item.last_error.unwrap().contains("přihlášení"));
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn every_event_is_logged_with_safe_fields_only() {
        struct Capture(Mutex<Vec<String>>);
        impl logging::LogSink for Capture {
            fn write(&self, line: &str) {
                self.0.lock().unwrap().push(line.to_string());
            }
        }
        let sink = Arc::new(Capture(Mutex::new(Vec::new())));
        let core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.set_logger(Arc::new(logging::Logger::with_sink(logging::LogLevel::Info, sink.clone())));
        core.push_event(
            EventEnvelope::new("outbox.failed", Some("req-1".into()))
                .with_account_id("acc:jan.novak@firma.cz")
                .with_payload(serde_json::json!({
                    "status": "FAILED_PERMANENT", "code": "SMTP_REJECTED", "subject": "Tajná nabídka",
                    "last_error": "550 jan.novak@firma.cz unknown", "to": ["eva@firma.cz"],
                })),
        );
        let lines = sink.0.lock().unwrap().clone();
        assert_eq!(lines.len(), 1);
        let rec: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(rec["severity"], "error");
        assert_eq!(rec["component"], "outbox");
        assert_eq!(rec["event_code"], "outbox.failed");
        assert_eq!(rec["correlation_id"], "req-1");
        assert_eq!(rec["params"]["code"], "SMTP_REJECTED");
        assert_eq!(rec["params"]["account"], "acc:j…@firma.cz");
        for secret in ["Tajná", "jan.novak", "eva@", "550 ", "unknown"] {
            // "550 ": the server text, not digits of the timestamp
            assert!(!lines[0].contains(secret), "{secret} leaked: {}", lines[0]);
        }
        // The event still reaches the UI.
        assert_eq!(core.poll_events(10, 0).len(), 1);
    }

    #[test]
    fn batched_source_fetch_keeps_order_and_reports_per_message() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        let ids: Vec<String> = ["acc:jan@seznam.cz:INBOX:5", "bez-uid", "acc:jan@seznam.cz:INBOX:6"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let res = core.fetch_message_sources(&ids);
        assert_eq!(
            res.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ids.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert_eq!(res[1].1.as_ref().unwrap_err().message_key, "message.invalid_uid");
        // No credential here: the one INBOX group fails once, for both of its messages.
        assert_eq!(res[0].1.as_ref().unwrap_err().code, res[2].1.as_ref().unwrap_err().code);
        core.set_offline(true).unwrap();
        assert!(
            core.fetch_message_sources(&ids).iter().all(|(_, r)| r.as_ref().unwrap_err().message_key == "app.offline")
        );
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn offline_mode_blocks_network_and_keeps_mail_queued_until_online() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        core.set_offline(true).unwrap();
        let err = core.execute(CommandDto::with_params("sync.all", serde_json::json!({}))).unwrap_err();
        assert_eq!((err.code.as_str(), err.message_key.as_str()), ("NETWORK_UNAVAILABLE", "app.offline"));
        assert_eq!(core.fetch_message_source("acc:jan@seznam.cz:INBOX:1").unwrap_err().message_key, "app.offline");

        let id = core.enqueue_outbox(&outgoing("acc:jan@seznam.cz", 0), None).unwrap().id;
        assert!(wait_for_event(&core, "outbox.sending", 800).is_none(), "nothing is transmitted offline");
        assert_eq!(core.outbox.get(&id).unwrap().state, OutboxState::Queued);

        core.set_offline(false).unwrap();
        // Online again: the queued message is attempted (and fails here: no credential).
        let failed = wait_for_event(&core, "outbox.failed", 5000).expect("sent after going online");
        assert_eq!(failed.payload["outbox_id"], id.as_str());
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn undo_send_cancels_inside_the_window_and_the_message_is_never_sent() {
        let mut core = core_with_account("acc:jan@seznam.cz");
        let id = core.enqueue_outbox(&outgoing("acc:jan@seznam.cz", 1), None).unwrap().id;
        core.execute(CommandDto::with_params("outbox.cancel_send", serde_json::json!({"outbox_id": id}))).unwrap();
        assert!(wait_for_event(&core, "outbox.sending", 2500).is_none(), "no transmission after cancel");
        assert_eq!(core.outbox.get(&id).unwrap().state, OutboxState::Cancelled);
        // Cancelling again (too late / wrong state) is an error, not a silent success.
        assert!(
            core.execute(CommandDto::with_params("outbox.cancel_send", serde_json::json!({"outbox_id": id}))).is_err()
        );
        core.shutdown(1000).unwrap();
    }
}
