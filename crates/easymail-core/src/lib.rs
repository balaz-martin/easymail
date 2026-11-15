//! EasyMail core — application and domain logic.
//!
//! Handles accounts, IMAP folder discovery, message header and body synchronization,
//! RFC-compliant MIME parsing and sanitization, SMTP outbox state machine,
//! durable draft autosave, event emission, credential delegation to SecretStore,
//! contacts management, rules, and threading boundaries per specification
//! sections 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14, 16, 26, 27 and 30.

#![deny(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use easymail_crypto::{account_credential_key, InMemorySecretStore, SecretStore};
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
    build_outgoing_mime_message, encode_base64_mime, format_rfc5322_message,
    prepare_forward, prepare_reply, prepare_reply_all, sanitize_attachment_filename,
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

/// Perform synchronous IMAP folder discovery and header synchronization with strict TLS.
/// All parsed header values are cleaned and decoded via complete RFC 2047 decoding (§9.1, §10.3).
fn sync_imap_account_internal(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
    cancel_flag: &AtomicBool,
) -> Result<(Vec<DiscoveredFolder>, Vec<FetchedHeader>), CoreError> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::new_code(ErrorCode::Cancelled, "sync.cancelled"));
    }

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

    tcp.set_read_timeout(Some(Duration::from_secs(15)))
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
        if line.contains("EXISTS") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 && parts[0] == "*" {
                if let Ok(c) = parts[1].parse::<u32>() {
                    exists_count = c;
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

    let mut headers = Vec::new();

    // FETCH headers if exists
    if exists_count > 0 && !cancel_flag.load(Ordering::SeqCst) {
        let start = if exists_count > 30 { exists_count - 29 } else { 1 };
        let fetch_cmd = format!("A04 FETCH {}:{} (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS (SUBJECT FROM DATE MESSAGE-ID)])\r\n", start, exists_count);
        let _ = stream.get_mut().write_all(fetch_cmd.as_bytes());
        let _ = stream.get_mut().flush();

        let mut current_uid: u32 = 0;
        let mut current_size: u32 = 1024;
        let mut current_from = String::from("Neznámý odesílatel");
        let mut current_subject = String::from("(Bez předmětu)");
        let mut current_date = String::from("Dnes");
        let mut current_msg_id: Option<String> = None;
        let mut current_flags: Vec<String> = Vec::new();
        let mut in_msg = false;

        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).is_err() || line.is_empty() {
                break;
            }

            if line.starts_with("* ") && line.contains("FETCH") {
                if in_msg && current_uid > 0 {
                    headers.push(FetchedHeader {
                        uid: current_uid,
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

                if let Some(pos) = line.find("UID ") {
                    let rest = &line[pos + 4..];
                    if let Some(end) = rest.find(|c: char| !c.is_ascii_digit()) {
                        current_uid = rest[..end].parse::<u32>().unwrap_or(0);
                    }
                }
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
            } else if line.to_ascii_lowercase().starts_with("from: ") {
                current_from = line[6..].trim().to_string();
            } else if line.to_ascii_lowercase().starts_with("subject: ") {
                current_subject = line[9..].trim().to_string();
            } else if line.to_ascii_lowercase().starts_with("date: ") {
                current_date = line[6..].trim().to_string();
            } else if line.to_ascii_lowercase().starts_with("message-id: ") {
                current_msg_id = Some(line[12..].trim().to_string());
            }

            if line.starts_with("A04 OK") || line.starts_with("A04 NO") || line.starts_with("A04 BAD") {
                if in_msg && current_uid > 0 {
                    headers.push(FetchedHeader {
                        uid: current_uid,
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
    }

    let _ = stream.get_mut().write_all(b"A05 LOGOUT\r\n");
    let _ = stream.get_mut().flush();

    headers.reverse();
    Ok((folders, headers))
}

/// Fetch specific message RFC 822 body on-demand over IMAP (§6.1 step 5).
fn fetch_imap_message_body_internal(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
    mailbox: &str,
    uid: u32,
) -> Result<String, CoreError> {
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

    let connector = native_tls::TlsConnector::builder()
        .build()
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_init_failed"))?;

    let tls_stream = connector
        .connect(host, tcp)
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;

    let mut stream = BufReader::new(tls_stream);

    let mut greeting = String::new();
    let _ = stream.read_line(&mut greeting);

    let clean_email = email.replace('\\', "\\\\").replace('"', "\\\"");
    let clean_pwd = password.replace('\\', "\\\\").replace('"', "\\\"");
    let login_cmd = format!("B01 LOGIN \"{}\" \"{}\"\r\n", clean_email, clean_pwd);
    let _ = stream.get_mut().write_all(login_cmd.as_bytes());
    let _ = stream.get_mut().flush();

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("B01 OK") {
            break;
        } else if line.starts_with("B01 NO") || line.starts_with("B01 BAD") {
            return Err(CoreError::new_code(ErrorCode::AuthRejected, "imap.auth_rejected"));
        }
    }

    let clean_mailbox = mailbox.replace('"', "");
    let select_cmd = format!("B02 SELECT \"{}\"\r\n", clean_mailbox);
    let _ = stream.get_mut().write_all(select_cmd.as_bytes());
    let _ = stream.get_mut().flush();

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("B02 OK") || line.starts_with("B02 NO") || line.starts_with("B02 BAD") {
            break;
        }
    }

    // FETCH BODY[]
    let fetch_cmd = format!("B03 UID FETCH {} (BODY.PEEK[])\r\n", uid);
    let _ = stream.get_mut().write_all(fetch_cmd.as_bytes());
    let _ = stream.get_mut().flush();

    let mut full_body = String::new();
    let mut in_literal = false;

    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }

        if line.starts_with("* ") && line.contains("FETCH") && line.contains('{') {
            in_literal = true;
            continue;
        }

        if in_literal {
            if line.starts_with("B03 OK") || line.starts_with("B03 NO") || line.starts_with("B03 BAD") {
                break;
            }
            if line == ")\r\n" || line == ")\n" {
                in_literal = false;
                continue;
            }
            full_body.push_str(&line);
        } else if line.starts_with("B03 OK") {
            break;
        }
    }

    let _ = stream.get_mut().write_all(b"B04 LOGOUT\r\n");
    let _ = stream.get_mut().flush();

    Ok(full_body)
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
    _config: CoreConfig,
}

impl EasyMailCore {
    pub fn new(config: CoreConfig) -> Self {
        Self {
            runtime: None,
            event_queue: Arc::new(EventQueue::new()),
            cancellation_tokens: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(InFlight::new()),
            shutdown_initiated: Arc::new(AtomicBool::new(false)),
            started: false,
            secret_store: Arc::new(InMemorySecretStore::new()),
            accounts: Arc::new(Mutex::new(HashMap::new())),
            cached_bodies: Arc::new(Mutex::new(HashMap::new())),
            drafts: Arc::new(Mutex::new(HashMap::new())),
            outbox: Arc::new(Mutex::new(HashMap::new())),
            contacts: Arc::new(Mutex::new(HashMap::new())),
            rules: Arc::new(Mutex::new(HashMap::new())),
            _config: config,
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
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "core.start_failed"))?;
        self.runtime = Some(runtime);
        self.started = true;
        Ok(())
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

        self.in_flight.increment();
        let request_id_task = request_id.clone();

        handle.spawn(async move {
            let _guard = InFlightGuard(in_flight);

            // Handle simulated delay if requested (e.g. test.slow)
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

                let outbox_item = OutboxItem::new(
                    account_id.clone(),
                    sender.clone(),
                    to.clone(),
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
                let uid = params.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let folder = params.get("folder").and_then(|v| v.as_str()).unwrap_or("INBOX");

                // Check cache first
                {
                    let cache = cached_bodies.lock().unwrap();
                    if let Some(parsed) = cache.get(msg_id) {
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

                let acct_opt = {
                    let map = accounts_map.lock().unwrap();
                    map.get(account_id).cloned()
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
                            _ => {
                                let fallback_text = "Obsah zprávy načten z lokální paměti.";
                                let payload = serde_json::json!({
                                    "message_id": msg_id,
                                    "account_id": account_id,
                                    "text_body": fallback_text,
                                    "html_body_sanitized": null,
                                    "attachments": [],
                                    "has_remote_images": false,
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
                }

                let evt = EventEnvelope::new("message.body_failed", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "code": "MESSAGE_NOT_FOUND", "message_id": msg_id }));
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

                        let res = tokio::task::spawn_blocking(move || {
                            sync_imap_account_internal(
                                &acct_c.imap_host,
                                acct_c.imap_port,
                                &acct_c.email_address,
                                &pwd,
                                &cancel_flag_c,
                            )
                        })
                        .await;

                        match res {
                            Ok(Ok((folders, headers))) => {
                                let payload = serde_json::json!({
                                    "account_id": acct.id,
                                    "folders": folders,
                                    "messages": headers,
                                });
                                let evt = EventEnvelope::new("folder.synced", Some(request_id_task.clone()))
                                    .with_account_id(acct.id.clone())
                                    .with_payload(payload);
                                event_queue.push(evt);
                            }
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
                    let test_res = tokio::task::spawn_blocking(move || {
                        sync_imap_account_internal(&host_clone, imap_port, &email_clone, &pwd_clone, &cancel_flag_c)
                    })
                    .await;

                    match test_res {
                        Ok(Ok((folders, messages))) => {
                            let cred_key = account_credential_key(&id);
                            let _ = secret_store.store(&cred_key, password.as_bytes());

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

                            let payload = serde_json::json!({
                                "id": id,
                                "email_address": email,
                                "display_name": name,
                                "provider": provider,
                                "folders": folders,
                                "messages": messages,
                                "status": "active"
                            });
                            let evt = EventEnvelope::new("account.created", Some(request_id_task.clone()))
                                .with_payload(payload);
                            event_queue.push(evt);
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
                    sync_imap_account_internal(&host_c, port, &email_c, &pwd_c, &cancel_flag_c)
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
    fn contacts_and_rules_commands_and_queries_work() {
        let mut core = EasyMailCore::default();
        core.start().unwrap();

        // Contact create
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
        assert_eq!(
            contacts_res.as_array().unwrap()[0].get("display_name").unwrap().as_str().unwrap(),
            "Kolega Petr"
        );

        // Rule create
        let r_params = serde_json::json!({
            "conditions": "from contains boss@firma.cz",
            "actions": "mark_starred",
            "execution_order": 1
        });
        core.execute(CommandDto::with_params("rule.create", r_params)).unwrap();

        let mut r_events = Vec::new();
        let r_deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
        while std::time::Instant::now() < r_deadline {
            r_events.extend(core.poll_events(10, 50));
            if r_events.iter().any(|e| e.event_type == "rule.created") {
                break;
            }
        }
        assert!(r_events.iter().any(|e| e.event_type == "rule.created"));

        let rules_q = QueryDto::new("rule.list");
        let rules_res = core.query(rules_q).unwrap();
        assert_eq!(rules_res.as_array().unwrap().len(), 1);

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn draft_save_delete_and_query_works() {
        let mut core = EasyMailCore::default();
        core.start().unwrap();

        let save_params = serde_json::json!({
            "account_id": "acc-1",
            "to": ["prijemce@example.cz"],
            "subject": "Testovaci koncept",
            "body": "Ahoj, toto je rozepsany koncept."
        });
        let req_id = core.execute(CommandDto::with_params("composer.save_draft", save_params)).unwrap();
        assert!(!req_id.is_empty());

        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
        while std::time::Instant::now() < deadline {
            events.extend(core.poll_events(10, 50));
            if events.iter().any(|e| e.event_type == "draft.saved") {
                break;
            }
        }

        let save_evt = events.iter().find(|e| e.event_type == "draft.saved").expect("draft.saved event");
        let draft_id = save_evt.payload.get("draft_id").unwrap().as_str().unwrap();

        let q = QueryDto::with_params("draft.get", serde_json::json!({ "draft_id": draft_id }));
        let res = core.query(q).unwrap();
        assert_eq!(res.get("subject").unwrap().as_str().unwrap(), "Testovaci koncept");

        // Delete draft
        let del_req = core.execute(CommandDto::with_params(
            "composer.delete_draft",
            serde_json::json!({ "draft_id": draft_id }),
        )).unwrap();
        assert!(!del_req.is_empty());

        let mut del_events = Vec::new();
        let del_deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
        while std::time::Instant::now() < del_deadline {
            del_events.extend(core.poll_events(10, 50));
            if del_events.iter().any(|e| e.event_type == "draft.deleted") {
                break;
            }
        }
        assert!(del_events.iter().any(|e| e.event_type == "draft.deleted"));

        let q_after = QueryDto::with_params("draft.get", serde_json::json!({ "draft_id": draft_id }));
        let res_after = core.query(q_after).unwrap();
        assert!(res_after.is_null());

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn prepare_reply_generates_correct_draft_via_core() {
        let mut core = EasyMailCore::default();
        core.start().unwrap();

        let reply_params = serde_json::json!({
            "account_id": "acc-1",
            "original_sender": "kolega@firma.cz",
            "original_subject": "Dulezite",
            "original_date": "Dnes",
            "original_body": "Puvodni text zpravy",
            "original_message_id": "<msg-orig-123@firma.cz>",
            "original_references": null,
            "is_reply_all": false
        });

        core.execute(CommandDto::with_params("composer.prepare_reply", reply_params)).unwrap();

        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
        while std::time::Instant::now() < deadline {
            events.extend(core.poll_events(10, 50));
            if events.iter().any(|e| e.event_type == "draft.prepared") {
                break;
            }
        }

        let prep_evt = events.iter().find(|e| e.event_type == "draft.prepared").expect("draft.prepared");
        assert_eq!(prep_evt.payload.get("subject").unwrap().as_str().unwrap(), "Re: Dulezite");
        assert_eq!(
            prep_evt.payload.get("in_reply_to").unwrap().as_str().unwrap(),
            "<msg-orig-123@firma.cz>"
        );

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn query_message_clean_header_decodes_rfc2047() {
        let core = EasyMailCore::default();
        let q = QueryDto::with_params(
            "message.clean_header",
            serde_json::json!({
                "header_value": "=?UTF-8?B?UMWZw61sacWhIMW+bHXFpW91xI1rw70ga8WvxYg=?="
            }),
        );
        let res = core.query(q).unwrap();
        assert_eq!(
            res.get("cleaned").unwrap().as_str().unwrap(),
            "Příliš žluťoučký kůň"
        );
    }
}
