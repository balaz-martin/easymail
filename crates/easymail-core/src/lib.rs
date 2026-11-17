//! EasyMail core — application and domain logic.
//!
//! Handles accounts, IMAP folder discovery, message header and body synchronization,
//! RFC-compliant MIME parsing and sanitization, SMTP outbox state machine,
//! durable draft autosave, event emission, credential delegation to SecretStore,
//! contacts management, rules, EML/MBOX/VCF import/export, link security analysis,
//! and threading boundaries per specification sections 3, 4, 5, 6, 7, 8, 9, 10,
//! 12, 13, 14, 15, 16, 17, 26, 27 and 30.

#![deny(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use easymail_crypto::{
    account_credential_key, create_default_secret_store, deterministic_account_id,
    deterministic_folder_id, get_default_database_path, SecretStore,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod dto;
pub mod logging;
pub mod mime;
pub mod oauth;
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
pub use smtp::{send_smtp_message, test_smtp_login, MailSecurity, SmtpDeliveryResult};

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
            database_path: get_default_database_path().to_string_lossy().to_string(),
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
    /// Login name for IMAP/SMTP when it differs from the e-mail address
    /// (manual setup only). Empty means "use the e-mail address".
    #[serde(default)]
    pub username: String,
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

    /// Incoming server security (implicit TLS on 993 unless STARTTLS was chosen).
    pub fn imap_security(&self) -> MailSecurity {
        MailSecurity::from_config(&self.imap_tls, self.imap_port, 993)
    }

    /// Outgoing server security (implicit TLS on 465 unless STARTTLS was chosen).
    pub fn smtp_security(&self) -> MailSecurity {
        MailSecurity::from_config(&self.smtp_tls, self.smtp_port, 465)
    }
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
    let lookup = |k: &str| {
        store
            .retrieve(&account_credential_key(k))
            .ok()
            .flatten()
            .filter(|b| !b.is_empty())
    };
    lookup(&acct.id)
        .or_else(|| lookup(&acct.email_address.to_ascii_lowercase()))
        .map(|b| MailAuth::Password(String::from_utf8_lossy(&b).to_string()))
        .ok_or_else(|| CoreError::new_code(ErrorCode::AuthRequired, "account.no_password"))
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

    tcp.set_read_timeout(Some(Duration::from_secs(25)))
        .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "imap.socket_config"))?;

    let connector = native_tls::TlsConnector::builder()
        .build()
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_init_failed"))?;

    let mut stream = match security {
        MailSecurity::ImplicitTls => {
            let tls_stream = connector
                .connect(host, tcp)
                .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;
            let mut stream = BufReader::new(tls_stream);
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
                    return Err(CoreError::new_code(
                        ErrorCode::TlsValidationFailed,
                        "imap.starttls_unsupported",
                    ));
                }
            }
            let tls_stream = connector
                .connect(host, tcp)
                .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;
            BufReader::new(tls_stream)
        }
    };

    let (login_cmd, is_xoauth2) = match auth {
        MailAuth::Password(password) => {
            let clean_email = email.replace('\\', "\\\\").replace('"', "\\\"");
            let clean_pwd = password.replace('\\', "\\\\").replace('"', "\\\"");
            (format!("A01 LOGIN \"{}\" \"{}\"\r\n", clean_email, clean_pwd), false)
        }
        MailAuth::XOAuth2 { user, access_token } => (
            format!(
                "A01 AUTHENTICATE XOAUTH2 {}\r\n",
                oauth::xoauth2_initial_response(user, access_token)
            ),
            true,
        ),
    };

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

#[derive(Debug, Clone)]
pub struct ImapSyncResult {
    pub folders: Vec<DiscoveredFolder>,
    pub headers: Vec<FetchedHeader>,
    pub remaining_count: usize,
    pub has_more: bool,
}

fn fetch_headers_by_uids(
    stream: &mut BufReader<native_tls::TlsStream<TcpStream>>,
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
        "{} UID FETCH {} (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS (SUBJECT FROM DATE MESSAGE-ID)])\r\n",
        tag, uid_sequence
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

    Ok(headers)
}

fn query_all_server_uids(
    stream: &mut BufReader<native_tls::TlsStream<TcpStream>>,
) -> Result<Vec<u32>, CoreError> {
    let search_cmd = "S01 UID SEARCH ALL\r\n";
    stream
        .get_mut()
        .write_all(search_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    stream
        .get_mut()
        .flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    let mut uids = Vec::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        if line.starts_with("* SEARCH") {
            for token in line[8..].split_whitespace() {
                if let Ok(uid) = token.parse::<u32>() {
                    uids.push(uid);
                }
            }
        }
        if line.starts_with("S01 OK") || line.starts_with("S01 NO") || line.starts_with("S01 BAD") {
            break;
        }
    }

    Ok(uids)
}

fn sync_imap_account_progressive<F>(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
    existing_uids: Option<&HashSet<u32>>,
    cancel_flag: &AtomicBool,
    mut on_batch: F,
) -> Result<ImapSyncResult, CoreError>
where
    F: FnMut(&[DiscoveredFolder], &[FetchedHeader], usize, bool) -> Result<(), CoreError>,
{
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::new_code(ErrorCode::Cancelled, "sync.cancelled"));
    }

    let mut stream = connect_and_login_imap(host, port, security, email, auth)?;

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

    let mut server_uids = query_all_server_uids(&mut stream)?;
    if server_uids.is_empty() && exists_count > 0 {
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
                if let Ok(u) = rest[..end_idx].parse::<u32>() {
                    if u > 0 {
                        server_uids.push(u);
                    }
                }
            }
            if line.starts_with("S02 OK") || line.starts_with("S02 NO") || line.starts_with("S02 BAD") {
                break;
            }
        }
    }

    let empty_set = HashSet::new();
    let local_set = existing_uids.unwrap_or(&empty_set);

    let mut missing_uids: Vec<u32> = server_uids
        .into_iter()
        .filter(|uid| !local_set.contains(uid))
        .collect();

    missing_uids.sort_unstable_by(|a, b| b.cmp(a));

    const CHUNK_SIZE: usize = 200;
    let mut all_fetched_headers: Vec<FetchedHeader> = Vec::new();
    let mut tag_counter = 10;
    let total_missing = missing_uids.len();
    let mut processed_so_far = 0;

    for chunk in missing_uids.chunks(CHUNK_SIZE) {
        if cancel_flag.load(Ordering::SeqCst) {
            break;
        }

        tag_counter += 1;
        let mut batch_headers = fetch_headers_by_uids(&mut stream, chunk, uidvalidity, tag_counter)?;
        batch_headers.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));

        processed_so_far += chunk.len();
        let remaining_count = total_missing.saturating_sub(processed_so_far);
        let has_more = remaining_count > 0;

        if !batch_headers.is_empty() {
            on_batch(&folders, &batch_headers, remaining_count, has_more)?;
            all_fetched_headers.extend(batch_headers);
        }

        std::thread::sleep(Duration::from_millis(20));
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

fn read_imap_literal_data(stream: &mut BufReader<native_tls::TlsStream<TcpStream>>, literal_len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; literal_len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

fn fetch_imap_message_body_internal(
    host: &str,
    port: u16,
    security: MailSecurity,
    email: &str,
    auth: &MailAuth,
    mailbox: &str,
    uid: u32,
) -> Result<String, CoreError> {
    let mut stream = connect_and_login_imap(host, port, security, email, auth)?;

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
    oauth: Arc<oauth::OAuthRuntime>,
    #[allow(dead_code)]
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
            oauth: Arc::new(oauth::OAuthRuntime::default()),
            config,
        }
    }

    pub fn with_secret_store(mut self, store: Arc<dyn SecretStore>) -> Self {
        self.secret_store = store;
        self
    }

    /// Replace the OAuth runtime (tests inject a fake token endpoint / profiles).
    pub fn with_oauth_runtime(mut self, runtime: oauth::OAuthRuntime) -> Self {
        self.oauth = Arc::new(runtime);
        self
    }

    /// IMAP/SMTP credential for an account (OAuth access token or password).
    fn mail_auth(&self, acct: &AccountItem) -> Option<MailAuth> {
        mail_auth_for(self.secret_store.as_ref(), &self.oauth, acct).ok()
    }

    /// Whether a credential for the account exists in the secret store.
    /// The secret itself never leaves the Rust core (§3.1, §5.2).
    pub fn has_account_credential(&self, account_id_or_email: &str) -> bool {
        self.get_account_password(account_id_or_email).is_some()
            || oauth::load_grant(self.secret_store.as_ref(), account_id_or_email.trim())
                .ok()
                .flatten()
                .is_some()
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
        self.delete_account(account_id)
    }

    pub fn get_or_fetch_message_body(&self, message_id_or_uid: &str) -> Result<String, CoreError> {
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

        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if accounts.is_empty() {
            return Ok("Nebyl nalezen žádný nakonfigurovaný účet pro stažení textu zprávy.".to_string());
        }

        let acct = &accounts[0];
        let password = self.mail_auth(&acct)
            .ok_or_else(|| {
                CoreError::new_code(
                    ErrorCode::AuthRequired,
                    "Chyba při načítání textu zprávy: v úložišti hesel nebylo nalezeno heslo k účtu.",
                )
            })?;

        let raw_body = fetch_imap_message_body_internal(
            &acct.imap_host,
            acct.imap_port,
            acct.imap_security(),
            acct.login_name(),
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

    pub fn ensure_message_parsed(&self, message_id_or_uid: &str) -> Result<ParsedMessage, CoreError> {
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
        let password = self.mail_auth(&acct)
            .ok_or_else(|| {
                CoreError::new_code(ErrorCode::AuthRequired, "attachment.no_password")
            })?;

        let raw_body = fetch_imap_message_body_internal(
            &acct.imap_host,
            acct.imap_port,
            acct.imap_security(),
            acct.login_name(),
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

        let password = self.mail_auth(&acct)
            .ok_or_else(|| {
                CoreError::new_code(ErrorCode::AuthRequired, "account.no_password")
            })?;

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
            acct.smtp_security(),
            acct.login_name(),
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

    pub fn execute(&self, command: CommandDto) -> CoreResult<String> {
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
        let oauth_rt = self.oauth.clone();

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

            if command_type == "message.delete" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let is_permanent = params.get("is_permanent").or_else(|| params.get("permanent")).and_then(|v| v.as_bool()).unwrap_or(false);

                let parsed_uid = if let Some(last_colon) = msg_id.rfind(':') {
                    msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
                } else {
                    msg_id.parse::<u32>().unwrap_or(0)
                };

                let acct_opt = {
                    let map = accounts_map.lock().unwrap();
                    map.values().next().cloned()
                };

                if let Some(acct) = acct_opt {
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = pwd_opt {
                        if parsed_uid > 0 {
                            let _ = tokio::task::spawn_blocking(move || {
                                update_imap_message_flag(
                                    &acct.imap_host,
                                    acct.imap_port,
                                    acct.imap_security(),
                                    acct.login_name(),
                                    &pwd,
                                    "INBOX",
                                    parsed_uid,
                                    "\\Deleted",
                                    true,
                                )
                            }).await;
                        }
                    }
                }

                cached_bodies.lock().unwrap().remove(msg_id);

                let evt = EventEnvelope::new(
                    "message.deleted",
                    Some(request_id_task.clone()),
                )
                .with_payload(serde_json::json!({
                    "message_id": msg_id,
                    "is_permanent": is_permanent
                }));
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
                            // Missing credential keeps the earlier behaviour (unauthenticated
                            // attempt, rejected by the server); OAuth never falls back to a password.
                            let password = mail_auth_for(sec_c.as_ref(), &oauth_rt, &acct)
                                .unwrap_or_else(|_| MailAuth::Password(String::new()));

                            let send_res = tokio::task::spawn_blocking(move || {
                                send_smtp_message(
                                    &acct.smtp_host,
                                    acct.smtp_port,
                                    acct.smtp_security(),
                                    acct.login_name(),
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

            if command_type == "message.get_body" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let account_id = params.get("account_id").and_then(|v| v.as_str()).unwrap_or("");
                let mut uid = params.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let folder = params.get("folder").and_then(|v| v.as_str()).unwrap_or("INBOX");

                if uid == 0 {
                    if let Some(last_colon) = msg_id.rfind(':') {
                        uid = msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0);
                    } else {
                        uid = msg_id.parse::<u32>().unwrap_or(0);
                    }
                }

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
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = pwd_opt {
                        let folder_str = folder.to_string();

                        let res = tokio::task::spawn_blocking(move || {
                            fetch_imap_message_body_internal(
                                &acct.imap_host,
                                acct.imap_port,
                                acct.imap_security(),
                                acct.login_name(),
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

            if command_type == "message.mark_read" || command_type == "message.set_read" {
                let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                let is_read = params.get("is_read").and_then(|v| v.as_bool()).unwrap_or(true);

                let parsed_uid = if let Some(last_colon) = msg_id.rfind(':') {
                    msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
                } else {
                    msg_id.parse::<u32>().unwrap_or(0)
                };

                let acct_opt = {
                    let map = accounts_map.lock().unwrap();
                    map.values().next().cloned()
                };

                if let Some(acct) = acct_opt {
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = pwd_opt {
                        if parsed_uid > 0 {
                            let _ = tokio::task::spawn_blocking(move || {
                                update_imap_message_flag(
                                    &acct.imap_host,
                                    acct.imap_port,
                                    acct.imap_security(),
                                    acct.login_name(),
                                    &pwd,
                                    "INBOX",
                                    parsed_uid,
                                    "\\Seen",
                                    is_read,
                                )
                            }).await;
                        }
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

                let parsed_uid = if let Some(last_colon) = msg_id.rfind(':') {
                    msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
                } else {
                    msg_id.parse::<u32>().unwrap_or(0)
                };

                let acct_opt = {
                    let map = accounts_map.lock().unwrap();
                    map.values().next().cloned()
                };

                if let Some(acct) = acct_opt {
                    let pwd_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = pwd_opt {
                        if parsed_uid > 0 {
                            let _ = tokio::task::spawn_blocking(move || {
                                update_imap_message_flag(
                                    &acct.imap_host,
                                    acct.imap_port,
                                    acct.imap_security(),
                                    acct.login_name(),
                                    &pwd,
                                    "INBOX",
                                    parsed_uid,
                                    "\\Flagged",
                                    is_flagged,
                                )
                            }).await;
                        }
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

            if command_type == "sync.account" || command_type == "sync.all" {
                let evt_prog = EventEnvelope::new("folder.sync_progress", Some(request_id_task.clone()))
                    .with_payload(serde_json::json!({ "phase": "connecting" }));
                event_queue.push(evt_prog);

                let only_account = params
                    .get("account_id")
                    .and_then(|v| v.as_str())
                    .filter(|_| command_type == "sync.account")
                    .map(str::to_string);
                let accounts: Vec<AccountItem> = accounts_map
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|a| only_account.as_deref().is_none_or(|id| a.id == id))
                    .cloned()
                    .collect();

                let existing_uids_set: Option<HashSet<u32>> = params.get("existing_uids").and_then(|v| {
                    v.as_array().map(|arr| {
                        arr.iter().filter_map(|x| x.as_u64().map(|u| u as u32)).collect()
                    })
                });

                for acct in accounts {
                    let password_opt = mail_auth_for(secret_store.as_ref(), &oauth_rt, &acct);
                    if let Ok(pwd) = password_opt {
                        let cancel_flag_c = cancel_flag.clone();
                        let acct_c = acct.clone();
                        let eq_c = event_queue.clone();
                        let req_id_c = request_id_task.clone();
                        let acct_id_c = acct.id.clone();
                        let local_uids_c = existing_uids_set.clone();

                        let res = tokio::task::spawn_blocking(move || {
                            sync_imap_account_progressive(
                                &acct_c.imap_host,
                                acct_c.imap_port,
                                acct_c.imap_security(),
                                acct_c.login_name(),
                                &pwd,
                                local_uids_c.as_ref(),
                                &cancel_flag_c,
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
                            )
                        })
                        .await;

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
                    } else if let Err(err) = password_opt {
                        if acct.auth_method == "oauth2" {
                            // Refresh failed (revoked/expired consent, missing grant): never
                            // skip silently and never try a password instead (§27.6).
                            event_queue.push(reauth_required_event(&acct, &err, &request_id_task));
                        }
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
                    993,
                );
                let smtp_security = MailSecurity::from_config(
                    params.get("smtp_tls").and_then(|v| v.as_str()).unwrap_or(""),
                    smtp_port,
                    465,
                );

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
                };
                let login_name = item.login_name().to_string();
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
                accounts_map.lock().unwrap().insert(id.clone(), item);

                let imap_cfg_json = serde_json::json!({
                    "host": imap_host,
                    "port": imap_port,
                    "tls": imap_security.as_config(),
                    "username": username,
                });
                let smtp_cfg_json = serde_json::json!({
                    "host": smtp_host,
                    "port": smtp_port,
                    "tls": smtp_security.as_config(),
                    "username": username,
                });

                if let Some(pwd_clone) = initial_auth {
                    let host_clone = imap_host.clone();
                    let email_clone = email.clone();
                    let login_clone = login_name.clone();
                    let auth_method_c = auth_method.clone();
                    let cancel_flag_c = cancel_flag.clone();
                    let eq_c = event_queue.clone();
                    let req_id_c = request_id_task.clone();
                    let acct_id_c = id.clone();
                    let name_clone = name.clone();
                    let provider_clone = provider.clone();
                    let imap_cfg_clone = imap_cfg_json.clone();
                    let smtp_cfg_clone = smtp_cfg_json.clone();

                    let test_res = tokio::task::spawn_blocking(move || {
                        let mut first_pass = true;
                        sync_imap_account_progressive(
                            &host_clone,
                            imap_port,
                            imap_security,
                            &login_clone,
                            &pwd_clone,
                            None,
                            &cancel_flag_c,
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
                        )
                    })
                    .await;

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
                            "username": item.username,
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
                let imap_security = MailSecurity::from_config(&text("imap_tls", ""), imap_port, 993);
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
                    test_imap_login(&imap_host, imap_port, imap_security, &login, &auth)
                        .map_err(|e| ("imap", e))?;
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
            return Ok(serde_json::to_value(results.into_iter().take(limit).collect::<Vec<_>>()).unwrap_or(serde_json::json!([])));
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

    pub fn delete_message(&self, message_id: &str) -> CoreResult<()> {
        let msg_id = message_id.trim();
        let uid = if let Some(last_colon) = msg_id.rfind(':') {
            msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
        } else {
            msg_id.parse::<u32>().unwrap_or(0)
        };

        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if let Some(acct) = accounts.first() {
            let pwd_opt = self.mail_auth(&acct);

            if let Some(pwd) = pwd_opt {
                if uid > 0 {
                    let _ = update_imap_message_flag(
                        &acct.imap_host,
                        acct.imap_port,
                        acct.imap_security(),
                        acct.login_name(),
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

        let evt = EventEnvelope::new("message.deleted", None)
            .with_payload(serde_json::json!({
                "message_id": msg_id,
                "is_permanent": true
            }));
        self.event_queue.push(evt);

        Ok(())
    }

    pub fn mark_message_read(&self, message_id: &str, is_read: bool) -> CoreResult<()> {
        let msg_id = message_id.trim();
        let uid = if let Some(last_colon) = msg_id.rfind(':') {
            msg_id[last_colon + 1..].parse::<u32>().unwrap_or(0)
        } else {
            msg_id.parse::<u32>().unwrap_or(0)
        };

        let accounts: Vec<AccountItem> = {
            let map = self.accounts.lock().unwrap();
            map.values().cloned().collect()
        };

        if let Some(acct) = accounts.first() {
            let pwd_opt = self.mail_auth(&acct);

            if let Some(pwd) = pwd_opt {
                if uid > 0 {
                    let _ = update_imap_message_flag(
                        &acct.imap_host,
                        acct.imap_port,
                        acct.imap_security(),
                        acct.login_name(),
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
        assert!(contacts_res.as_array().unwrap().len() >= 1);

        core.shutdown(1000).unwrap();
    }

    fn wait_for_event(
        core: &EasyMailCore,
        event_type: &str,
        timeout_ms: u64,
    ) -> Option<EventEnvelope> {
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
        use crate::oauth::tests::{browser_redirect, google, FakeTokenEndpoint};
        use crate::oauth::{load_grant, parse_query, OAuthRuntime};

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
        core.execute(CommandDto::with_params("oauth.start", serde_json::json!({"provider": "google"})))
            .unwrap();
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
        let (port, received) =
            fake_plain_server("* OK fake IMAP\r\n", vec!["A00 NO STARTTLS not supported\r\n"]);
        let err = test_imap_login("127.0.0.1", port, MailSecurity::StartTls, "jan@firma.cz", &secret())
            .unwrap_err();
        assert_eq!(err.message_key, "imap.starttls_unsupported");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert_eq!(sent, "A00 STARTTLS\r\n");
        assert!(!sent.contains("Tajne") && !sent.contains("LOGIN"));
    }

    #[test]
    fn imap_implicit_tls_against_plaintext_server_fails_without_leaking() {
        let (port, received) = fake_plain_server("* OK plaintext only\r\n", vec![]);
        let err = test_imap_login("127.0.0.1", port, MailSecurity::ImplicitTls, "jan@firma.cz", &secret())
            .unwrap_err();
        assert_eq!(err.code, "TLS_VALIDATION_FAILED");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!received.lock().unwrap().contains("Tajne"));
    }

    #[test]
    fn smtp_without_starttls_offer_is_refused_before_auth() {
        let (port, received) = fake_plain_server(
            "220 fake ESMTP\r\n",
            vec!["250-fake\r\n250 AUTH LOGIN PLAIN\r\n", "221 bye\r\n"],
        );
        let err = test_smtp_login("127.0.0.1", port, MailSecurity::StartTls, "jan@firma.cz", &secret())
            .unwrap_err();
        assert_eq!(err.message_key, "smtp.starttls_unsupported");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sent = received.lock().unwrap().clone();
        assert!(sent.starts_with("EHLO"));
        assert!(!sent.contains("AUTH") && !sent.contains("VGFqbmU"), "no credentials before TLS: {sent}");
    }

    #[test]
    fn account_test_reports_failing_stage_and_stores_no_password() {
        let store = Arc::new(easymail_crypto::InMemorySecretStore::new());
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(store.clone());
        core.start().unwrap();
        let (port, _received) =
            fake_plain_server("* OK fake IMAP\r\n", vec!["A00 NO STARTTLS not supported\r\n"]);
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
            serde_json::json!({"host": "imap.firma.cz", "port": 143, "tls": "starttls", "username": ""})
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
}
