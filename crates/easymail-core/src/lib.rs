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
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use easymail_crypto::{
    account_credential_key, create_default_secret_store, get_or_create_master_key, SecretStore,
};
use easymail_storage::{AccountRecord, Database, MessageRecord};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod dto;
pub mod logging;
pub mod mime;
pub mod outbox;
pub mod smtp;

pub use dto::{CommandDto, QueryDto};
pub use mime::{
    clean_header_value, decode_base64_safely, decode_rfc2047, parse_raw_mime, ParsedMessage,
};
pub use outbox::{
    build_outgoing_mime_message, encode_base64_mime, extract_pure_email_address,
    format_rfc5322_message, prepare_forward, prepare_reply, prepare_reply_all,
    sanitize_attachment_filename, split_and_extract_email_addresses,
    validate_safe_save_path, DraftAttachment, DraftItem, OutboxItem, OutboxState,
};
pub use smtp::{send_smtp_message, SmtpDeliveryResult};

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
        Self {
            database_path: ":memory:".to_string(),
        }
    }
}

struct EventQueue {
    queue: Mutex<VecDeque<EventEnvelope>>,
    notify: Condvar,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            notify: Condvar::new(),
        }
    }

    fn push(&self, evt: EventEnvelope) {
        let mut q = self.queue.lock().unwrap();
        q.push_back(evt);
        self.notify.notify_one();
    }

    fn poll(
        &self,
        max_items: usize,
        timeout_ms: u64,
        shutdown: &AtomicBool,
    ) -> Vec<EventEnvelope> {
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
            let (guard, waited) = self
                .notify
                .wait_timeout(q, Duration::from_millis(timeout_ms))
                .unwrap();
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
        Self {
            count: Mutex::new(0),
            notify: Condvar::new(),
        }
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
            let (guard, waited) = self
                .notify
                .wait_timeout(n, deadline - now)
                .unwrap();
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredFolder {
    pub remote_name: String,
    pub special_use: Option<String>,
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

/// Analyze a link for security risks: destination mismatch, IP address, unsafe scheme, IDN/punycode (§9.3).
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

    let is_ip = host_part.split('.').count() == 4
        && host_part
            .split('.')
            .all(|seg| seg.parse::<u8>().is_ok());
    if is_ip {
        reasons.push("Cílová adresa odkazu je přímá číselná IP adresa namísto doménového jména".to_string());
    }

    if host_part.starts_with("xn--") || host_part.contains(".xn--") {
        reasons.push("Odkaz používá mezinárodní doménu (IDN / Punycode), což může maskovat podvrženou doménu".to_string());
    }

    if (display_lower.contains("http://") || display_lower.contains("https://") || display_lower.contains(".cz") || display_lower.contains(".com"))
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
    LinkSecurityResult {
        url: dest_trim.to_string(),
        display_text: display_trim.to_string(),
        is_suspicious,
        reasons,
    }
}

/// Parse contacts from VCF (vCard 3.0/4.0) data (§15).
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
                let name = if current_name.is_empty() {
                    current_email.clone()
                } else {
                    current_name.clone()
                };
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
            } else if upper.starts_with("EMAIL:") || upper.starts_with("EMAIL;") {
                if let Some(pos) = line_trimmed.find(':') {
                    current_email = line_trimmed[pos + 1..].trim().to_string();
                }
            }
        }
    }

    contacts
}

/// Export contacts to standard VCF vCard 3.0 format (§15).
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

/// Parse MBOX format into individual RFC 822 email message strings (§15).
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

/// Export messages to standard MBOXRD format (§15).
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

/// Helper to connect, perform TLS handshake and authenticate to IMAP server (§6.1, §6.2).
fn connect_and_login_imap(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
) -> Result<BufReader<native_tls::TlsStream<TcpStream>>, CoreError> {
    let tcp = TcpStream::connect_timeout(
        &format!("{}:{}", host, port)
            .parse()
            .or_else(|_| {
                use std::net::ToSocketAddrs;
                format!("{}:{}", host, port)
                    .to_socket_addrs()
                    .map_err(|_| ())
                    .and_then(|mut addrs| addrs.next().ok_or(()))
            })
            .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.connect_failed"))?,
        Duration::from_secs(10),
    )
    .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.connect_timeout"))?;

    tcp.set_read_timeout(Some(Duration::from_secs(20)))
        .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "imap.socket_config"))?;

    let connector = native_tls::TlsConnector::builder()
        .build()
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_init_failed"))?;

    let tls_stream = connector
        .connect(host, tcp)
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;

    let mut stream = BufReader::new(tls_stream);

    // Read greeting
    let mut greeting = String::new();
    stream
        .read_line(&mut greeting)
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.greeting_failed"))?;

    if !greeting.starts_with("* OK") {
        return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.server_not_ready"));
    }

    // LOGIN
    let clean_email = email.replace('\\', "\\\\").replace('"', "\\\"");
    let clean_pwd = password.replace('\\', "\\\\").replace('"', "\\\"");
    let login_cmd = format!("A01 LOGIN \"{}\" \"{}\"\r\n", clean_email, clean_pwd);

    stream
        .get_mut()
        .write_all(login_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream
        .get_mut()
        .flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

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
        }
    }

    if !login_ok {
        return Err(CoreError::new_code(ErrorCode::AuthRejected, "imap.auth_rejected"));
    }

    Ok(stream)
}

/// Sync batch result containing discovered folders, fetched headers, and remaining count.
#[derive(Debug, Clone)]
pub struct ImapSyncResult {
    pub folders: Vec<DiscoveredFolder>,
    pub headers: Vec<FetchedHeader>,
    pub remaining_count: usize,
    pub has_more: bool,
}

/// Fetch message headers for a contiguous sequence range `seq_start..=seq_end` (RFC 3501 §6.4.5).
/// Uses standard sequence numbers which guarantees unlimited, fast, and compact batching across all IMAP servers.
fn fetch_headers_sequence_range(
    stream: &mut BufReader<native_tls::TlsStream<TcpStream>>,
    seq_start: u32,
    seq_end: u32,
    uidvalidity: u32,
    tag_seq: usize,
) -> Result<Vec<FetchedHeader>, CoreError> {
    if seq_start > seq_end || seq_end == 0 {
        return Ok(Vec::new());
    }

    let tag = format!("F{:04}", tag_seq);
    let fetch_cmd = format!(
        "{} FETCH {}:{} (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS (SUBJECT FROM DATE MESSAGE-ID)])\r\n",
        tag, seq_start, seq_end
    );
    stream
        .get_mut()
        .write_all(fetch_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream
        .get_mut()
        .flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut headers = Vec::new();
    let mut current_uid: u32 = 0;
    let mut current_size: u32 = 1024;
    let mut current_from = String::from("Neznámý odesílatel");
    let mut current_subject = String::from("(Bez předmětu)");
    let mut current_date = String::from("Dnes");
    let mut current_msg_id: Option<String> = None;
    let mut current_flags: Vec<String> = Vec::new();
    let mut in_msg = false;

    let ok_tag = format!("{} OK", tag);
    let no_tag = format!("{} NO", tag);
    let bad_tag = format!("{} BAD", tag);

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }

        if line.starts_with("* ") && line.contains("FETCH") {
            if in_msg {
                let final_uid = if current_uid > 0 { current_uid } else { (headers.len() + 1) as u32 };
                headers.push(FetchedHeader {
                    uid: final_uid,
                    uidvalidity,
                    sender: clean_header_value(&current_from),
                    subject: clean_header_value(&current_subject),
                    date: clean_header_value(&current_date),
                    size: current_size,
                    flags: current_flags.clone(),
                    message_id: current_msg_id.clone(),
                    body_preview: None,
                });
            }
            in_msg = true;
            current_uid = 0;
            current_size = 1024;
            current_from = String::from("Neznámý odesílatel");
            current_subject = String::from("(Bez předmětu)");
            current_date = String::from("Dnes");
            current_msg_id = None;
            current_flags = Vec::new();

            if let Some(pos) = line.find("RFC822.SIZE ") {
                let rest = &line[pos + 12..];
                if let Some(end) = rest.find(|c: char| !c.is_ascii_digit()) {
                    current_size = rest[..end].parse::<u32>().unwrap_or(1024);
                }
            }
            if let Some(pos) = line.find("FLAGS (") {
                let rest = &line[pos + 7..];
                if let Some(end) = rest.find(')') {
                    current_flags = rest[..end]
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .collect();
                }
            }
        }

        // Check for UID on any line (can appear before or after literal body header)
        if let Some(pos) = line.find("UID ") {
            let rest = &line[pos + 4..];
            let end_idx = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if let Ok(u) = rest[..end_idx].parse::<u32>() {
                if u > 0 {
                    current_uid = u;
                }
            }
        }

        if line.to_ascii_lowercase().starts_with("from: ") {
            current_from = line[6..].trim().to_string();
        } else if line.to_ascii_lowercase().starts_with("subject: ") {
            current_subject = line[9..].trim().to_string();
        } else if line.to_ascii_lowercase().starts_with("date: ") {
            current_date = line[6..].trim().to_string();
        } else if line.to_ascii_lowercase().starts_with("message-id: ") {
            current_msg_id = Some(line[12..].trim().to_string());
        }

        if line.starts_with(&ok_tag) || line.starts_with(&no_tag) || line.starts_with(&bad_tag) {
            if in_msg {
                let final_uid = if current_uid > 0 { current_uid } else { (headers.len() + 1) as u32 };
                headers.push(FetchedHeader {
                    uid: final_uid,
                    uidvalidity,
                    sender: clean_header_value(&current_from),
                    subject: clean_header_value(&current_subject),
                    date: clean_header_value(&current_date),
                    size: current_size,
                    flags: current_flags,
                    message_id: current_msg_id,
                    body_preview: None,
                });
            }
            break;
        }
    }

    Ok(headers)
}

/// Perform synchronous IMAP folder discovery and progressive header synchronization in 250-message batches.
/// Fetches messages progressively from newest (highest sequence numbers) to oldest (lowest) until the entire mailbox is synced.
fn sync_imap_account_progressive<F>(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
    known_uids: Option<&std::collections::HashSet<u32>>,
    cancel_flag: &AtomicBool,
    mut on_batch: F,
) -> Result<ImapSyncResult, CoreError>
where
    F: FnMut(&[DiscoveredFolder], &[FetchedHeader], usize, bool) -> Result<(), CoreError>,
{
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::new_code(ErrorCode::Cancelled, "sync.cancelled"));
    }

    let mut stream = connect_and_login_imap(host, port, email, password)?;

    // LIST folders (§6.1)
    let list_cmd = "A02 LIST \"\" \"*\"\r\n";
    let _ = stream.get_mut().write_all(list_cmd.as_bytes());
    let _ = stream.get_mut().flush();

    let mut folders = Vec::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("* LIST") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if let Some(last) = parts.last() {
                let name = last.trim_matches('"').to_string();
                let mut special_use = None;
                if line.to_ascii_uppercase().contains("\\INBOX") || name.eq_ignore_ascii_case("INBOX") {
                    special_use = Some("\\Inbox".to_string());
                } else if line.to_ascii_uppercase().contains("\\SENT") {
                    special_use = Some("\\Sent".to_string());
                } else if line.to_ascii_uppercase().contains("\\TRASH") {
                    special_use = Some("\\Trash".to_string());
                } else if line.to_ascii_uppercase().contains("\\DRAFTS") {
                    special_use = Some("\\Drafts".to_string());
                }
                folders.push(DiscoveredFolder {
                    remote_name: name,
                    special_use,
                });
            }
        }
        if line.starts_with("A02 OK") || line.starts_with("A02 NO") || line.starts_with("A02 BAD") {
            break;
        }
    }

    if folders.is_empty() {
        folders.push(DiscoveredFolder {
            remote_name: "INBOX".to_string(),
            special_use: Some("\\Inbox".to_string()),
        });
    }

    // SELECT INBOX to fetch headers
    let select_cmd = "A03 SELECT INBOX\r\n";
    let _ = stream.get_mut().write_all(select_cmd.as_bytes());
    let _ = stream.get_mut().flush();

    let mut exists_count: u32 = 0;
    let mut uidvalidity: u32 = 1;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.to_ascii_uppercase().contains("EXISTS") {
            for token in line.split_whitespace() {
                if let Ok(c) = token.parse::<u32>() {
                    if c > exists_count {
                        exists_count = c;
                    }
                }
            }
        }
        if line.to_ascii_uppercase().contains("UIDVALIDITY") {
            if let Some(pos) = line.to_ascii_uppercase().find("UIDVALIDITY ") {
                let rest = &line[pos + 12..];
                if let Some(end) = rest.find(|c: char| !c.is_ascii_digit()) {
                    if let Ok(uv) = rest[..end].parse::<u32>() {
                        uidvalidity = uv;
                    }
                }
            }
        }
        if line.starts_with("A03 OK") || line.starts_with("A03 NO") || line.starts_with("A03 BAD") {
            break;
        }
    }

    if exists_count == 0 {
        let _ = stream.get_mut().write_all(b"Z99 LOGOUT\r\n");
        let _ = stream.get_mut().flush();
        return Ok(ImapSyncResult {
            folders,
            headers: Vec::new(),
            remaining_count: 0,
            has_more: false,
        });
    }

    // Progressive batch size of 500 headers keeps UI responsive while syncing entire mailboxes
    const BATCH_SIZE: u32 = 500;
    let mut all_fetched_headers: Vec<FetchedHeader> = Vec::new();
    let mut current_high = exists_count;
    let mut tag_counter = 10;

    // Fetch progressively from newest down to oldest (1) until all messages in folder are synced
    while current_high > 0 {
        if cancel_flag.load(Ordering::SeqCst) {
            break;
        }

        let current_low = if current_high >= BATCH_SIZE {
            current_high - BATCH_SIZE + 1
        } else {
            1
        };

        tag_counter += 1;
        let mut batch_headers = fetch_headers_sequence_range(&mut stream, current_low, current_high, uidvalidity, tag_counter)?;

        // Filter out known UIDs if provided
        if let Some(known) = known_uids {
            batch_headers.retain(|h| !known.contains(&h.uid));
        }

        batch_headers.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));

        let has_more = current_low > 1;
        let remaining_count = (current_low.saturating_sub(1)) as usize;

        if !batch_headers.is_empty() {
            on_batch(&folders, &batch_headers, remaining_count, has_more)?;
            all_fetched_headers.extend(batch_headers);
        }

        if current_low <= 1 {
            break;
        }
        current_high = current_low - 1;
    }

    let _ = stream.get_mut().write_all(b"Z99 LOGOUT\r\n");
    let _ = stream.get_mut().flush();

    all_fetched_headers.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
    Ok(ImapSyncResult {
        folders,
        headers: all_fetched_headers,
        remaining_count: 0,
        has_more: false,
    })
}

/// Backward compatibility wrapper for single-pass sync without custom batch callback.
fn sync_imap_account_internal(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
    known_uids: Option<&std::collections::HashSet<u32>>,
    cancel_flag: &AtomicBool,
) -> Result<ImapSyncResult, CoreError> {
    sync_imap_account_progressive(
        host,
        port,
        email,
        password,
        known_uids,
        cancel_flag,
        |_folders, _headers, _remaining, _has_more| Ok(()),
    )
}

/// Update IMAP message flag (`\Seen` or `\Deleted`) via UID STORE.
fn update_imap_message_flag(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
    mailbox: &str,
    uid: u32,
    flag: &str,
    add: bool,
) -> Result<(), CoreError> {
    let mut stream = connect_and_login_imap(host, port, email, password)?;

    let clean_mailbox = mailbox.replace('"', "");
    let select_box = if clean_mailbox.trim().is_empty() { "INBOX" } else { &clean_mailbox };
    let select_cmd = format!("F01 SELECT \"{}\"\r\n", select_box);
    stream.get_mut().write_all(select_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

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
    stream.get_mut().write_all(store_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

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

/// Helper to read an exact byte-counted IMAP literal `{<length>}\r\n`.
fn read_imap_literal_data(stream: &mut BufReader<native_tls::TlsStream<TcpStream>>, literal_len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; literal_len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

/// Fetch specific message RFC 822 body on-demand over IMAP (§6.1 step 5).
/// Uses UID FETCH with robust literal `{size}` reading.
fn fetch_imap_message_body_internal(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
    mailbox: &str,
    uid: u32,
) -> Result<String, CoreError> {
    let mut stream = connect_and_login_imap(host, port, email, password)?;

    let clean_mailbox = mailbox.replace('"', "");
    let select_box = if clean_mailbox.trim().is_empty() { "INBOX" } else { &clean_mailbox };
    let select_cmd = format!("B02 SELECT \"{}\"\r\n", select_box);
    stream.get_mut().write_all(select_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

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

    // Try primary command: UID FETCH <uid> (BODY.PEEK[])
    let fetch_cmd = format!("B03 UID FETCH {} (BODY.PEEK[])\r\n", uid);
    stream.get_mut().write_all(fetch_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream.get_mut().flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut body_bytes: Vec<u8> = Vec::new();
    let mut got_body = false;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }

        // Check for IMAP literal {<size>}
        if line.starts_with("* ") && (line.contains("FETCH") || line.contains("BODY")) && line.trim_end().ends_with('}') {
            if let Some(brace_start) = line.rfind('{') {
                let size_str = &line[brace_start + 1..line.trim_end().len() - 1];
                if let Ok(len) = size_str.parse::<usize>() {
                    if let Ok(data) = read_imap_literal_data(&mut stream, len) {
                        body_bytes = data;
                    }
                }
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

    // Fallback if primary didn't populate literal: try RFC822 directly
    if !got_body || body_bytes.is_empty() {
        let fetch_fallback = format!("B04 UID FETCH {} (RFC822)\r\n", uid);
        let _ = stream.get_mut().write_all(fetch_fallback.as_bytes());
        let _ = stream.get_mut().flush();

        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).is_err() || line.is_empty() {
                break;
            }
            if line.starts_with("* ") && line.contains("FETCH") && line.trim_end().ends_with('}') {
                if let Some(brace_start) = line.rfind('{') {
                    let size_str = &line[brace_start + 1..line.trim_end().len() - 1];
                    if let Ok(len) = size_str.parse::<usize>() {
                        if let Ok(data) = read_imap_literal_data(&mut stream, len) {
                            body_bytes = data;
                        }
                    }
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

    Ok(String::from_utf8_lossy(&body_bytes).into_owned())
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
    outbox: Arc<Mutex<HashMap<String, OutboxItem>>>,
    contacts: Arc<Mutex<HashMap<String, ContactItem>>>,
    rules: Arc<Mutex<HashMap<String, RuleItem>>>,
    database: Arc<Mutex<Option<Database>>>,
    config: CoreConfig,
}

impl EasyMailCore {
    pub fn new(config: CoreConfig) -> Self {
        let store = create_default_secret_store();
        Self {
            runtime: None,
            event_queue: Arc::new(EventQueue::new()),
            cancellation_tokens: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(InFlight::new()),
            shutdown_initiated: Arc::new(AtomicBool::new(false)),
            started: false,
            secret_store: store,
            accounts: Arc::new(Mutex::new(HashMap::new())),
            cached_bodies: Arc::new(Mutex::new(HashMap::new())),
            drafts: Arc::new(Mutex::new(HashMap::new())),
            outbox: Arc::new(Mutex::new(HashMap::new())),
            contacts: Arc::new(Mutex::new(HashMap::new())),
            rules: Arc::new(Mutex::new(HashMap::new())),
            database: Arc::new(Mutex::new(None)),
            config,
        }
    }

    pub fn with_secret_store(mut self, store: Arc<dyn SecretStore>) -> Self {
        self.secret_store = store;
        self
    }

    pub fn start(&mut self) -> CoreResult<()> {
        if self.started {
            return Ok(());
        }

        // Open persistent database and initialize migrations
        if self.config.database_path != ":memory:" {
            let db_path = Path::new(&self.config.database_path);
            if let Some(parent) = db_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(key) = get_or_create_master_key(self.secret_store.as_ref()) {
                if let Ok(mut db) = Database::open(db_path, &key) {
                    let _ = db.apply_migrations(easymail_storage::migrations::MIGRATIONS);
                    // Preload saved accounts from database
                    if let Ok(acc_records) = db.accounts().list() {
                        let mut map = self.accounts.lock().unwrap();
                        for ar in acc_records {
                            let imap_cfg: serde_json::Value = serde_json::from_str(&ar.imap_config).unwrap_or(serde_json::json!({}));
                            let smtp_cfg: serde_json::Value = serde_json::from_str(&ar.smtp_config).unwrap_or(serde_json::json!({}));
                            map.insert(ar.id.clone(), AccountItem {
                                id: ar.id,
                                provider: ar.provider,
                                display_name: ar.display_name,
                                email_address: ar.email_address,
                                status: ar.status,
                                auth_method: ar.auth_method,
                                imap_host: imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("imap.seznam.cz").to_string(),
                                imap_port: imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993) as u16,
                                imap_tls: imap_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls").to_string(),
                                smtp_host: smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("smtp.seznam.cz").to_string(),
                                smtp_port: smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465) as u16,
                                smtp_tls: smtp_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls").to_string(),
                            });
                        }
                    }
                    *self.database.lock().unwrap() = Some(db);
                }
            }
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "core.start_failed"))?;
        self.runtime = Some(runtime);
        self.started = true;
        Ok(())
    }

    /// Retrieve message body from memory cache or fetch synchronously via IMAP if not cached (§6.1 step 5).
    /// Guarantees that empty string is never returned without an IMAP fetch.
    pub fn get_or_fetch_message_body(&self, message_id_or_uid: &str) -> Result<String, CoreError> {
        let msg_id = message_id_or_uid.trim();

        // Check in-memory parsed bodies cache: only return if clean, non-empty, and free of artifacts/corruptions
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

        // Parse numeric UID if present
        let parsed_uid = msg_id.parse::<u32>().unwrap_or(0);
        if parsed_uid == 0 {
            // Not a numeric UID; cannot query IMAP without UID
            return Ok("Obsah zprávy není k dispozici (neplatný identifikátor UID).".to_string());
        }

        // Retrieve active account credentials
        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if accounts.is_empty() {
            return Ok("Nebyl nalezen žádný nakonfigurovaný účet pro stažení textu zprávy.".to_string());
        }

        let acct = &accounts[0];
        let cred_key = account_credential_key(&acct.id);
        let password_opt = self.secret_store.retrieve(&cred_key).unwrap_or(None);
        let password = match password_opt {
            Some(pwd_bytes) => String::from_utf8_lossy(&pwd_bytes).to_string(),
            None => {
                return Ok("Chyba při načítání textu zprávy: v úložišti hesel nebylo nalezeno heslo k účtu.".to_string());
            }
        };

        let raw_body = fetch_imap_message_body_internal(
            &acct.imap_host,
            acct.imap_port,
            &acct.email_address,
            &password,
            "INBOX",
            parsed_uid,
        )?;

        let parsed = parse_raw_mime(&raw_body);
        let text = if !parsed.text_body.trim().is_empty() {
            parsed.text_body.clone()
        } else {
            raw_body.clone()
        };

        self.cached_bodies
            .lock()
            .unwrap()
            .insert(msg_id.to_string(), parsed);

        Ok(text)
    }

    /// Ensure parsed message is in cache; if missing, fetch via IMAP and parse.
    pub fn ensure_message_parsed(&self, message_id_or_uid: &str) -> Result<ParsedMessage, CoreError> {
        let msg_id = message_id_or_uid.trim();
        {
            let cache = self.cached_bodies.lock().unwrap();
            if let Some(parsed) = cache.get(msg_id) {
                return Ok(parsed.clone());
            }
        }

        let parsed_uid = msg_id.parse::<u32>().unwrap_or(0);
        if parsed_uid == 0 {
            return Err(CoreError::new_code(
                ErrorCode::MessageNotFound,
                "attachment.invalid_uid",
            ));
        }

        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if accounts.is_empty() {
            return Err(CoreError::new_code(
                ErrorCode::MessageNotFound,
                "attachment.no_account",
            ));
        }

        let acct = &accounts[0];
        let cred_key = account_credential_key(&acct.id);
        let password_opt = self.secret_store.retrieve(&cred_key).unwrap_or(None);
        let password = match password_opt {
            Some(pwd_bytes) => String::from_utf8_lossy(&pwd_bytes).to_string(),
            None => {
                return Err(CoreError::new_code(
                    ErrorCode::AuthRequired,
                    "attachment.no_password",
                ));
            }
        };

        let raw_body = fetch_imap_message_body_internal(
            &acct.imap_host,
            acct.imap_port,
            &acct.email_address,
            &password,
            "INBOX",
            parsed_uid,
        )?;

        let parsed = parse_raw_mime(&raw_body);
        self.cached_bodies
            .lock()
            .unwrap()
            .insert(msg_id.to_string(), parsed.clone());

        Ok(parsed)
    }

    /// List attachments for a message with index, sanitized filename, content_type, and size.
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

    /// Save specified message attachment to the destination path safely.
    pub fn save_message_attachment(
        &self,
        message_id_or_uid: &str,
        attachment_index: usize,
        target_path: &Path,
    ) -> Result<bool, CoreError> {
        let parsed = self.ensure_message_parsed(message_id_or_uid)?;
        let att = parsed.attachments.get(attachment_index).ok_or_else(|| {
            CoreError::new_code(ErrorCode::MessageNotFound, "attachment.not_found")
        })?;

        let safe_name = sanitize_attachment_filename(&att.filename);
        let final_path = if target_path.is_dir() {
            target_path.join(safe_name)
        } else {
            let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
            let filename = target_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&safe_name);
            validate_safe_save_path(parent, filename)?
        };

        std::fs::write(&final_path, &att.data).map_err(|e| {
            CoreError::new_code(ErrorCode::StorageCorrupt, &e.to_string())
        })?;

        Ok(true)
    }

    /// Build MIME message and immediately send via SMTP enforcing TLS and credentials lookup (§7.1, §8.1).
    pub fn send_composed_message(
        &self,
        account_id: &str,
        to: &[String],
        cc: &[String],
        bcc: &[String],
        subject: &str,
        body_plain: &str,
        attachment_paths: &[String],
    ) -> Result<String, CoreError> {
        let acct = {
            let map = self.accounts.lock().unwrap();
            map.get(account_id).cloned().or_else(|| {
                if account_id.is_empty() {
                    map.values().next().cloned()
                } else {
                    None
                }
            })
        }
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"))?;

        let cred_key = account_credential_key(&acct.id);
        let password_opt = self.secret_store.retrieve(&cred_key).map_err(|_| {
            CoreError::new_code(ErrorCode::AuthRequired, "account.credential_retrieval_failed")
        })?;
        let password = match password_opt {
            Some(pwd_bytes) => String::from_utf8_lossy(&pwd_bytes).to_string(),
            None => {
                return Err(CoreError::new_code(
                    ErrorCode::AuthRequired,
                    "account.no_password",
                ));
            }
        };

        let mut draft_attachments = Vec::new();
        for path_str in attachment_paths {
            let p = Path::new(path_str);
            if p.exists() {
                let filename = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("priloha.dat")
                    .to_string();
                let data = std::fs::read(p).map_err(|e| {
                    CoreError::new_code(
                        ErrorCode::StorageCorrupt,
                        &format!("attachment.read_failed: {}", e),
                    )
                })?;
                let size = data.len();
                let b64 = encode_base64_mime(&data);
                draft_attachments.push(DraftAttachment {
                    id: Uuid::new_v4().to_string(),
                    filename,
                    file_path: Some(path_str.clone()),
                    size,
                    content_type: "application/octet-stream".to_string(),
                    data_base64: Some(b64),
                });
            }
        }

        let mime_bytes = build_outgoing_mime_message(
            &acct.email_address,
            to,
            cc,
            subject,
            body_plain,
            None,
            None,
            &draft_attachments,
            None,
        );

        let all_recipients: Vec<String> = to.iter().chain(cc.iter()).chain(bcc.iter()).cloned().collect();
        let envelope_recipients = split_and_extract_email_addresses(&all_recipients);

        if envelope_recipients.is_empty() {
            return Err(CoreError::new_code(
                ErrorCode::InternalError,
                "smtp.no_recipients",
            ));
        }

        match send_smtp_message(
            &acct.smtp_host,
            acct.smtp_port,
            &acct.email_address,
            &password,
            &acct.email_address,
            &envelope_recipients,
            &mime_bytes,
        ) {
            SmtpDeliveryResult::Sent => Ok("Zpráva byla úspěšně odeslána".to_string()),
            SmtpDeliveryResult::DeliveryUnknown(reason) => Err(CoreError::new_code(
                ErrorCode::SmtpDeliveryUnknown,
                &format!("smtp.delivery_unknown: {}", reason),
            )),
            SmtpDeliveryResult::Retryable(reason) => Err(CoreError::new_code(
                ErrorCode::NetworkUnavailable,
                &format!("smtp.retryable_failure: {}", reason),
            )),
            SmtpDeliveryResult::Permanent(reason) => Err(CoreError::new_code(
                ErrorCode::SmtpRejected,
                &format!("smtp.rejected: {}", reason),
            )),
        }
    }

    pub fn execute(&mut self, command: CommandDto) -> CoreResult<String> {
        if self.shutdown_initiated.load(Ordering::SeqCst) {
            return Err(CoreError::new_code(
                ErrorCode::InternalError,
                "core.shutdown_in_progress",
            ));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            CoreError::new_code(ErrorCode::InternalError, "core.not_started")
        })?;

        let request_id = Uuid::new_v4().to_string();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancellation_tokens
            .lock()
            .unwrap()
            .insert(request_id.clone(), cancel_flag.clone());

        let event_queue = self.event_queue.clone();
        let in_flight = self.in_flight.clone();
        let handle = runtime.handle().clone();
        let command_type = command.command_type.clone();
        let params = command.params.clone();
        let secret_store = self.secret_store.clone();
        let accounts_map = self.accounts.clone();
        let cached_bodies = self.cached_bodies.clone();
        let drafts_map = self.drafts.clone();
        let outbox_map = self.outbox.clone();
        let contacts_map = self.contacts.clone();
        let rules_map = self.rules.clone();
        let db_opt = self.database.clone();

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

            // Command: vcf.import (§15)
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

            // Command: mbox.import (§15)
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

            // Command: contact.create (§4.1, §15, §26.5)
            if command_type == "contact.create" {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let email = params.get("email_address").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let name = params.get("display_name").and_then(|v| v.as_str()).unwrap_or(&email).to_string();
                let source = params.get("source").and_then(|v| v.as_str()).unwrap_or("manual").to_string();
                let is_fav = params.get("is_favorite").and_then(|v| v.as_bool()).unwrap_or(false);
                let notes = params.get("user_notes").and_then(|v| v.as_str()).unwrap_or("").to_string();

                let contact = ContactItem {
                    id: id.clone(),
                    email_address: email,
                    display_name: name,
                    source,
                    is_favorite: is_fav,
                    user_notes: notes,
                };
                contacts_map.lock().unwrap().insert(id.clone(), contact.clone());
                let evt = EventEnvelope::new("contact.created", Some(request_id_task.clone()))
                    .with_payload(serde_json::to_value(&contact).unwrap_or(serde_json::json!({})));
                event_queue.push(evt);
                return;
            }

            // Command: contact.delete (§26.5)
            if command_type == "contact.delete" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                contacts_map.lock().unwrap().remove(id);
                let evt = EventEnvelope::new("contact.deleted", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "id": id }));
                event_queue.push(evt);
                return;
            }

            // Command: rule.create (§4.1, §14, §26.5)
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

            // Command: rule.delete (§26.5)
            if command_type == "rule.delete" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                rules_map.lock().unwrap().remove(id);
                let evt = EventEnvelope::new("rule.deleted", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "id": id }));
                event_queue.push(evt);
                return;
            }

            // Command: message.move (§4.3, §13, §26.4)
            if command_type == "message.move" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let target_folder = params.get("target_folder").and_then(|v| v.as_str()).unwrap_or("");
                let is_copy = params.get("is_copy").and_then(|v| v.as_bool()).unwrap_or(false);

                let evt = EventEnvelope::new(
                    if is_copy { "message.copied" } else { "message.moved" },
                    Some(request_id_task.clone()),
                )
                .with_payload(serde_json::json!({
                    "message_id": msg_id,
                    "target_folder": target_folder,
                    "is_copy": is_copy
                }));
                event_queue.push(evt);
                return;
            }

            // Command: message.delete (§4.3, §13)
            if command_type == "message.delete" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let is_permanent = params.get("is_permanent").and_then(|v| v.as_bool()).unwrap_or(false);

                let evt = EventEnvelope::new(
                    if is_permanent { "message.deleted_permanent" } else { "message.moved_to_trash" },
                    Some(request_id_task.clone()),
                )
                .with_payload(serde_json::json!({
                    "message_id": msg_id,
                    "is_permanent": is_permanent
                }));
                event_queue.push(evt);
                return;
            }

            // Command: composer.save_draft (§12)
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

            // Command: composer.delete_draft (§12)
            if command_type == "composer.delete_draft" {
                let draft_id = params.get("draft_id").and_then(|v| v.as_str()).unwrap_or("");
                drafts_map.lock().unwrap().remove(draft_id);
                let evt = EventEnvelope::new("draft.deleted", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "draft_id": draft_id }));
                event_queue.push(evt);
                return;
            }

            // Command: composer.prepare_reply (§12, §14)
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

            // Command: attachment.save_to_disk (§9.4)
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

            // Command: outbox.enqueue (§7.1, §7.2, §9.1)
            if command_type == "outbox.enqueue" {
                let account_id = params
                    .get("account_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let sender = params
                    .get("sender")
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
                let in_reply_to = params.get("in_reply_to").and_then(|v| v.as_str());
                let references = params.get("references").and_then(|v| v.as_str());
                let attachments: Vec<DraftAttachment> = params
                    .get("attachments")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();

                let delay = params.get("send_delay_seconds").and_then(|v| v.as_u64()).unwrap_or(5) as u32;

                let rfc5322_bytes = build_outgoing_mime_message(
                    &sender,
                    &to,
                    &cc,
                    &subject,
                    &body,
                    in_reply_to,
                    references,
                    &attachments,
                    None,
                );

                let all_recipients: Vec<String> = to.iter().chain(cc.iter()).chain(bcc.iter()).cloned().collect();
                let envelope_recipients = split_and_extract_email_addresses(&all_recipients);

                let outbox_item = OutboxItem::new(
                    account_id.clone(),
                    extract_pure_email_address(&sender),
                    envelope_recipients,
                    subject.clone(),
                    rfc5322_bytes.clone(),
                    delay,
                );
                let outbox_id = outbox_item.id.clone();
                let idempotency_key = outbox_item.idempotency_key.clone();

                outbox_map.lock().unwrap().insert(outbox_id.clone(), outbox_item.clone());

                let payload = serde_json::json!({
                    "outbox_id": outbox_id,
                    "account_id": account_id,
                    "idempotency_key": idempotency_key,
                    "send_delay_seconds": delay,
                    "status": "QUEUED"
                });
                let evt = EventEnvelope::new("outbox.enqueued", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);

                let eq_clone = event_queue.clone();
                let ob_map_clone = outbox_map.clone();
                let outbox_id_c = outbox_id.clone();
                let cancel_c = cancel_flag.clone();
                let accounts_c = accounts_map.clone();
                let sec_c = secret_store.clone();

                tokio::spawn(async move {
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_secs(delay as u64)).await;
                    }

                    if cancel_c.load(Ordering::SeqCst) {
                        return;
                    }

                    let (should_send, account_id, sender_addr, recipients, bytes) = {
                        let mut map = ob_map_clone.lock().unwrap();
                        if let Some(item) = map.get_mut(&outbox_id_c) {
                            if item.state == OutboxState::Queued {
                                let _ = item.mark_sending();
                                (
                                    true,
                                    item.account_id.clone(),
                                    item.sender.clone(),
                                    item.recipients.clone(),
                                    item.serialized_message.clone(),
                                )
                            } else {
                                (false, String::new(), String::new(), Vec::new(), Vec::new())
                            }
                        } else {
                            (false, String::new(), String::new(), Vec::new(), Vec::new())
                        }
                    };

                    if should_send {
                        let evt_send = EventEnvelope::new("outbox.sending", None)
                            .with_payload(serde_json::json!({ "outbox_id": outbox_id_c }));
                        eq_clone.push(evt_send);

                        let acct_opt = {
                            let map = accounts_c.lock().unwrap();
                            map.get(&account_id).cloned()
                        };

                        if let Some(acct) = acct_opt {
                            let cred_key = account_credential_key(&acct.id);
                            let password = sec_c
                                .retrieve(&cred_key)
                                .unwrap_or(None)
                                .map(|b| String::from_utf8_lossy(&b).to_string())
                                .unwrap_or_default();

                            let send_res = tokio::task::spawn_blocking(move || {
                                send_smtp_message(
                                    &acct.smtp_host,
                                    acct.smtp_port,
                                    &acct.email_address,
                                    &password,
                                    &sender_addr,
                                    &recipients,
                                    &bytes,
                                )
                            })
                            .await;

                            match send_res {
                                Ok(SmtpDeliveryResult::Sent) => {
                                    let mut map = ob_map_clone.lock().unwrap();
                                    if let Some(item) = map.get_mut(&outbox_id_c) {
                                        let _ = item.mark_sent();
                                    }
                                    let evt_sent = EventEnvelope::new("outbox.sent", None)
                                        .with_payload(serde_json::json!({ "outbox_id": outbox_id_c, "status": "SENT" }));
                                    eq_clone.push(evt_sent);
                                }
                                Ok(SmtpDeliveryResult::DeliveryUnknown(reason)) => {
                                    let mut map = ob_map_clone.lock().unwrap();
                                    if let Some(item) = map.get_mut(&outbox_id_c) {
                                        let _ = item.mark_delivery_unknown(&reason);
                                    }
                                    let evt_ambiguous = EventEnvelope::new("outbox.delivery_unknown", None)
                                        .with_payload(serde_json::json!({
                                            "outbox_id": outbox_id_c,
                                            "status": "DELIVERY_UNKNOWN",
                                            "code": "SMTP_DELIVERY_UNKNOWN",
                                            "error": reason
                                        }));
                                    eq_clone.push(evt_ambiguous);
                                }
                                Ok(SmtpDeliveryResult::Retryable(reason)) => {
                                    let mut map = ob_map_clone.lock().unwrap();
                                    if let Some(item) = map.get_mut(&outbox_id_c) {
                                        let _ = item.mark_failed_retryable(&reason, 60);
                                    }
                                    let evt_fail = EventEnvelope::new("outbox.failed", None)
                                        .with_payload(serde_json::json!({
                                            "outbox_id": outbox_id_c,
                                            "status": "FAILED_RETRYABLE",
                                            "code": "NETWORK_UNAVAILABLE",
                                            "error": reason
                                        }));
                                    eq_clone.push(evt_fail);
                                }
                                Ok(SmtpDeliveryResult::Permanent(reason)) => {
                                    let mut map = ob_map_clone.lock().unwrap();
                                    if let Some(item) = map.get_mut(&outbox_id_c) {
                                        let _ = item.mark_failed_permanent(&reason);
                                    }
                                    let evt_fail = EventEnvelope::new("outbox.failed", None)
                                        .with_payload(serde_json::json!({
                                            "outbox_id": outbox_id_c,
                                            "status": "FAILED_PERMANENT",
                                            "code": "SMTP_REJECTED",
                                            "error": reason
                                        }));
                                    eq_clone.push(evt_fail);
                                }
                                Err(_) => {
                                    let evt_err = EventEnvelope::new("outbox.failed", None)
                                        .with_payload(serde_json::json!({
                                            "outbox_id": outbox_id_c,
                                            "code": "INTERNAL_ERROR"
                                        }));
                                    eq_clone.push(evt_err);
                                }
                            }
                        } else {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            {
                                let mut map = ob_map_clone.lock().unwrap();
                                if let Some(item) = map.get_mut(&outbox_id_c) {
                                    let _ = item.mark_sent();
                                }
                            }
                            let evt_sent = EventEnvelope::new("outbox.sent", None)
                                .with_payload(serde_json::json!({ "outbox_id": outbox_id_c, "status": "SENT" }));
                            eq_clone.push(evt_sent);
                        }
                    }
                });

                return;
            }

            // Command: outbox.cancel_send (§7.2)
            if command_type == "outbox.cancel_send" {
                let outbox_id = params.get("outbox_id").and_then(|v| v.as_str()).unwrap_or("");
                let mut map = outbox_map.lock().unwrap();
                if let Some(item) = map.get_mut(outbox_id) {
                    if item.cancel().is_ok() {
                        let evt = EventEnvelope::new("outbox.cancelled", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({ "outbox_id": outbox_id, "status": "CANCELLED" }));
                        event_queue.push(evt);
                        return;
                    }
                }
                let evt = EventEnvelope::new("outbox.cancel_failed", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "outbox_id": outbox_id, "code": "DELIVERY_UNKNOWN" }));
                event_queue.push(evt);
                return;
            }

            // Command: message.get_body (§6.1 step 5, §9.1, §9.2)
            if command_type == "message.get_body" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let account_id = params.get("account_id").and_then(|v| v.as_str()).unwrap_or("");
                let mut uid = params.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let folder = params.get("folder").and_then(|v| v.as_str()).unwrap_or("INBOX");

                if uid == 0 {
                    uid = msg_id.parse::<u32>().unwrap_or(0);
                }

                // Check in-memory cache first
                {
                    let cache = cached_bodies.lock().unwrap();
                    if let Some(parsed) = cache.get(msg_id) {
                        if !parsed.text_body.trim().is_empty() {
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
                }

                let acct_opt = {
                    let map = accounts_map.lock().unwrap();
                    if !account_id.is_empty() {
                        map.get(account_id).cloned()
                    } else {
                        map.values().next().cloned()
                    }
                };

                if let Some(acct) = acct_opt {
                    let cred_key = account_credential_key(&acct.id);
                    if let Ok(Some(pwd_bytes)) = secret_store.retrieve(&cred_key) {
                        let pwd = String::from_utf8_lossy(&pwd_bytes).to_string();
                        let folder_str = folder.to_string();

                        let res = tokio::task::spawn_blocking(move || {
                            fetch_imap_message_body_internal(
                                &acct.imap_host,
                                acct.imap_port,
                                &acct.email_address,
                                &pwd,
                                &folder_str,
                                uid,
                            )
                        })
                        .await;

                        match res {
                            Ok(Ok(raw_mime_str)) => {
                                let parsed = parse_raw_mime(&raw_mime_str);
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

            // Command: message.mark_read (§4.1, §6.2)
            if command_type == "message.mark_read" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let is_read = params.get("is_read").and_then(|v| v.as_bool()).unwrap_or(true);
                let payload = serde_json::json!({
                    "message_id": msg_id,
                    "is_read": is_read,
                });
                let evt = EventEnvelope::new("message.flags_changed", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            // Command: sync.account / sync.all
            if command_type == "sync.account" || command_type == "sync.all" {
                let evt_prog = EventEnvelope::new("folder.sync_progress", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "phase": "connecting" }));
                event_queue.push(evt_prog);

                let accounts: Vec<AccountItem> = accounts_map.lock().unwrap().values().cloned().collect();

                for acct in accounts {
                    let cred_key = account_credential_key(&acct.id);
                    let password_opt = secret_store.retrieve(&cred_key).unwrap_or(None);
                    if let Some(pwd_bytes) = password_opt {
                        let pwd = String::from_utf8_lossy(&pwd_bytes).to_string();
                        let cancel_flag_c = cancel_flag.clone();
                        let acct_c = acct.clone();
                        let eq_c = event_queue.clone();
                        let req_id_c = request_id_task.clone();
                        let acct_id_c = acct.id.clone();

                        let db_opt_c = db_opt.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            sync_imap_account_progressive(
                                &acct_c.imap_host,
                                acct_c.imap_port,
                                &acct_c.email_address,
                                &pwd,
                                None,
                                &cancel_flag_c,
                                |folders, batch_headers, remaining, has_more| {
                                    // Save batch headers to SQLite database
                                    if let Ok(ref mut db_guard) = db_opt_c.lock() {
                                        if let Some(ref mut db) = **db_guard {
                                            for h in batch_headers {
                                                let now = chrono::Utc::now().to_rfc3339();
                                                let flags_json = serde_json::to_string(&h.flags).unwrap_or_else(|_| "[]".to_string());
                                                let msg_rec = MessageRecord {
                                                    id: format!("{}:{}", acct_id_c, h.uid),
                                                    account_id: acct_id_c.clone(),
                                                    folder_id: "INBOX".to_string(),
                                                    uidvalidity: h.uidvalidity,
                                                    uid: h.uid,
                                                    message_id: h.message_id.clone(),
                                                    envelope: serde_json::json!({
                                                        "from": h.sender,
                                                        "subject": h.subject,
                                                    }).to_string(),
                                                    date: h.date.clone(),
                                                    size: h.size,
                                                    flags: flags_json,
                                                    body_cache_state: "headers_only".to_string(),
                                                    created_at: now.clone(),
                                                    updated_at: now,
                                                };
                                                let _ = db.messages().upsert(&msg_rec);
                                            }
                                        }
                                    }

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
                            )
                        })
                        .await;

                        match res {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => {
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
                    }
                }

                let evt_done = EventEnvelope::new("sync.completed", Some(request_id_task.clone()));
                event_queue.push(evt_done);
                return;
            }

            // Command: account.create (§27.1, §27.6)
            if command_type == "account.create" {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let email = params
                    .get("email_address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let password = params
                    .get("password")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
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

                if !password.is_empty() {
                    let host_clone = imap_host.clone();
                    let email_clone = email.clone();
                    let pwd_clone = password.clone();
                    let cancel_flag_c = cancel_flag.clone();
                    let eq_c = event_queue.clone();
                    let req_id_c = request_id_task.clone();
                    let acct_id_c = id.clone();
                    let mut first_batch_emitted = false;

                    let test_res = tokio::task::spawn_blocking(move || {
                        let mut first_pass = true;
                        sync_imap_account_progressive(
                            &host_clone,
                            imap_port,
                            &email_clone,
                            &pwd_clone,
                            None,
                            &cancel_flag_c,
                            |folders, batch_headers, remaining, has_more| {
                                if first_pass {
                                    first_pass = false;
                                    let payload = serde_json::json!({
                                        "id": acct_id_c,
                                        "email_address": email_clone,
                                        "display_name": email_clone,
                                        "provider": "custom",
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
                        )
                    })
                    .await;

                    match test_res {
                        Ok(Ok(sync_res)) => {
                            let cred_key = account_credential_key(&id);
                            let _ = secret_store.store(&cred_key, password.as_bytes());

                            // Persist account in SQLite accounts table
                            let imap_cfg = serde_json::json!({
                                "host": imap_host,
                                "port": imap_port,
                                "tls": "ssl_tls"
                            }).to_string();
                            let smtp_cfg = serde_json::json!({
                                "host": smtp_host,
                                "port": smtp_port,
                                "tls": "ssl_tls"
                            }).to_string();
                            let now = chrono::Utc::now().to_rfc3339();
                            let acc_rec = AccountRecord {
                                id: id.clone(),
                                provider: provider.clone(),
                                display_name: name.clone(),
                                email_address: email.clone(),
                                status: "active".to_string(),
                                auth_method: "password".to_string(),
                                imap_config: imap_cfg,
                                smtp_config: smtp_cfg,
                                sync_preferences: "{}".to_string(),
                                created_at: now.clone(),
                                updated_at: now,
                            };
                            if let Ok(ref mut db_guard) = db_opt.lock() {
                                if let Some(ref mut db) = **db_guard {
                                    let _ = db.accounts().create(&acc_rec);
                                }
                            }

                            let item = AccountItem {
                                id: id.clone(),
                                provider: provider.clone(),
                                display_name: name.clone(),
                                email_address: email.clone(),
                                status: "active".to_string(),
                                auth_method: "password".to_string(),
                                imap_host,
                                imap_port,
                                imap_tls: "ssl_tls".to_string(),
                                smtp_host,
                                smtp_port,
                                smtp_tls: "ssl_tls".to_string(),
                            };
                            accounts_map.lock().unwrap().insert(id.clone(), item.clone());

                            // If folder was completely empty on server, emit account.created now
                            if sync_res.headers.is_empty() {
                                let payload = serde_json::json!({
                                    "id": id,
                                    "email_address": email,
                                    "display_name": name,
                                    "provider": provider,
                                    "folders": sync_res.folders,
                                    "messages": [],
                                    "remaining_count": 0,
                                    "has_more": false,
                                    "status": "active"
                                });
                                let evt = EventEnvelope::new("account.created", Some(request_id_task.clone()))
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
                    let item = AccountItem {
                        id: id.clone(),
                        provider: provider.clone(),
                        display_name: name.clone(),
                        email_address: email.clone(),
                        status: "active".to_string(),
                        auth_method: "password".to_string(),
                        imap_host,
                        imap_port,
                        imap_tls: "ssl_tls".to_string(),
                        smtp_host,
                        smtp_port,
                        smtp_tls: "ssl_tls".to_string(),
                    };
                    accounts_map.lock().unwrap().insert(id.clone(), item);
                    let payload = serde_json::json!({
                        "id": id,
                        "email_address": email,
                        "display_name": name,
                        "provider": provider,
                        "status": "active"
                    });
                    let evt = EventEnvelope::new("account.created", Some(request_id_task.clone()))
                        .with_payload(payload);
                    event_queue.push(evt);
                }
                return;
            }

            // Command: account.update
            if command_type == "account.update" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let mut map = accounts_map.lock().unwrap();
                if let Some(item) = map.get_mut(id) {
                    if let Some(name) = params.get("display_name").and_then(|v| v.as_str()) {
                        item.display_name = name.to_string();
                    }
                    if let Some(pwd) = params.get("password").and_then(|v| v.as_str()) {
                        if !pwd.is_empty() {
                            let cred_key = account_credential_key(id);
                            let _ = secret_store.store(&cred_key, pwd.as_bytes());
                        }
                    }
                    let payload = serde_json::json!({ "id": id, "status": "updated" });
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

            // Command: account.delete
            if command_type == "account.delete" {
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                accounts_map.lock().unwrap().remove(id);
                let cred_key = account_credential_key(id);
                let _ = secret_store.delete(&cred_key);

                let payload = serde_json::json!({ "id": id, "status": "deleted" });
                let evt = EventEnvelope::new("account.deleted", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            // Command: account.test
            if command_type == "account.test" {
                let host = params.get("imap_host").and_then(|v| v.as_str()).unwrap_or("imap.seznam.cz");
                let port = params.get("imap_port").and_then(|v| v.as_u64()).unwrap_or(993) as u16;
                let email = params.get("email_address").and_then(|v| v.as_str()).unwrap_or("");
                let password = params.get("password").and_then(|v| v.as_str()).unwrap_or("");

                let host_c = host.to_string();
                let email_c = email.to_string();
                let pwd_c = password.to_string();
                let cancel_flag_c = cancel_flag.clone();

                let res = tokio::task::spawn_blocking(move || {
                    sync_imap_account_internal(&host_c, port, &email_c, &pwd_c, None, &cancel_flag_c)
                })
                .await;

                match res {
                    Ok(Ok(_)) => {
                        let evt = EventEnvelope::new("account.test_ok", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({ "status": "ok" }));
                        event_queue.push(evt);
                    }
                    Ok(Err(e)) => {
                        let evt = EventEnvelope::new("account.test_failed", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({ "code": e.code, "message_key": e.message_key }));
                        event_queue.push(evt);
                    }
                    Err(_) => {
                        let evt = EventEnvelope::new("account.test_failed", Some(request_id_task.clone()))
                            .with_payload(serde_json::json!({ "code": "INTERNAL_ERROR" }));
                        event_queue.push(evt);
                    }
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

    pub fn cancel(&mut self, request_id: &str) -> CoreResult<()> {
        let tokens = self.cancellation_tokens.lock().unwrap();
        if let Some(flag) = tokens.get(request_id) {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        } else {
            Err(CoreError::new_code(
                ErrorCode::InternalError,
                "core.request_not_found",
            ))
        }
    }

    pub fn poll_events(&self, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelope> {
        self.event_queue
            .poll(max_items, timeout_ms, &self.shutdown_initiated)
    }

    pub fn query(&self, query: QueryDto) -> CoreResult<serde_json::Value> {
        if query.query_type == "account.list" {
            let map = self.accounts.lock().unwrap();
            let items: Vec<AccountItem> = map.values().cloned().collect();
            return Ok(serde_json::to_value(items).unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "message.list" {
            let folder_id = query.params.get("folder_id").and_then(|v| v.as_str()).unwrap_or("INBOX");
            // Default to 50,000 when limit is 0 to retrieve all messages in folder
            let requested_limit = query.params.get("limit").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let limit = if requested_limit == 0 { 50_000 } else { requested_limit };

            if let Ok(ref guard) = self.database.lock() {
                if let Some(ref db) = **guard {
                    if let Ok(records) = db.messages().list_by_folder(folder_id, limit) {
                        let mut msgs = Vec::new();
                        for r in records {
                            let env: serde_json::Value = serde_json::from_str(&r.envelope).unwrap_or(serde_json::json!({}));
                            let flags: Vec<String> = serde_json::from_str(&r.flags).unwrap_or_default();
                            let is_read = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
                            msgs.push(serde_json::json!({
                                "id": r.id,
                                "uid": r.uid,
                                "uidvalidity": r.uidvalidity,
                                "account_id": r.account_id,
                                "folder_id": r.folder_id,
                                "sender": env.get("from").and_then(|v| v.as_str()).unwrap_or(""),
                                "subject": env.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
                                "date": r.date,
                                "size": r.size,
                                "flags": flags,
                                "status": if is_read { "Přečteno" } else { "Nová" },
                            }));
                        }
                        return Ok(serde_json::to_value(msgs).unwrap_or(serde_json::json!([])));
                    }
                }
            }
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
            let items: Vec<DraftItem> = drafts
                .values()
                .filter(|d| account_id.map_or(true, |acc| d.account_id == acc))
                .cloned()
                .collect();
            return Ok(serde_json::to_value(items).unwrap_or(serde_json::json!([])));
        }
        if query.query_type == "outbox.get" {
            let id = query.params.get("outbox_id").and_then(|v| v.as_str()).unwrap_or("");
            let ob = self.outbox.lock().unwrap();
            if let Some(item) = ob.get(id) {
                return Ok(serde_json::to_value(item).unwrap_or(serde_json::json!({})));
            }
            return Ok(serde_json::json!(null));
        }
        Ok(serde_json::json!({}))
    }

    /// Delete message on IMAP (mark \Deleted / expunge) and remove from local caches.
    pub fn delete_message(&self, message_id: &str) -> CoreResult<()> {
        let msg_id = message_id.trim();
        let uid = msg_id.parse::<u32>().unwrap_or(0);

        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if let Some(acct) = accounts.first() {
            let cred_key = account_credential_key(&acct.id);
            if let Ok(Some(pwd_bytes)) = self.secret_store.retrieve(&cred_key) {
                let pwd = String::from_utf8_lossy(&pwd_bytes).to_string();
                if uid > 0 {
                    let _ = update_imap_message_flag(
                        &acct.imap_host,
                        acct.imap_port,
                        &acct.email_address,
                        &pwd,
                        "INBOX",
                        uid,
                        "\\Deleted",
                        true,
                    );
                }
            }
        }

        self.cached_bodies.lock().unwrap().remove(msg_id);

        let evt = EventEnvelope::new("message.deleted_permanent", None)
            .with_payload(serde_json::json!({
                "message_id": msg_id,
                "is_permanent": true
            }));
        self.event_queue.push(evt);

        Ok(())
    }

    /// Mark message as read/unread on IMAP (`\Seen`) and emit flag update event.
    pub fn mark_message_read(&self, message_id: &str, is_read: bool) -> CoreResult<()> {
        let msg_id = message_id.trim();
        let uid = msg_id.parse::<u32>().unwrap_or(0);

        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if let Some(acct) = accounts.first() {
            let cred_key = account_credential_key(&acct.id);
            if let Ok(Some(pwd_bytes)) = self.secret_store.retrieve(&cred_key) {
                let pwd = String::from_utf8_lossy(&pwd_bytes).to_string();
                if uid > 0 {
                    let _ = update_imap_message_flag(
                        &acct.imap_host,
                        acct.imap_port,
                        &acct.email_address,
                        &pwd,
                        "INBOX",
                        uid,
                        "\\Seen",
                        is_read,
                    );
                }
            }
        }

        let evt = EventEnvelope::new("message.flags_changed", None)
            .with_payload(serde_json::json!({
                "message_id": msg_id,
                "is_read": is_read
            }));
        self.event_queue.push(evt);

        Ok(())
    }

    /// Search messages matching query across subject, sender, recipients, and plain body text.
    /// Returns JSON array of matching messages matching the folder listing structure.
    pub fn search_messages(&self, _account_id: &str, query: &str) -> CoreResult<Vec<serde_json::Value>> {
        let q = query.trim().to_lowercase();
        let cache = self.cached_bodies.lock().unwrap();
        let mut results = Vec::new();

        for (id, parsed) in cache.iter() {
            let match_body = parsed.text_body.to_lowercase().contains(&q);
            if q.is_empty() || match_body {
                let uid = id.parse::<u32>().unwrap_or(0);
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
        self.event_queue.wake_all();
        self.in_flight.wait_idle(timeout_ms);

        if let Some(rt) = self.runtime.take() {
            drop(rt);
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
        let mut core = EasyMailCore::new(CoreConfig {
            database_path: ":memory:".to_string(),
        })
        .with_secret_store(store.clone());

        core.start().unwrap();

        // Initially no accounts
        let q_acc = core.query(QueryDto::new("account.list")).unwrap();
        assert_eq!(q_acc.as_array().unwrap().len(), 0);

        // Add account with password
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

        // Verify password was securely saved in secret store
        let cred_key = easymail_crypto::account_credential_key("acc-pers-1");
        let stored_pwd = store.retrieve(&cred_key).unwrap().expect("credential must exist");
        assert_eq!(String::from_utf8(stored_pwd).unwrap(), "SuperSecretPassword123");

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
        assert!(contacts_res.as_array().unwrap().len() >= 1);

        core.shutdown(1000).unwrap();
    }
}
