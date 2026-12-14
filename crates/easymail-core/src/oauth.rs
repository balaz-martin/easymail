//! OAuth2 for Gmail / Google Workspace and Outlook.com / Microsoft 365
//! (specification §8, §27.2, §27.6).
//!
//! * Authorization Code Flow with PKCE (S256), `state` and OIDC `nonce`.
//! * Sign-in happens in the system browser; the core only produces the
//!   authorization URL and listens on a loopback redirect (`127.0.0.1`, random
//!   port, exact path). No embedded web view.
//! * Tokens: the refresh token is stored only in the OS credential store
//!   (`SecretStore`); access tokens are cached in memory until expiry.
//! * Never logged or emitted: authorization codes, tokens, PKCE verifiers and
//!   complete callback URLs (§8, §16).
//! * A failed OAuth sign-in never falls back to password authentication.
//!
//! Client registrations (client IDs, optional installed-app client secret for
//! Google) are part of the build/release configuration (§27.6) and are read
//! at compile time from `EASYMAIL_OAUTH_*` environment variables. Debug builds
//! additionally accept the same variables at runtime for development.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use easymail_crypto::{SecretStore, store_verified};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{CoreError, ErrorCode};

/// Path of the loopback redirect endpoint.
pub const CALLBACK_PATH: &str = "/oauth2/callback";

/// Default time the user has to finish signing in.
pub const DEFAULT_AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(300);

/// Secret store key for an account's OAuth grant (refresh token + metadata).
pub fn oauth_grant_key(account_id: &str) -> String {
    format!("easymail:account:{account_id}:oauth")
}

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

/// Supported OAuth identity providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthProvider {
    /// Gmail and Google Workspace.
    Google,
    /// Outlook.com and Microsoft 365 (work/school).
    Microsoft,
}

impl OAuthProvider {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "google" | "gmail" | "google_workspace" => Some(Self::Google),
            "microsoft" | "outlook" | "m365" | "microsoft365" | "office365" => Some(Self::Microsoft),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Microsoft => "microsoft",
        }
    }
}

/// Endpoints, scopes and server settings for one provider.
#[derive(Debug, Clone)]
pub struct ProviderProfile {
    pub provider: OAuthProvider,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub scopes: Vec<String>,
    pub client_id: String,
    /// Google "installed application" clients receive a client secret that is
    /// not confidential by design; Microsoft public clients have none.
    pub client_secret: Option<String>,
    pub redirect_host: String,
    pub extra_authorization_params: Vec<(String, String)>,
    /// Czech description of the requested permissions shown in the dialog (§27.2).
    pub permissions_description_cs: String,
    /// Whether the provider has verified EasyMail's client registration; drives
    /// the "unverified app" notice in the sign-in dialog.
    pub publishing_status: PublishingStatus,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
}

/// Publishing status of EasyMail's client registration at the provider.
///
/// Google: a client that requests the restricted `https://mail.google.com/`
/// scope and has not passed Google's verification shows the "Google hasn't
/// verified this app" screen and is limited to 100 users. In `Testing` only
/// the test users listed in the Google Cloud Console can sign in, and Google
/// expires their refresh tokens after 7 days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishingStatus {
    Testing,
    Unverified,
    Verified,
}

impl PublishingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Testing => "testing",
            Self::Unverified => "unverified",
            Self::Verified => "verified",
        }
    }

    /// Parse the build setting; anything unknown falls back to the most
    /// cautious state (`Testing`), so the notice is never wrongly hidden.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("verified") => Self::Verified,
            Some("unverified") | Some("production") => Self::Unverified,
            _ => Self::Testing,
        }
    }
}

/// Build-time configuration value, with a runtime override in debug builds only.
fn config_value(name: &str, build_time: Option<&'static str>) -> Option<String> {
    let runtime = if cfg!(debug_assertions) { std::env::var(name).ok() } else { None };
    runtime.or_else(|| build_time.map(str::to_string)).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Profile for the provider using EasyMail's official client registration,
/// or `None` when this build carries no registration for it.
pub fn official_profile(provider: OAuthProvider) -> Option<ProviderProfile> {
    match provider {
        OAuthProvider::Google => {
            let client_id =
                config_value("EASYMAIL_OAUTH_GOOGLE_CLIENT_ID", option_env!("EASYMAIL_OAUTH_GOOGLE_CLIENT_ID"))?;
            let client_secret =
                config_value("EASYMAIL_OAUTH_GOOGLE_CLIENT_SECRET", option_env!("EASYMAIL_OAUTH_GOOGLE_CLIENT_SECRET"));
            let status = config_value(
                "EASYMAIL_OAUTH_GOOGLE_PUBLISHING_STATUS",
                option_env!("EASYMAIL_OAUTH_GOOGLE_PUBLISHING_STATUS"),
            );
            let mut profile = google_profile(client_id, client_secret);
            profile.publishing_status = PublishingStatus::parse(status.as_deref());
            Some(profile)
        }
        OAuthProvider::Microsoft => {
            let client_id =
                config_value("EASYMAIL_OAUTH_MICROSOFT_CLIENT_ID", option_env!("EASYMAIL_OAUTH_MICROSOFT_CLIENT_ID"))?;
            let tenant =
                config_value("EASYMAIL_OAUTH_MICROSOFT_TENANT", option_env!("EASYMAIL_OAUTH_MICROSOFT_TENANT"))
                    .unwrap_or_else(|| "common".to_string());
            Some(microsoft_profile(client_id, &tenant))
        }
    }
}

/// Google profile. `https://mail.google.com/` is the only scope Google offers
/// for IMAP and SMTP; it grants mailbox access (read, send, delete), not access
/// to the rest of the Google account.
pub fn google_profile(client_id: String, client_secret: Option<String>) -> ProviderProfile {
    ProviderProfile {
        provider: OAuthProvider::Google,
        authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
        token_endpoint: "https://oauth2.googleapis.com/token".to_string(),
        scopes: vec!["openid".to_string(), "email".to_string(), "https://mail.google.com/".to_string()],
        client_id,
        client_secret,
        redirect_host: "127.0.0.1".to_string(),
        extra_authorization_params: vec![
            ("access_type".to_string(), "offline".to_string()),
            ("prompt".to_string(), "select_account consent".to_string()),
        ],
        permissions_description_cs: "Přístup k poště přes IMAP a SMTP (čtení, odesílání a mazání \
            zpráv ve schránce Gmail) a vaše e-mailová adresa. EasyMail nezískává přístup \
            k dalším službám účtu Google, jako jsou Disk nebo Kontakty."
            .to_string(),
        publishing_status: PublishingStatus::Testing,
        imap_host: "imap.gmail.com".to_string(),
        imap_port: 993,
        smtp_host: "smtp.gmail.com".to_string(),
        smtp_port: 465,
    }
}

/// Microsoft identity platform profile (personal and work/school accounts
/// with tenant `common`, or a specific tenant from the build configuration).
pub fn microsoft_profile(client_id: String, tenant: &str) -> ProviderProfile {
    let tenant = if tenant.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
        tenant.to_string()
    } else {
        "common".to_string()
    };
    ProviderProfile {
        provider: OAuthProvider::Microsoft,
        authorization_endpoint: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
        token_endpoint: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
        scopes: vec![
            "openid".to_string(),
            "email".to_string(),
            "offline_access".to_string(),
            "https://outlook.office.com/IMAP.AccessAsUser.All".to_string(),
            "https://outlook.office.com/SMTP.Send".to_string(),
        ],
        client_id,
        client_secret: None,
        redirect_host: "127.0.0.1".to_string(),
        extra_authorization_params: vec![("prompt".to_string(), "select_account".to_string())],
        permissions_description_cs: "Přístup k poště přes IMAP (čtení a správa zpráv ve schránce) \
            a odesílání pošty přes SMTP, trvalý přístup bez opakovaného přihlášení a vaše \
            e-mailová adresa. EasyMail nezískává přístup ke kalendáři, souborům ani dalším \
            službám Microsoft 365."
            .to_string(),
        publishing_status: PublishingStatus::Verified,
        imap_host: "outlook.office365.com".to_string(),
        imap_port: 993,
        smtp_host: "smtp.office365.com".to_string(),
        smtp_port: 587,
    }
}

// ---------------------------------------------------------------------------
// Failures and states
// ---------------------------------------------------------------------------

/// Distinct, user-explainable outcomes (§27.2, §27.6 "Error states").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthFailure {
    NotConfigured,
    AlreadyInProgress,
    Cancelled,
    TimedOut,
    /// The user or provider declined access.
    Denied,
    /// An organization administrator must approve or allow the application.
    AdminRequired,
    /// The user has to grant consent (again).
    ConsentRequired,
    /// MFA / Conditional Access / additional interaction is required.
    InteractionRequired,
    /// The callback was malformed (missing code).
    InvalidCallback,
    /// The provider rejected the client registration or scopes.
    ConfigurationError,
    TokenExchangeFailed,
    /// The ID token did not pass validation.
    InvalidIdentity,
    /// The refresh token was revoked or expired; sign in again.
    ReauthRequired,
    NetworkError,
    TokenStorageError,
    /// The user signed in but did not grant mailbox access (Google's
    /// per-scope consent lets the "Gmail" checkbox stay unticked).
    ScopeNotGranted,
}

impl OAuthFailure {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::AlreadyInProgress => "already_in_progress",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Denied => "denied",
            Self::AdminRequired => "admin_required",
            Self::ConsentRequired => "consent_required",
            Self::InteractionRequired => "interaction_required",
            Self::InvalidCallback => "invalid_callback",
            Self::ConfigurationError => "configuration_error",
            Self::TokenExchangeFailed => "token_exchange_failed",
            Self::InvalidIdentity => "invalid_identity",
            Self::ReauthRequired => "reauth_required",
            Self::NetworkError => "network_error",
            Self::TokenStorageError => "token_storage_error",
            Self::ScopeNotGranted => "scope_not_granted",
        }
    }

    /// Stable core error for callers that use the generic error model (§3.5).
    pub fn to_core_error(&self) -> CoreError {
        let code = match self {
            Self::NetworkError => ErrorCode::NetworkUnavailable,
            Self::Cancelled => ErrorCode::Cancelled,
            Self::ReauthRequired => ErrorCode::TokenExpired,
            Self::TokenStorageError => ErrorCode::StorageLocked,
            Self::Denied
            | Self::AdminRequired
            | Self::ConsentRequired
            | Self::InteractionRequired
            | Self::ScopeNotGranted => {
                ErrorCode::AuthRejected
            }
            _ => ErrorCode::AuthRequired,
        };
        CoreError::new_code(code, &format!("oauth.{}", self.as_str()))
    }
}

/// Map an authorization or token endpoint error to a user-explainable failure.
/// `description` is only inspected for well-known provider codes; it is never
/// shown or logged verbatim.
pub fn classify_provider_error(error: &str, description: &str) -> OAuthFailure {
    let error = error.trim().to_ascii_lowercase();
    let desc = description.to_ascii_uppercase();
    // Microsoft Entra ID codes inside error_description.
    if desc.contains("AADSTS90094") || desc.contains("AADSTS90095") || desc.contains("AADSTS65002") {
        return OAuthFailure::AdminRequired;
    }
    if desc.contains("AADSTS53003") || desc.contains("AADSTS50076") || desc.contains("AADSTS50079") {
        return OAuthFailure::InteractionRequired;
    }
    if desc.contains("AADSTS65004") {
        return OAuthFailure::Denied;
    }
    match error.as_str() {
        "access_denied" => OAuthFailure::Denied,
        "admin_policy_enforced" | "org_internal" | "admin_consent_required" => OAuthFailure::AdminRequired,
        "consent_required" => OAuthFailure::ConsentRequired,
        "interaction_required" | "login_required" => OAuthFailure::InteractionRequired,
        "invalid_grant" => OAuthFailure::ReauthRequired,
        "invalid_client"
        | "unauthorized_client"
        | "invalid_scope"
        | "unsupported_response_type"
        | "redirect_uri_mismatch"
        | "invalid_request" => OAuthFailure::ConfigurationError,
        "temporarily_unavailable" | "server_error" => OAuthFailure::NetworkError,
        _ => OAuthFailure::Denied,
    }
}

// ---------------------------------------------------------------------------
// PKCE, state, URL building
// ---------------------------------------------------------------------------

/// Cryptographically random, URL-safe token of `bytes` random bytes.
pub fn random_url_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).expect("OS random number generator unavailable");
    URL_SAFE_NO_PAD.encode(buf)
}

/// RFC 7636 S256 code challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Percent-encode a query component (RFC 3986 unreserved characters kept).
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decode an `application/x-www-form-urlencoded` component.
pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

/// Per-attempt secrets. Never emitted or logged.
pub struct AuthorizationSession {
    pub state: String,
    pub nonce: String,
    pub code_verifier: String,
    pub redirect_uri: String,
}

impl AuthorizationSession {
    pub fn new(redirect_uri: String) -> Self {
        Self {
            state: random_url_token(32),
            nonce: random_url_token(32),
            code_verifier: random_url_token(32),
            redirect_uri,
        }
    }
}

/// Build the authorization URL opened in the system browser.
pub fn build_authorization_url(
    profile: &ProviderProfile,
    session: &AuthorizationSession,
    login_hint: Option<&str>,
) -> String {
    let mut params: Vec<(String, String)> = vec![
        ("response_type".into(), "code".into()),
        ("client_id".into(), profile.client_id.clone()),
        ("redirect_uri".into(), session.redirect_uri.clone()),
        ("scope".into(), profile.scopes.join(" ")),
        ("state".into(), session.state.clone()),
        ("nonce".into(), session.nonce.clone()),
        ("code_challenge".into(), pkce_challenge(&session.code_verifier)),
        ("code_challenge_method".into(), "S256".into()),
    ];
    if let Some(hint) = login_hint.map(str::trim).filter(|h| !h.is_empty()) {
        params.push(("login_hint".into(), hint.to_string()));
    }
    params.extend(profile.extra_authorization_params.iter().cloned());
    let query: Vec<String> =
        params.iter().map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v))).collect();
    format!("{}?{}", profile.authorization_endpoint, query.join("&"))
}

// ---------------------------------------------------------------------------
// Loopback redirect listener
// ---------------------------------------------------------------------------

/// Result of a correlated callback.
#[derive(Debug, PartialEq, Eq)]
pub enum CallbackResult {
    Code(String),
    ProviderError { error: String, description: String },
    Invalid,
}

/// One-shot loopback listener on `127.0.0.1` with a random port.
pub struct LoopbackListener {
    listener: TcpListener,
    redirect_uri: String,
}

const PAGE_DONE: &str = "<!doctype html><html lang=\"cs\"><meta charset=\"utf-8\"><title>EasyMail</title>\
<h1>Přihlášení bylo předáno aplikaci EasyMail</h1><p>Toto okno prohlížeče můžete zavřít a vrátit se do EasyMail.</p></html>";
const PAGE_FAILED: &str = "<!doctype html><html lang=\"cs\"><meta charset=\"utf-8\"><title>EasyMail</title>\
<h1>Přihlášení nebylo dokončeno</h1><p>Vraťte se do aplikace EasyMail, kde uvidíte důvod a další postup.</p></html>";
const PAGE_BAD: &str = "<!doctype html><html lang=\"cs\"><meta charset=\"utf-8\"><title>EasyMail</title>\
<h1>Neplatný požadavek</h1></html>";

impl LoopbackListener {
    pub fn bind(redirect_host: &str) -> Result<Self, OAuthFailure> {
        // Only loopback is ever bound, regardless of configuration.
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| OAuthFailure::NetworkError)?;
        listener.set_nonblocking(true).map_err(|_| OAuthFailure::NetworkError)?;
        let port = listener.local_addr().map_err(|_| OAuthFailure::NetworkError)?.port();
        let host = if redirect_host == "localhost" { "localhost" } else { "127.0.0.1" };
        Ok(Self { listener, redirect_uri: format!("http://{host}:{port}{CALLBACK_PATH}") })
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Accept pending connections. Requests for other paths or with a
    /// non-matching `state` are answered and ignored (they could come from
    /// another local process), so they cannot abort the attempt.
    pub fn poll(&self, expected_state: &str) -> Option<CallbackResult> {
        loop {
            let (stream, _) = match self.listener.accept() {
                Ok(conn) => conn,
                Err(_) => return None,
            };
            if let Some(result) = handle_connection(stream, expected_state) {
                return Some(result);
            }
        }
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn handle_connection(mut stream: TcpStream, expected_state: &str) -> Option<CallbackResult> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    // Limit the request line length; never echo or log it (it carries the code).
    if reader.by_ref().take(8192).read_line(&mut request_line).is_err() {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method != "GET" || path != CALLBACK_PATH {
        respond(&mut stream, "404 Not Found", PAGE_BAD);
        return None;
    }
    let params = parse_query(query);
    let state_ok = params.get("state").is_some_and(|s| constant_time_eq(s.as_bytes(), expected_state.as_bytes()));
    if !state_ok {
        respond(&mut stream, "400 Bad Request", PAGE_BAD);
        return None;
    }
    if let Some(error) = params.get("error") {
        respond(&mut stream, "200 OK", PAGE_FAILED);
        return Some(CallbackResult::ProviderError {
            error: error.clone(),
            description: params.get("error_description").cloned().unwrap_or_default(),
        });
    }
    match params.get("code").filter(|c| !c.is_empty()) {
        Some(code) => {
            respond(&mut stream, "200 OK", PAGE_DONE);
            Some(CallbackResult::Code(code.clone()))
        }
        None => {
            respond(&mut stream, "400 Bad Request", PAGE_FAILED);
            Some(CallbackResult::Invalid)
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---------------------------------------------------------------------------
// Token endpoint
// ---------------------------------------------------------------------------

/// HTTP transport for the token endpoint (injectable for tests).
pub trait TokenTransport: Send + Sync {
    /// POST an urlencoded form; returns (status, body).
    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<(u16, String), OAuthFailure>;
}

/// Production transport: HTTPS only, system TLS validation (no downgrade).
pub struct HttpsTransport {
    agent: ureq::Agent,
}

impl HttpsTransport {
    pub fn new() -> Result<Self, OAuthFailure> {
        let tls = native_tls::TlsConnector::new().map_err(|_| OAuthFailure::NetworkError)?;
        let agent = ureq::AgentBuilder::new()
            .tls_connector(std::sync::Arc::new(tls))
            .timeout(Duration::from_secs(30))
            .redirects(0)
            .build();
        Ok(Self { agent })
    }
}

impl TokenTransport for HttpsTransport {
    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<(u16, String), OAuthFailure> {
        if !url.starts_with("https://") {
            return Err(OAuthFailure::ConfigurationError);
        }
        match self.agent.post(url).send_form(form) {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.into_string().map_err(|_| OAuthFailure::NetworkError)?;
                Ok((status, body))
            }
            Err(ureq::Error::Status(status, resp)) => Ok((status, resp.into_string().unwrap_or_default())),
            Err(ureq::Error::Transport(_)) => Err(OAuthFailure::NetworkError),
        }
    }
}

/// Token endpoint response. `Debug` is redacted.
#[derive(Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub id_token: Option<String>,
    /// Space-separated scopes actually granted (RFC 6749 §5.1).
    #[serde(default)]
    pub scope: Option<String>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

fn parse_token_response(status: u16, body: &str) -> Result<TokenResponse, OAuthFailure> {
    if (200..300).contains(&status) {
        let parsed: TokenResponse = serde_json::from_str(body).map_err(|_| OAuthFailure::TokenExchangeFailed)?;
        if parsed.access_token.is_empty() {
            return Err(OAuthFailure::TokenExchangeFailed);
        }
        return Ok(parsed);
    }
    let value: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let error = value.get("error").and_then(|v| v.as_str()).unwrap_or("");
    let desc = value.get("error_description").and_then(|v| v.as_str()).unwrap_or("");
    match classify_provider_error(error, desc) {
        OAuthFailure::Denied if error.is_empty() => Err(OAuthFailure::TokenExchangeFailed),
        other => Err(other),
    }
}

fn client_form<'a>(profile: &'a ProviderProfile, form: &mut Vec<(&'a str, &'a str)>) {
    form.push(("client_id", profile.client_id.as_str()));
    if let Some(secret) = profile.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
}

/// Exchange an authorization code (with the PKCE verifier) for tokens.
pub fn exchange_code(
    profile: &ProviderProfile,
    transport: &dyn TokenTransport,
    session: &AuthorizationSession,
    code: &str,
) -> Result<TokenResponse, OAuthFailure> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", session.redirect_uri.as_str()),
        ("code_verifier", session.code_verifier.as_str()),
    ];
    client_form(profile, &mut form);
    let (status, body) = transport.post_form(&profile.token_endpoint, &form)?;
    parse_token_response(status, &body)
}

/// Scopes without which the account cannot read or send mail. OIDC scopes
/// (`openid`, `email`, `profile`, `offline_access`) are excluded: providers
/// report them inconsistently in the token response.
fn mail_scopes(profile: &ProviderProfile) -> impl Iterator<Item = &str> {
    profile
        .scopes
        .iter()
        .map(String::as_str)
        .filter(|s| !matches!(*s, "openid" | "email" | "profile" | "offline_access"))
}

/// Google lets the user leave the mailbox permission unticked on its consent
/// screen and still returns a code; the token response then lists only the
/// granted scopes. Without `https://mail.google.com/` IMAP and SMTP would
/// reject the token, so such a grant is refused before anything is stored.
/// Microsoft has no per-scope consent; its response is not checked.
pub fn check_granted_scopes(profile: &ProviderProfile, tokens: &TokenResponse) -> Result<(), OAuthFailure> {
    if profile.provider != OAuthProvider::Google {
        return Ok(());
    }
    let Some(granted) = tokens.scope.as_deref() else {
        return Ok(()); // RFC 6749 §5.1: omitted scope means "as requested".
    };
    let granted: Vec<&str> = granted.split_whitespace().collect();
    if mail_scopes(profile).all(|s| granted.contains(&s)) {
        Ok(())
    } else {
        Err(OAuthFailure::ScopeNotGranted)
    }
}

/// Obtain a new access token with a refresh token.
pub fn refresh_access_token(
    profile: &ProviderProfile,
    transport: &dyn TokenTransport,
    refresh_token: &str,
) -> Result<TokenResponse, OAuthFailure> {
    let scope = profile.scopes.join(" ");
    let mut form = vec![("grant_type", "refresh_token"), ("refresh_token", refresh_token)];
    if profile.provider == OAuthProvider::Microsoft {
        form.push(("scope", scope.as_str()));
    }
    client_form(profile, &mut form);
    let (status, body) = transport.post_form(&profile.token_endpoint, &form)?;
    parse_token_response(status, &body)
}

// ---------------------------------------------------------------------------
// ID token (identity) validation
// ---------------------------------------------------------------------------

/// Identity proven by the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifiedIdentity {
    pub email: String,
    pub subject: String,
}

fn decode_jwt_claims(token: &str) -> Option<serde_json::Value> {
    let mut parts = token.split('.');
    let (_header, payload, _sig) = (parts.next()?, parts.next()?, parts.next()?);
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Validate the ID token claims (OIDC Core §3.1.3.7).
///
/// The ID token is received directly from the token endpoint over a
/// TLS-validated connection, so per OIDC Core §3.1.3.7 (6) TLS server
/// validation stands in for signature verification. Issuer, audience,
/// expiry and nonce are always checked.
pub fn verify_id_token(
    profile: &ProviderProfile,
    id_token: &str,
    expected_nonce: &str,
    now_unix: i64,
) -> Result<VerifiedIdentity, OAuthFailure> {
    let claims = decode_jwt_claims(id_token).ok_or(OAuthFailure::InvalidIdentity)?;
    let claim = |name: &str| claims.get(name).and_then(|v| v.as_str()).unwrap_or("").to_string();

    let iss = claim("iss");
    let issuer_ok = match profile.provider {
        OAuthProvider::Google => iss == "https://accounts.google.com" || iss == "accounts.google.com",
        OAuthProvider::Microsoft => {
            let tid = claim("tid");
            !tid.is_empty() && iss == format!("https://login.microsoftonline.com/{tid}/v2.0")
        }
    };
    let audience_ok = match claims.get("aud") {
        Some(serde_json::Value::String(a)) => a == &profile.client_id,
        Some(serde_json::Value::Array(list)) => list.iter().any(|a| a.as_str() == Some(profile.client_id.as_str())),
        _ => false,
    };
    let exp = claims.get("exp").and_then(|v| v.as_i64()).unwrap_or(0);
    let nonce_ok = constant_time_eq(claim("nonce").as_bytes(), expected_nonce.as_bytes());
    if !issuer_ok || !audience_ok || exp + 60 < now_unix || !nonce_ok {
        return Err(OAuthFailure::InvalidIdentity);
    }
    if claims.get("email_verified").and_then(|v| v.as_bool()) == Some(false) {
        return Err(OAuthFailure::InvalidIdentity);
    }

    let mut email = claim("email");
    if email.is_empty() && profile.provider == OAuthProvider::Microsoft {
        email = claim("preferred_username");
    }
    let email = email.trim().to_string();
    if !email.contains('@') || claim("sub").is_empty() {
        return Err(OAuthFailure::InvalidIdentity);
    }
    Ok(VerifiedIdentity { email, subject: claim("sub") })
}

// ---------------------------------------------------------------------------
// Authorization flow
// ---------------------------------------------------------------------------

/// Grant obtained from a completed authorization. `Debug` is redacted.
#[derive(Clone)]
pub struct AuthorizedGrant {
    pub provider: OAuthProvider,
    pub identity: VerifiedIdentity,
    pub tokens: TokenResponse,
}

impl std::fmt::Debug for AuthorizedGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedGrant")
            .field("provider", &self.provider)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// Progress notifications during authorization (no secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowProgress {
    /// Open this URL in the system browser.
    OpenBrowser { authorization_url: String },
}

/// Run one authorization attempt: bind the loopback listener, publish the
/// browser URL, wait for the correlated callback (honouring cancellation and
/// timeout), exchange the code and validate the identity.
pub fn run_authorization(
    profile: &ProviderProfile,
    transport: &dyn TokenTransport,
    login_hint: Option<&str>,
    timeout: Duration,
    cancel: &AtomicBool,
    mut progress: impl FnMut(FlowProgress),
) -> Result<AuthorizedGrant, OAuthFailure> {
    let listener = LoopbackListener::bind(&profile.redirect_host)?;
    let session = AuthorizationSession::new(listener.redirect_uri().to_string());
    progress(FlowProgress::OpenBrowser { authorization_url: build_authorization_url(profile, &session, login_hint) });

    let deadline = Instant::now() + timeout;
    let callback = loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(OAuthFailure::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(OAuthFailure::TimedOut);
        }
        if let Some(result) = listener.poll(&session.state) {
            break result;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(listener);

    let code = match callback {
        CallbackResult::Code(code) => code,
        CallbackResult::ProviderError { error, description } => {
            return Err(classify_provider_error(&error, &description));
        }
        CallbackResult::Invalid => return Err(OAuthFailure::InvalidCallback),
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(OAuthFailure::Cancelled);
    }

    let tokens = exchange_code(profile, transport, &session, &code)?;
    check_granted_scopes(profile, &tokens)?;
    let id_token = tokens.id_token.as_deref().ok_or(OAuthFailure::InvalidIdentity)?;
    let identity = verify_id_token(profile, id_token, &session.nonce, chrono::Utc::now().timestamp())?;
    if tokens.refresh_token.as_deref().unwrap_or("").is_empty() {
        // Without a refresh token the account would stop working within an hour.
        return Err(OAuthFailure::TokenExchangeFailed);
    }
    Ok(AuthorizedGrant { provider: profile.provider, identity, tokens })
}

// ---------------------------------------------------------------------------
// Grant persistence and access tokens
// ---------------------------------------------------------------------------

/// What is persisted in the OS credential store for an OAuth account.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredGrant {
    pub provider: OAuthProvider,
    pub email: String,
    pub refresh_token: String,
}

/// Store the grant for an account (verified write). Access tokens are not persisted.
pub fn store_grant(store: &dyn SecretStore, account_id: &str, grant: &AuthorizedGrant) -> Result<(), OAuthFailure> {
    let stored = StoredGrant {
        provider: grant.provider,
        email: grant.identity.email.clone(),
        refresh_token: grant.tokens.refresh_token.clone().unwrap_or_default(),
    };
    let bytes = serde_json::to_vec(&stored).map_err(|_| OAuthFailure::TokenStorageError)?;
    store_verified(store, &oauth_grant_key(account_id), &bytes).map_err(|_| OAuthFailure::TokenStorageError)
}

pub fn load_grant(store: &dyn SecretStore, account_id: &str) -> Result<Option<StoredGrant>, OAuthFailure> {
    match store.retrieve(&oauth_grant_key(account_id)) {
        Ok(Some(bytes)) => serde_json::from_slice(&bytes).map(Some).map_err(|_| OAuthFailure::TokenStorageError),
        Ok(None) => Ok(None),
        Err(_) => Err(OAuthFailure::TokenStorageError),
    }
}

/// In-memory access token cache (never persisted).
#[derive(Default)]
pub struct AccessTokenCache {
    entries: Mutex<HashMap<String, (String, Instant)>>,
}

impl AccessTokenCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&self, account_id: &str, token: &str, expires_in: Option<u64>) {
        let lifetime = Duration::from_secs(expires_in.unwrap_or(3600).saturating_sub(60));
        self.entries.lock().unwrap().insert(account_id.to_string(), (token.to_string(), Instant::now() + lifetime));
    }

    pub fn get(&self, account_id: &str) -> Option<String> {
        let entries = self.entries.lock().unwrap();
        entries.get(account_id).filter(|(_, until)| Instant::now() < *until).map(|(t, _)| t.clone())
    }

    pub fn remove(&self, account_id: &str) {
        self.entries.lock().unwrap().remove(account_id);
    }
}

/// Return `(email, access_token)` for an OAuth account, refreshing when needed.
/// A rotated refresh token is stored back (verified). Never falls back to a password.
pub fn access_token_for(
    store: &dyn SecretStore,
    cache: &AccessTokenCache,
    transport: &dyn TokenTransport,
    resolve_profile: &dyn Fn(OAuthProvider) -> Option<ProviderProfile>,
    account_id: &str,
) -> Result<(String, String), OAuthFailure> {
    let grant = load_grant(store, account_id)?.ok_or(OAuthFailure::ReauthRequired)?;
    if let Some(token) = cache.get(account_id) {
        return Ok((grant.email, token));
    }
    let profile = resolve_profile(grant.provider).ok_or(OAuthFailure::NotConfigured)?;
    let tokens = refresh_access_token(&profile, transport, &grant.refresh_token)?;
    if let Some(new_refresh) = tokens.refresh_token.as_deref().filter(|r| !r.is_empty())
        && new_refresh != grant.refresh_token
    {
        let updated = StoredGrant { refresh_token: new_refresh.to_string(), ..grant.clone() };
        let bytes = serde_json::to_vec(&updated).map_err(|_| OAuthFailure::TokenStorageError)?;
        store_verified(store, &oauth_grant_key(account_id), &bytes).map_err(|_| OAuthFailure::TokenStorageError)?;
    }
    cache.put(account_id, &tokens.access_token, tokens.expires_in);
    Ok((grant.email, tokens.access_token))
}

// ---------------------------------------------------------------------------
// Core runtime: commands `oauth.start` / `oauth.confirm_identity`
// ---------------------------------------------------------------------------

/// Resolves the provider profile (official build configuration by default).
pub type ProfileResolver = dyn Fn(OAuthProvider) -> Option<ProviderProfile> + Send + Sync;

struct PendingGrant {
    grant: AuthorizedGrant,
    created: Instant,
}

/// How long an authorized-but-unconfirmed grant (identity mismatch) is kept.
const PENDING_GRANT_TTL: Duration = Duration::from_secs(600);

/// Transport used when the TLS stack cannot be initialised.
struct UnavailableTransport;
impl TokenTransport for UnavailableTransport {
    fn post_form(&self, _: &str, _: &[(&str, &str)]) -> Result<(u16, String), OAuthFailure> {
        Err(OAuthFailure::NetworkError)
    }
}

/// OAuth state owned by the core: one authorization attempt at a time,
/// unconfirmed grants, and the in-memory access token cache.
pub struct OAuthRuntime {
    pub transport: std::sync::Arc<dyn TokenTransport>,
    pub resolve: std::sync::Arc<ProfileResolver>,
    pub cache: AccessTokenCache,
    pub timeout: Duration,
    active: AtomicBool,
    pending: Mutex<HashMap<String, PendingGrant>>,
}

impl Default for OAuthRuntime {
    fn default() -> Self {
        let transport: std::sync::Arc<dyn TokenTransport> = match HttpsTransport::new() {
            Ok(t) => std::sync::Arc::new(t),
            Err(_) => std::sync::Arc::new(UnavailableTransport),
        };
        Self::new(transport, std::sync::Arc::new(official_profile), DEFAULT_AUTHORIZATION_TIMEOUT)
    }
}

/// Server settings sent to the UI together with a stored grant.
fn account_settings(profile: &ProviderProfile) -> serde_json::Value {
    serde_json::json!({
        "imap_host": profile.imap_host, "imap_port": profile.imap_port, "imap_tls": "ssl_tls",
        "smtp_host": profile.smtp_host, "smtp_port": profile.smtp_port,
        "smtp_tls": if profile.smtp_port == 465 { "ssl_tls" } else { "starttls" },
    })
}

fn failure_payload(provider: OAuthProvider, failure: OAuthFailure) -> serde_json::Value {
    serde_json::json!({
        "state": failure.as_str(),
        "provider": provider.as_str(),
        "message_key": format!("oauth.{}", failure.as_str()),
    })
}

struct ResetOnDrop<'a>(&'a AtomicBool);
impl Drop for ResetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl OAuthRuntime {
    pub fn new(
        transport: std::sync::Arc<dyn TokenTransport>,
        resolve: std::sync::Arc<ProfileResolver>,
        timeout: Duration,
    ) -> Self {
        Self {
            transport,
            resolve,
            cache: AccessTokenCache::new(),
            timeout,
            active: AtomicBool::new(false),
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Whether the provider has a client registration in this build.
    pub fn is_configured(&self, provider: OAuthProvider) -> bool {
        (self.resolve)(provider).is_some()
    }

    /// `(email, access_token)` for an OAuth account (refreshing when needed).
    pub fn access_token(&self, store: &dyn SecretStore, account_id: &str) -> Result<(String, String), OAuthFailure> {
        access_token_for(store, &self.cache, self.transport.as_ref(), self.resolve.as_ref(), account_id)
    }

    /// Remove local OAuth state for an account (remote consent is not revoked).
    pub fn forget_account(&self, store: &dyn SecretStore, account_id: &str) {
        self.cache.remove(account_id);
        let _ = store.delete(&oauth_grant_key(account_id));
    }

    fn store_and_report(
        &self,
        store: &dyn SecretStore,
        grant: &AuthorizedGrant,
        account_id: Option<String>,
        emit: &dyn Fn(&str, serde_json::Value),
    ) {
        let account_id = account_id
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| easymail_crypto::deterministic_account_id(&grant.identity.email));
        match store_grant(store, &account_id, grant) {
            Ok(()) => {
                self.cache.put(&account_id, &grant.tokens.access_token, grant.tokens.expires_in);
                let settings = (self.resolve)(grant.provider).map(|p| account_settings(&p)).unwrap_or_default();
                emit(
                    "oauth.token_stored",
                    serde_json::json!({
                        "state": "token_stored",
                        "account_id": account_id,
                        "provider": grant.provider.as_str(),
                        "email_address": grant.identity.email,
                        "auth_method": "oauth2",
                        "settings": settings,
                    }),
                );
            }
            Err(f) => emit("oauth.failed", failure_payload(grant.provider, f)),
        }
    }

    /// Handle `oauth.start` (blocking; run on a blocking thread).
    ///
    /// Params: `provider`, optional `email_hint`, optional `account_id`
    /// (re-authentication of an existing account with the same address).
    pub fn start(
        &self,
        store: &dyn SecretStore,
        request_id: &str,
        params: &serde_json::Value,
        cancel: &AtomicBool,
        emit: &dyn Fn(&str, serde_json::Value),
    ) {
        let provider_name = params.get("provider").and_then(|v| v.as_str()).unwrap_or("");
        let Some(provider) = OAuthProvider::parse(provider_name) else {
            emit(
                "oauth.failed",
                serde_json::json!({
                    "state": OAuthFailure::ConfigurationError.as_str(),
                    "message_key": "oauth.unknown_provider",
                }),
            );
            return;
        };
        let Some(profile) = (self.resolve)(provider) else {
            emit("oauth.failed", failure_payload(provider, OAuthFailure::NotConfigured));
            return;
        };
        // Retrying must never create concurrent attempts (§27.6).
        if self.active.swap(true, Ordering::SeqCst) {
            emit("oauth.failed", failure_payload(provider, OAuthFailure::AlreadyInProgress));
            return;
        }
        let _reset = ResetOnDrop(&self.active);

        let email_hint =
            params.get("email_hint").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let account_id = params.get("account_id").and_then(|v| v.as_str()).map(str::to_string);

        let result = run_authorization(
            &profile,
            self.transport.as_ref(),
            email_hint.as_deref(),
            self.timeout,
            cancel,
            |FlowProgress::OpenBrowser { authorization_url }| {
                emit(
                    "oauth.browser_ready",
                    serde_json::json!({
                        "state": "waiting_for_browser",
                        "provider": provider.as_str(),
                        "authorization_url": authorization_url,
                        "permissions": profile.permissions_description_cs,
                        "timeout_seconds": self.timeout.as_secs(),
                    }),
                );
            },
        );

        let grant = match result {
            Ok(grant) => grant,
            Err(f) => {
                emit("oauth.failed", failure_payload(provider, f));
                return;
            }
        };

        let authorized = grant.identity.email.to_ascii_lowercase();
        let expected = email_hint.as_deref().unwrap_or("").to_ascii_lowercase();
        let reauthenticating = account_id.as_deref().is_some_and(|a| !a.trim().is_empty());
        if reauthenticating && expected != authorized {
            // Re-authentication must renew the same mailbox; another account's
            // tokens are never attached to an existing account (§27.6 step 6).
            emit(
                "oauth.failed",
                serde_json::json!({
                    "state": "wrong_account",
                    "provider": provider.as_str(),
                    "message_key": "oauth.wrong_account",
                    "expected_email": expected,
                    "authorized_email": grant.identity.email,
                }),
            );
            return;
        }
        if !expected.is_empty() && expected != authorized {
            // A different address was authorized: explicit confirmation (§27.6 step 6).
            emit(
                "oauth.identity_mismatch",
                serde_json::json!({
                    "state": "identity_mismatch",
                    "provider": provider.as_str(),
                    "authorization_id": request_id,
                    "expected_email": expected,
                    "authorized_email": grant.identity.email,
                }),
            );
            let mut pending = self.pending.lock().unwrap();
            pending.retain(|_, p| p.created.elapsed() < PENDING_GRANT_TTL);
            pending.insert(request_id.to_string(), PendingGrant { grant, created: Instant::now() });
            return;
        }
        self.store_and_report(store, &grant, account_id, emit);
    }

    /// Handle `oauth.confirm_identity` with params `authorization_id`, `accept`.
    pub fn confirm_identity(
        &self,
        store: &dyn SecretStore,
        params: &serde_json::Value,
        emit: &dyn Fn(&str, serde_json::Value),
    ) {
        let id = params.get("authorization_id").and_then(|v| v.as_str()).unwrap_or("");
        let accept = params.get("accept").and_then(|v| v.as_bool()).unwrap_or(false);
        let pending = self.pending.lock().unwrap().remove(id);
        let Some(pending) = pending.filter(|p| p.created.elapsed() < PENDING_GRANT_TTL) else {
            emit(
                "oauth.failed",
                serde_json::json!({
                    "state": OAuthFailure::TimedOut.as_str(),
                    "message_key": "oauth.timed_out",
                    "authorization_id": id,
                }),
            );
            return;
        };
        if !accept {
            emit("oauth.discarded", serde_json::json!({ "state": "identity_rejected", "authorization_id": id }));
            return;
        }
        // The account is identified by the authorized address, never the typed one.
        self.store_and_report(store, &pending.grant, None, emit);
    }
}

/// SASL XOAUTH2 initial response (base64) for IMAP `AUTHENTICATE` / SMTP `AUTH`.
pub fn xoauth2_initial_response(email: &str, access_token: &str) -> String {
    use base64::engine::general_purpose::STANDARD;
    STANDARD.encode(format!("user={email}\x01auth=Bearer {access_token}\x01\x01"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use easymail_crypto::InMemorySecretStore;
    use std::sync::Arc;

    fn jwt(claims: serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("{header}.{body}.c2ln")
    }

    pub(crate) fn google() -> ProviderProfile {
        google_profile("client-123.apps.googleusercontent.com".into(), Some("not-secret".into()))
    }

    fn microsoft() -> ProviderProfile {
        microsoft_profile("ms-client-id".into(), "common")
    }

    #[test]
    fn pkce_matches_rfc7636_test_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            // RFC 7636 Appendix B.
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn random_tokens_are_unique_and_url_safe() {
        let a = random_url_token(32);
        let b = random_url_token(32);
        assert_ne!(a, b);
        assert_eq!(a.len(), 43);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn percent_encoding_roundtrips() {
        let raw = "a b/c?d=e&f+ž";
        assert_eq!(percent_decode(&percent_encode(raw)), raw);
        assert_eq!(percent_encode("https://mail.google.com/"), "https%3A%2F%2Fmail.google.com%2F");
    }

    #[test]
    fn authorization_url_contains_pkce_state_nonce_and_minimum_scopes() {
        let profile = google();
        let session = AuthorizationSession::new("http://127.0.0.1:5555/oauth2/callback".into());
        let url = build_authorization_url(&profile, &session, Some("jan@gmail.com"));
        let (base, query) = url.split_once('?').unwrap();
        assert_eq!(base, "https://accounts.google.com/o/oauth2/v2/auth");
        let q = parse_query(query);
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["code_challenge"], pkce_challenge(&session.code_verifier));
        assert_eq!(q["state"], session.state);
        assert_eq!(q["nonce"], session.nonce);
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:5555/oauth2/callback");
        assert_eq!(q["scope"], "openid email https://mail.google.com/");
        assert_eq!(q["login_hint"], "jan@gmail.com");
        assert_eq!(q["access_type"], "offline");
        assert!(!url.contains(&session.code_verifier), "verifier must never leave the core");
        assert!(!q.contains_key("client_secret"));
    }

    #[test]
    fn microsoft_profile_requests_only_imap_smtp_and_identity_scopes() {
        let p = microsoft();
        assert_eq!(
            p.scopes,
            vec![
                "openid",
                "email",
                "offline_access",
                "https://outlook.office.com/IMAP.AccessAsUser.All",
                "https://outlook.office.com/SMTP.Send"
            ]
        );
        assert!(p.authorization_endpoint.starts_with("https://login.microsoftonline.com/common/"));
        assert!(p.client_secret.is_none());
        // A malformed tenant from configuration never alters the endpoint host/path.
        let bad = microsoft_profile("x".into(), "evil/../../x");
        assert!(bad.authorization_endpoint.contains("/common/"));
    }

    #[test]
    fn provider_errors_map_to_distinct_states() {
        assert_eq!(classify_provider_error("access_denied", ""), OAuthFailure::Denied);
        assert_eq!(classify_provider_error("admin_policy_enforced", ""), OAuthFailure::AdminRequired);
        assert_eq!(
            classify_provider_error("access_denied", "AADSTS90094: Admin consent is required"),
            OAuthFailure::AdminRequired
        );
        assert_eq!(classify_provider_error("consent_required", ""), OAuthFailure::ConsentRequired);
        assert_eq!(
            classify_provider_error("interaction_required", "AADSTS53003 conditional access"),
            OAuthFailure::InteractionRequired
        );
        assert_eq!(classify_provider_error("invalid_grant", ""), OAuthFailure::ReauthRequired);
        assert_eq!(classify_provider_error("invalid_client", ""), OAuthFailure::ConfigurationError);
    }

    fn id_claims(profile: &ProviderProfile, nonce: &str) -> serde_json::Value {
        let now = chrono::Utc::now().timestamp();
        match profile.provider {
            OAuthProvider::Google => serde_json::json!({
                "iss": "https://accounts.google.com", "aud": profile.client_id, "sub": "1001",
                "email": "Jan@gmail.com", "email_verified": true, "nonce": nonce, "exp": now + 3600
            }),
            OAuthProvider::Microsoft => serde_json::json!({
                "iss": "https://login.microsoftonline.com/tid-1/v2.0", "tid": "tid-1",
                "aud": profile.client_id, "sub": "s-1", "preferred_username": "eva@firma.cz",
                "nonce": nonce, "exp": now + 3600
            }),
        }
    }

    #[test]
    fn id_token_validation_checks_issuer_audience_expiry_nonce() {
        let now = chrono::Utc::now().timestamp();
        for profile in [google(), microsoft()] {
            let good = jwt(id_claims(&profile, "n-1"));
            let identity = verify_id_token(&profile, &good, "n-1", now).unwrap();
            assert!(identity.email.contains('@'));

            assert_eq!(verify_id_token(&profile, &good, "other", now), Err(OAuthFailure::InvalidIdentity));
            let mut c = id_claims(&profile, "n-1");
            c["aud"] = serde_json::json!("someone-else");
            assert!(verify_id_token(&profile, &jwt(c), "n-1", now).is_err());
            let mut c = id_claims(&profile, "n-1");
            c["iss"] = serde_json::json!("https://evil.example");
            assert!(verify_id_token(&profile, &jwt(c), "n-1", now).is_err());
            let mut c = id_claims(&profile, "n-1");
            c["exp"] = serde_json::json!(now - 3600);
            assert!(verify_id_token(&profile, &jwt(c), "n-1", now).is_err());
        }
        let mut c = id_claims(&google(), "n");
        c["email_verified"] = serde_json::json!(false);
        assert!(verify_id_token(&google(), &jwt(c), "n", now).is_err());
        assert!(verify_id_token(&google(), "not-a-jwt", "n", now).is_err());
    }

    /// Fake token endpoint that issues tokens bound to the PKCE verifier.
    pub(crate) struct FakeTokenEndpoint {
        profile: ProviderProfile,
        pub(crate) expected_challenge: Mutex<Option<String>>,
        pub(crate) nonce: Mutex<Option<String>>,
        pub(crate) calls: Mutex<Vec<HashMap<String, String>>>,
        refresh_error: Option<&'static str>,
        pub(crate) granted_scope: Option<&'static str>,
    }

    impl FakeTokenEndpoint {
        pub(crate) fn new(profile: ProviderProfile) -> Self {
            Self {
                profile,
                expected_challenge: Mutex::new(None),
                nonce: Mutex::new(None),
                calls: Mutex::new(Vec::new()),
                refresh_error: None,
                granted_scope: None,
            }
        }
    }

    impl TokenTransport for FakeTokenEndpoint {
        fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<(u16, String), OAuthFailure> {
            assert_eq!(url, self.profile.token_endpoint);
            let f: HashMap<String, String> = form.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            self.calls.lock().unwrap().push(f.clone());
            match f["grant_type"].as_str() {
                "authorization_code" => {
                    let challenge = self.expected_challenge.lock().unwrap().clone().unwrap();
                    if pkce_challenge(&f["code_verifier"]) != challenge || f["code"] != "auth-code-1" {
                        return Ok((400, r#"{"error":"invalid_grant"}"#.into()));
                    }
                    let nonce = self.nonce.lock().unwrap().clone().unwrap();
                    let mut body = serde_json::json!({
                        "access_token": "at-1", "refresh_token": "rt-1", "expires_in": 3600,
                        "id_token": jwt(id_claims(&self.profile, &nonce)),
                    });
                    if let Some(scope) = self.granted_scope {
                        body["scope"] = scope.into();
                    }
                    Ok((200, body.to_string()))
                }
                "refresh_token" => {
                    if let Some(err) = self.refresh_error {
                        return Ok((400, format!(r#"{{"error":"{err}"}}"#)));
                    }
                    Ok((200, r#"{"access_token":"at-2","refresh_token":"rt-2","expires_in":3600}"#.into()))
                }
                _ => Ok((400, r#"{"error":"unsupported_grant_type"}"#.into())),
            }
        }
    }

    /// Simulate the browser: parse the auth URL and call the redirect URI.
    pub(crate) fn browser_redirect(auth_url: &str, query_override: Option<&str>) -> u16 {
        let q = parse_query(auth_url.split_once('?').unwrap().1);
        let redirect = q["redirect_uri"].clone();
        let rest = redirect.strip_prefix("http://").unwrap();
        let (hostport, path) = rest.split_once('/').unwrap();
        let query = query_override
            .map(|s| s.replace("{state}", &q["state"]))
            .unwrap_or_else(|| format!("code=auth-code-1&state={}", percent_encode(&q["state"])));
        let mut stream = TcpStream::connect(hostport.replace("localhost", "127.0.0.1")).unwrap();
        write!(stream, "GET /{path}?{query} HTTP/1.1\r\nHost: {hostport}\r\n\r\n").unwrap();
        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp);
        resp.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0)
    }

    fn run_with_browser(
        profile: ProviderProfile,
        endpoint: Arc<FakeTokenEndpoint>,
        browser_calls: Vec<Option<&'static str>>,
    ) -> (Result<AuthorizedGrant, OAuthFailure>, Vec<u16>) {
        let cancel = AtomicBool::new(false);
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let statuses_c = statuses.clone();
        let endpoint_c = endpoint.clone();
        let result = run_authorization(
            &profile,
            endpoint.as_ref(),
            Some("jan@gmail.com"),
            Duration::from_secs(10),
            &cancel,
            move |FlowProgress::OpenBrowser { authorization_url }| {
                let q = parse_query(authorization_url.split_once('?').unwrap().1);
                *endpoint_c.expected_challenge.lock().unwrap() = Some(q["code_challenge"].clone());
                *endpoint_c.nonce.lock().unwrap() = Some(q["nonce"].clone());
                let calls = browser_calls.clone();
                let st = statuses_c.clone();
                std::thread::spawn(move || {
                    for c in calls {
                        let s = browser_redirect(&authorization_url, c);
                        st.lock().unwrap().push(s);
                    }
                });
            },
        );
        std::thread::sleep(Duration::from_millis(100));
        let s = statuses.lock().unwrap().clone();
        (result, s)
    }

    #[test]
    fn full_flow_with_fake_browser_and_token_endpoint() {
        for profile in [google(), microsoft()] {
            let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
            let (result, _) = run_with_browser(profile.clone(), endpoint.clone(), vec![None]);
            let grant = result.unwrap();
            assert_eq!(grant.tokens.refresh_token.as_deref(), Some("rt-1"));
            assert!(grant.identity.email.contains('@'));
            let calls = endpoint.calls.lock().unwrap();
            assert_eq!(calls[0]["redirect_uri"].split(':').next(), Some("http"));
            assert_eq!(calls[0].contains_key("client_secret"), profile.client_secret.is_some());
            assert!(!format!("{grant:?}").contains("rt-1"), "Debug must redact tokens");
        }
    }

    #[test]
    fn forged_state_and_wrong_path_are_ignored_until_the_real_callback() {
        let profile = google();
        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let (result, statuses) =
            run_with_browser(profile, endpoint, vec![Some("code=evil&state=forged"), Some("code=auth-code-1"), None]);
        assert!(result.is_ok(), "attacker requests must not abort the attempt");
        assert_eq!(statuses[..2], [400, 400]);
    }

    #[test]
    fn provider_error_callback_maps_to_state() {
        let profile = microsoft();
        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let (result, _) = run_with_browser(
            profile,
            endpoint,
            vec![Some("error=access_denied&error_description=AADSTS90094%20admin&state={state}")],
        );
        assert_eq!(result.unwrap_err(), OAuthFailure::AdminRequired);
    }

    #[test]
    fn google_grant_without_mailbox_scope_is_refused() {
        let profile = google();
        let mut endpoint = FakeTokenEndpoint::new(profile.clone());
        // The user left the Gmail checkbox unticked on Google's consent screen.
        endpoint.granted_scope = Some("openid https://www.googleapis.com/auth/userinfo.email");
        let (result, _) = run_with_browser(profile.clone(), Arc::new(endpoint), vec![None]);
        assert_eq!(result.unwrap_err(), OAuthFailure::ScopeNotGranted);
        assert_eq!(OAuthFailure::ScopeNotGranted.as_str(), "scope_not_granted");

        let mut endpoint = FakeTokenEndpoint::new(profile.clone());
        endpoint.granted_scope =
            Some("https://mail.google.com/ openid https://www.googleapis.com/auth/userinfo.email");
        let (result, _) = run_with_browser(profile, Arc::new(endpoint), vec![None]);
        assert!(result.is_ok(), "full grant (Google's expanded email scope) is accepted");
    }

    #[test]
    fn microsoft_scope_list_is_not_checked() {
        let mut tokens: TokenResponse = serde_json::from_str(r#"{"access_token":"a","scope":"openid"}"#).unwrap();
        assert!(check_granted_scopes(&microsoft(), &tokens).is_ok());
        assert_eq!(check_granted_scopes(&google(), &tokens), Err(OAuthFailure::ScopeNotGranted));
        tokens.scope = None;
        assert!(check_granted_scopes(&google(), &tokens).is_ok(), "omitted scope means as requested");
    }

    #[test]
    fn publishing_status_defaults_to_the_cautious_state() {
        assert_eq!(PublishingStatus::parse(None), PublishingStatus::Testing);
        assert_eq!(PublishingStatus::parse(Some("nonsense")), PublishingStatus::Testing);
        assert_eq!(PublishingStatus::parse(Some(" Verified ")), PublishingStatus::Verified);
        assert_eq!(PublishingStatus::parse(Some("unverified")), PublishingStatus::Unverified);
        assert_eq!(google().publishing_status, PublishingStatus::Testing);
        assert_eq!(microsoft().publishing_status, PublishingStatus::Verified);
    }

    #[test]
    fn callback_without_code_is_invalid() {
        let profile = google();
        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let (result, _) = run_with_browser(profile, endpoint, vec![Some("state={state}")]);
        assert_eq!(result.unwrap_err(), OAuthFailure::InvalidCallback);
    }

    #[test]
    fn cancellation_and_timeout_are_distinct() {
        let profile = google();
        let endpoint = FakeTokenEndpoint::new(profile.clone());
        let cancel = AtomicBool::new(true);
        let r = run_authorization(&profile, &endpoint, None, Duration::from_secs(5), &cancel, |_| {});
        assert_eq!(r.unwrap_err(), OAuthFailure::Cancelled);

        let cancel = AtomicBool::new(false);
        let r = run_authorization(&profile, &endpoint, None, Duration::from_millis(200), &cancel, |_| {});
        assert_eq!(r.unwrap_err(), OAuthFailure::TimedOut);
    }

    #[test]
    fn grant_is_stored_and_access_token_refreshed_with_rotation() {
        let profile = microsoft();
        let store = InMemorySecretStore::new();
        let grant = AuthorizedGrant {
            provider: OAuthProvider::Microsoft,
            identity: VerifiedIdentity { email: "eva@firma.cz".into(), subject: "s".into() },
            tokens: serde_json::from_str(r#"{"access_token":"at-1","refresh_token":"rt-1"}"#).unwrap(),
        };
        store_grant(&store, "acc:eva@firma.cz", &grant).unwrap();

        let endpoint = FakeTokenEndpoint::new(profile.clone());
        let cache = AccessTokenCache::new();
        let resolve = |_: OAuthProvider| Some(microsoft());
        let (email, token) = access_token_for(&store, &cache, &endpoint, &resolve, "acc:eva@firma.cz").unwrap();
        assert_eq!((email.as_str(), token.as_str()), ("eva@firma.cz", "at-2"));
        assert_eq!(load_grant(&store, "acc:eva@firma.cz").unwrap().unwrap().refresh_token, "rt-2");
        assert_eq!(endpoint.calls.lock().unwrap()[0]["scope"], profile.scopes.join(" "));

        // Cached: no second refresh call.
        access_token_for(&store, &cache, &endpoint, &resolve, "acc:eva@firma.cz").unwrap();
        assert_eq!(endpoint.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn revoked_refresh_token_requires_reauthentication() {
        let store = InMemorySecretStore::new();
        let grant = AuthorizedGrant {
            provider: OAuthProvider::Google,
            identity: VerifiedIdentity { email: "jan@gmail.com".into(), subject: "s".into() },
            tokens: serde_json::from_str(r#"{"access_token":"a","refresh_token":"r"}"#).unwrap(),
        };
        store_grant(&store, "acc:jan@gmail.com", &grant).unwrap();
        let mut endpoint = FakeTokenEndpoint::new(google());
        endpoint.refresh_error = Some("invalid_grant");
        let resolve = |_: OAuthProvider| Some(google());
        let err =
            access_token_for(&store, &AccessTokenCache::new(), &endpoint, &resolve, "acc:jan@gmail.com").unwrap_err();
        assert_eq!(err, OAuthFailure::ReauthRequired);
        assert_eq!(
            access_token_for(&store, &AccessTokenCache::new(), &endpoint, &resolve, "acc:none").unwrap_err(),
            OAuthFailure::ReauthRequired
        );
    }

    #[test]
    fn xoauth2_initial_response_format() {
        use base64::engine::general_purpose::STANDARD;
        let decoded = STANDARD.decode(xoauth2_initial_response("a@b.cz", "tok")).unwrap();
        assert_eq!(decoded, b"user=a@b.cz\x01auth=Bearer tok\x01\x01");
    }

    #[test]
    fn https_transport_refuses_plain_http() {
        let t = HttpsTransport::new().unwrap();
        assert_eq!(t.post_form("http://example.com/token", &[]).unwrap_err(), OAuthFailure::ConfigurationError);
    }

    fn runtime_with(endpoint: Arc<FakeTokenEndpoint>, profile: ProviderProfile) -> OAuthRuntime {
        let p = profile.clone();
        OAuthRuntime::new(
            endpoint,
            Arc::new(move |prov| (prov == p.provider).then(|| p.clone())),
            Duration::from_secs(10),
        )
    }

    /// Drive `OAuthRuntime::start` with a fake browser; return emitted events.
    fn drive_start(
        rt: &OAuthRuntime,
        endpoint: Arc<FakeTokenEndpoint>,
        store: &InMemorySecretStore,
        params: serde_json::Value,
    ) -> Vec<(String, serde_json::Value)> {
        let events = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let emit = |t: &str, p: serde_json::Value| {
            if t == "oauth.browser_ready" {
                let url = p["authorization_url"].as_str().unwrap().to_string();
                let q = parse_query(url.split_once('?').unwrap().1);
                *endpoint.expected_challenge.lock().unwrap() = Some(q["code_challenge"].clone());
                *endpoint.nonce.lock().unwrap() = Some(q["nonce"].clone());
                std::thread::spawn(move || browser_redirect(&url, None));
            }
            events.lock().unwrap().push((t.to_string(), p));
        };
        rt.start(store, "req-1", &params, &cancel, &emit);
        events.into_inner().unwrap()
    }

    #[test]
    fn runtime_stores_grant_when_identity_matches() {
        let profile = google();
        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let rt = runtime_with(endpoint.clone(), profile);
        let store = InMemorySecretStore::new();
        let events =
            drive_start(&rt, endpoint, &store, serde_json::json!({"provider": "gmail", "email_hint": "jan@gmail.com"}));
        let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(types, ["oauth.browser_ready", "oauth.token_stored"]);
        let stored = &events[1].1;
        assert_eq!(stored["account_id"], "acc:jan@gmail.com");
        assert_eq!(stored["settings"]["imap_host"], "imap.gmail.com");
        assert!(load_grant(&store, "acc:jan@gmail.com").unwrap().is_some());
        for (_, p) in &events {
            let blob = p.to_string();
            assert!(!blob.contains("rt-1") && !blob.contains("at-1"), "tokens leaked: {blob}");
        }
        // The access token from the exchange is cached; no refresh needed.
        let (email, token) = rt.access_token(&store, "acc:jan@gmail.com").unwrap();
        assert_eq!((email.as_str(), token.as_str()), ("Jan@gmail.com", "at-1"));
    }

    #[test]
    fn runtime_requires_confirmation_for_different_identity() {
        let profile = google();
        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let rt = runtime_with(endpoint.clone(), profile);
        let store = InMemorySecretStore::new();
        let events = drive_start(
            &rt,
            endpoint,
            &store,
            serde_json::json!({"provider": "google", "email_hint": "jiny@gmail.com"}),
        );
        assert_eq!(events.last().unwrap().0, "oauth.identity_mismatch");
        assert_eq!(events.last().unwrap().1["authorized_email"], "Jan@gmail.com");
        assert!(load_grant(&store, "acc:jan@gmail.com").unwrap().is_none(), "nothing is stored before confirmation");

        let out = Mutex::new(Vec::new());
        let emit = |t: &str, p: serde_json::Value| out.lock().unwrap().push((t.to_string(), p));
        rt.confirm_identity(&store, &serde_json::json!({"authorization_id": "req-1", "accept": true}), &emit);
        let out = out.into_inner().unwrap();
        assert_eq!(out[0].0, "oauth.token_stored");
        assert_eq!(out[0].1["account_id"], "acc:jan@gmail.com");
        assert!(load_grant(&store, "acc:jan@gmail.com").unwrap().is_some());

        // A second confirmation of the same attempt is rejected.
        let again = Mutex::new(Vec::new());
        let emit2 = |t: &str, p: serde_json::Value| again.lock().unwrap().push((t.to_string(), p));
        rt.confirm_identity(&store, &serde_json::json!({"authorization_id": "req-1", "accept": true}), &emit2);
        assert_eq!(again.into_inner().unwrap()[0].0, "oauth.failed");
    }

    #[test]
    fn reauthentication_with_another_account_is_refused_and_keeps_existing_grant() {
        let profile = google();
        let store = InMemorySecretStore::new();
        let old = AuthorizedGrant {
            provider: OAuthProvider::Google,
            identity: VerifiedIdentity { email: "jiny@gmail.com".into(), subject: "s".into() },
            tokens: serde_json::from_str(r#"{"access_token":"a","refresh_token":"old-rt"}"#).unwrap(),
        };
        store_grant(&store, "acc:jiny@gmail.com", &old).unwrap();

        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let rt = runtime_with(endpoint.clone(), profile);
        // The fake provider signs in "Jan@gmail.com", not the account being renewed.
        let events = drive_start(
            &rt,
            endpoint,
            &store,
            serde_json::json!({"provider": "google", "email_hint": "jiny@gmail.com",
                               "account_id": "acc:jiny@gmail.com"}),
        );
        let (t, p) = events.last().unwrap();
        assert_eq!(t, "oauth.failed");
        assert_eq!(p["state"], "wrong_account");
        assert_eq!(p["authorized_email"], "Jan@gmail.com");
        assert_eq!(load_grant(&store, "acc:jiny@gmail.com").unwrap().unwrap().refresh_token, "old-rt");
        assert!(load_grant(&store, "acc:jan@gmail.com").unwrap().is_none());
    }

    #[test]
    fn reauthentication_of_the_same_account_replaces_the_grant() {
        let profile = google();
        let store = InMemorySecretStore::new();
        let endpoint = Arc::new(FakeTokenEndpoint::new(profile.clone()));
        let rt = runtime_with(endpoint.clone(), profile);
        let events = drive_start(
            &rt,
            endpoint,
            &store,
            serde_json::json!({"provider": "google", "email_hint": "JAN@gmail.com",
                               "account_id": "acc:jan@gmail.com"}),
        );
        assert_eq!(events.last().unwrap().0, "oauth.token_stored");
        assert_eq!(load_grant(&store, "acc:jan@gmail.com").unwrap().unwrap().refresh_token, "rt-1");
    }

    #[test]
    fn runtime_reports_not_configured_and_never_runs_concurrently() {
        let rt = OAuthRuntime::new(Arc::new(UnavailableTransport), Arc::new(|_| None), Duration::from_secs(1));
        let store = InMemorySecretStore::new();
        let out = Mutex::new(Vec::new());
        let emit = |t: &str, p: serde_json::Value| out.lock().unwrap().push((t.to_string(), p));
        rt.start(&store, "r", &serde_json::json!({"provider": "microsoft"}), &AtomicBool::new(false), &emit);
        assert_eq!(out.lock().unwrap()[0].1["state"], "not_configured");

        let profile = google();
        let rt = runtime_with(Arc::new(FakeTokenEndpoint::new(profile.clone())), profile);
        rt.active.store(true, Ordering::SeqCst);
        out.lock().unwrap().clear();
        rt.start(&store, "r", &serde_json::json!({"provider": "google"}), &AtomicBool::new(false), &emit);
        assert_eq!(out.lock().unwrap()[0].1["state"], "already_in_progress");
    }

    #[test]
    fn runtime_cancel_releases_the_single_attempt_slot() {
        let profile = google();
        let rt = runtime_with(Arc::new(FakeTokenEndpoint::new(profile.clone())), profile);
        let store = InMemorySecretStore::new();
        let out = Mutex::new(Vec::new());
        let emit = |t: &str, p: serde_json::Value| out.lock().unwrap().push((t.to_string(), p));
        rt.start(&store, "r", &serde_json::json!({"provider": "google"}), &AtomicBool::new(true), &emit);
        assert_eq!(out.lock().unwrap().last().unwrap().1["state"], "cancelled");
        assert!(!rt.active.load(Ordering::SeqCst));
    }
}
