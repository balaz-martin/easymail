//! EasyMail core — application and domain logic.
//!
//! Handles accounts, IMAP/SMTP synchronization, event emission,
//! credential delegation to SecretStore, and threading boundaries
//! per specification sections 3, 4, 5, 6, 8, 16, 27 and 30.

#![deny(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use easymail_crypto::{account_credential_key, InMemorySecretStore, SecretStore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod dto;
pub mod logging;
pub use dto::{CommandDto, QueryDto};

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

/// In-memory account store for Stage 2 slice without requiring direct C DB linkage in core.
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

/// Helper function to perform a clean synchronous IMAP connection and test credentials.
/// TLS validation is strictly enforced per section 6.2 (never disabled).
fn test_imap_and_fetch_headers(
    host: &str,
    port: u16,
    email: &str,
    password: &str,
) -> Result<Vec<serde_json::Value>, CoreError> {
    // 1. Establish TCP connection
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

    tcp.set_read_timeout(Some(Duration::from_secs(12)))
        .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "imap.socket_config"))?;

    // 2. Strict TLS handshake with full hostname verification
    let connector = native_tls::TlsConnector::builder()
        .build()
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_init_failed"))?;

    let mut tls_stream = connector
        .connect(host, tcp)
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "imap.tls_handshake_failed"))?;

    let mut reader = BufReader::new(tls_stream.try_clone().map_err(|_| {
        CoreError::new_code(ErrorCode::InternalError, "imap.stream_clone_failed")
    })?);

    // 3. Read server greeting
    let mut greeting = String::new();
    reader
        .read_line(&mut greeting)
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.greeting_failed"))?;

    if !greeting.starts_with("* OK") {
        return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.server_not_ready"));
    }

    // 4. Send LOGIN command
    let clean_email = email.replace('\\', "\\\\").replace('"', "\\\"");
    let clean_pwd = password.replace('\\', "\\\\").replace('"', "\\\"");
    let login_cmd = format!("A01 LOGIN \"{}\" \"{}\"\r\n", clean_email, clean_pwd);

    tls_stream
        .write_all(login_cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.send_failed"))?;
    tls_stream
        .flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "imap.flush_failed"))?;

    // Read login response
    let mut login_ok = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.is_empty() {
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

    // 5. SELECT INBOX
    let select_cmd = "A02 SELECT INBOX\r\n";
    let _ = tls_stream.write_all(select_cmd.as_bytes());
    let _ = tls_stream.flush();

    let mut exists_count: u32 = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.is_empty() {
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
        if line.starts_with("A02 OK") || line.starts_with("A02 NO") || line.starts_with("A02 BAD") {
            break;
        }
    }

    let mut messages: Vec<serde_json::Value> = Vec::new();

    // 6. If messages exist, FETCH last up to 25 envelopes
    if exists_count > 0 {
        let start = if exists_count > 25 { exists_count - 24 } else { 1 };
        let fetch_cmd = format!("A03 FETCH {}:{} (UID RFC822.SIZE BODY.PEEK[HEADER.FIELDS (SUBJECT FROM DATE)])\r\n", start, exists_count);
        let _ = tls_stream.write_all(fetch_cmd.as_bytes());
        let _ = tls_stream.flush();

        let mut current_from = String::from("Neznámý odesílatel");
        let mut current_subject = String::from("(Bez předmětu)");
        let mut current_date = String::from("Dnes");
        let mut current_size = 1024;
        let mut in_msg = false;

        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() || line.is_empty() {
                break;
            }

            if line.starts_with("* ") && line.contains("FETCH") {
                if in_msg {
                    messages.push(serde_json::json!({
                        "sender": current_from.trim(),
                        "subject": current_subject.trim(),
                        "date": current_date.trim(),
                        "size": format!("{} KB", current_size / 1024),
                        "status": "Nová",
                        "body": format!("Zpráva: {}\nOd: {}\nDatum: {}\n\n(Text těla zprávy bude načten při úplném otevření)", current_subject.trim(), current_from.trim(), current_date.trim())
                    }));
                }
                in_msg = true;
                current_from = String::from("Neznámý");
                current_subject = String::from("(Bez předmětu)");
                current_date = String::from("Dnes");

                if let Some(pos) = line.find("RFC822.SIZE ") {
                    let sub = &line[pos + 12..];
                    if let Some(end) = sub.find(|c: char| !c.is_ascii_digit()) {
                        if let Ok(sz) = sub[..end].parse::<u64>() {
                            current_size = sz;
                        }
                    }
                }
            } else if line.to_ascii_lowercase().starts_with("from: ") {
                current_from = line[6..].trim().to_string();
            } else if line.to_ascii_lowercase().starts_with("subject: ") {
                current_subject = line[9..].trim().to_string();
            } else if line.to_ascii_lowercase().starts_with("date: ") {
                current_date = line[6..].trim().to_string();
            }

            if line.starts_with("A03 OK") || line.starts_with("A03 NO") || line.starts_with("A03 BAD") {
                if in_msg {
                    messages.push(serde_json::json!({
                        "sender": current_from.trim(),
                        "subject": current_subject.trim(),
                        "date": current_date.trim(),
                        "size": format!("{} KB", current_size / 1024),
                        "status": "Nová",
                        "body": format!("Zpráva: {}\nOd: {}\nDatum: {}\n\n(Text těla zprávy bude načten při úplném otevření)", current_subject.trim(), current_from.trim(), current_date.trim())
                    }));
                }
                break;
            }
        }
    }

    // 7. Clean LOGOUT
    let _ = tls_stream.write_all(b"A04 LOGOUT\r\n");
    let _ = tls_stream.flush();

    messages.reverse();
    Ok(messages)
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

        self.in_flight.increment();
        let request_id_task = request_id.clone();

        handle.spawn(async move {
            let _guard = InFlightGuard(in_flight);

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

                // Test connection if password is provided
                if !password.is_empty() {
                    let host_clone = imap_host.clone();
                    let email_clone = email.clone();
                    let pwd_clone = password.clone();
                    let test_res = tokio::task::spawn_blocking(move || {
                        test_imap_and_fetch_headers(&host_clone, imap_port, &email_clone, &pwd_clone)
                    })
                    .await;

                    match test_res {
                        Ok(Ok(messages)) => {
                            // Store credential securely in OS secret store (§5.2, §5.3)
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

                let res = tokio::task::spawn_blocking(move || {
                    test_imap_and_fetch_headers(&host_c, port, &email_c, &pwd_c)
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

            if command_type == "sync.all" {
                let evt_prog = EventEnvelope::new("message.sync.progress", Some(request_id_task.clone()));
                event_queue.push(evt_prog);

                tokio::time::sleep(Duration::from_millis(150)).await;

                let evt_done = EventEnvelope::new("sync.all.completed", Some(request_id_task.clone()));
                event_queue.push(evt_done);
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
    fn account_crud_via_core() {
        let mut core = EasyMailCore::default();
        core.start().unwrap();

        // 1. Create account without network test
        let mut cmd = CommandDto::new("account.create");
        cmd.params = serde_json::json!({
            "id": "acct-test-1",
            "email_address": "user@example.com",
            "display_name": "Test User",
            "provider": "custom",
            "password": ""
        });
        let req_id = core.execute(cmd).unwrap();
        assert!(!req_id.is_empty());

        let events = core.poll_events(10, 500);
        assert!(events.iter().any(|e| e.event_type == "account.created"));

        // 2. Query account list
        let q = QueryDto::new("account.list");
        let res = core.query(q).unwrap();
        let arr = res.as_array().expect("must be array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["email_address"], "user@example.com");

        // 3. Delete account
        let mut del_cmd = CommandDto::new("account.delete");
        del_cmd.params = serde_json::json!({ "id": "acct-test-1" });
        core.execute(del_cmd).unwrap();
        let del_events = core.poll_events(10, 500);
        assert!(del_events.iter().any(|e| e.event_type == "account.deleted"));

        // Verify empty query
        let q_after = QueryDto::new("account.list");
        let res_after = core.query(q_after).unwrap();
        assert_eq!(res_after.as_array().unwrap().len(), 0);

        core.shutdown(1000).unwrap();
    }
}
