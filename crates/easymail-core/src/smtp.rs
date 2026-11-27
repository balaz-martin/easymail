//! SMTP client and sender enforcing strict TLS per specification sections 1, 6.2, 7.1, 7.2, and 17.
//!
//! Mandatory rules:
//! - Strict TLS validation is enforced; STARTTLS never falls back to plaintext.
//!   An unencrypted connection happens only for an account the user explicitly
//!   set to `MailSecurity::Plaintext` after a warning (see `net.rs`).
//! - Cleartext passwords/tokens are read strictly on-demand from SecretStore and NEVER logged.
//! - After a timeout following SMTP DATA, server may have accepted the message even if no confirmation
//!   was received. State MUST be marked `DELIVERY_UNKNOWN` and automatic retry is strictly forbidden (§7.1).
//! - 5xx errors are classified as FAILED_PERMANENT; 4xx errors as FAILED_RETRYABLE.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use native_tls::TlsStream;

use crate::outbox::{encode_base64_mime, extract_pure_email_address, split_and_extract_email_addresses};
use crate::{CoreError, ErrorCode, MailAuth};

/// Result of an SMTP delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmtpDeliveryResult {
    Sent,
    Retryable(String),
    Permanent(String),
    DeliveryUnknown(String),
}

/// Helper stream for SMTP conversation that can upgrade from plain TCP to TLS via STARTTLS.
enum SmtpStream {
    Tls(BufReader<TlsStream<TcpStream>>),
    Plain(BufReader<TcpStream>),
}

impl SmtpStream {
    fn read_line(&mut self, buf: &mut String) -> std::io::Result<usize> {
        match self {
            SmtpStream::Tls(r) => r.read_line(buf),
            SmtpStream::Plain(r) => r.read_line(buf),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            SmtpStream::Tls(r) => r.get_mut().write_all(buf),
            SmtpStream::Plain(r) => r.get_mut().write_all(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            SmtpStream::Tls(r) => r.get_mut().flush(),
            SmtpStream::Plain(r) => r.get_mut().flush(),
        }
    }
}

/// Send a command to the SMTP server and read the multi-line response.
fn smtp_command(stream: &mut SmtpStream, cmd: &str) -> Result<(u16, String), CoreError> {
    stream
        .write_all(cmd.as_bytes())
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "smtp.send_failed"))?;
    stream.flush().map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "smtp.flush_failed"))?;

    read_smtp_response(stream)
}

/// Read SMTP response lines according to RFC 5321 (e.g. "250-first line\r\n250 last line\r\n").
fn read_smtp_response(stream: &mut SmtpStream) -> Result<(u16, String), CoreError> {
    let mut full_response = String::new();

    loop {
        let mut line = String::new();
        let bytes_read = stream.read_line(&mut line).map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock {
                CoreError::new_code(ErrorCode::NetworkUnavailable, "smtp.timeout")
            } else {
                CoreError::new_code(ErrorCode::NetworkUnavailable, "smtp.read_failed")
            }
        })?;

        if bytes_read == 0 {
            return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "smtp.connection_closed_prematurely"));
        }

        full_response.push_str(&line);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() >= 3
            && let Ok(c) = trimmed[..3].parse::<u16>()
        {
            // If character at index 3 is '-', it's a multiline response continuation
            if trimmed.len() == 3 || trimmed.as_bytes().get(3) != Some(&b'-') {
                return Ok((c, full_response));
            }
        }
    }
}

/// Resolve host and port to a concrete SocketAddr.
/// Why no TCP connection could be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectFailure {
    /// The host name did not resolve to any address.
    Resolve,
    /// Every resolved address refused or timed out.
    Connect,
}

/// Open a TCP connection to `host:port`, trying every resolved address in
/// order (e.g. IPv6 then IPv4 for `localhost` or a dual-stack server), each
/// with `timeout`. Only the first address used to be tried, so a server
/// reachable over just one address family could not be reached.
pub(crate) fn connect_any(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, ConnectFailure> {
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().map_err(|_| ConnectFailure::Resolve)?.collect();
    if addrs.is_empty() {
        return Err(ConnectFailure::Resolve);
    }
    addrs.iter().find_map(|addr| TcpStream::connect_timeout(addr, timeout).ok()).ok_or(ConnectFailure::Connect)
}

/// Transport security for IMAP, POP3 and SMTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailSecurity {
    /// TLS from the first byte (IMAPS 993, POP3S 995, SMTPS 465).
    ImplicitTls,
    /// Plain connect, mandatory STARTTLS / STLS upgrade before any credential is sent.
    StartTls,
    /// No encryption at all: passwords and mail travel readable over the
    /// network. Only the exact stored value `"plaintext"` selects it, which the
    /// core accepts only together with the user's explicit confirmation
    /// (owner-approved exception to §251, see `net.rs`). Never a fallback.
    Plaintext,
}

impl MailSecurity {
    /// Parse a stored TLS mode. An explicit mode is always honoured; a missing
    /// or unknown value falls back to the conventional encrypted mode for the
    /// port. Only the exact value `plaintext` means unencrypted; legacy or
    /// mistyped values such as `none` stay encrypted.
    pub fn from_config(mode: &str, port: u16, implicit_port: u16) -> Self {
        match mode.trim().to_ascii_lowercase().as_str() {
            "starttls" => Self::StartTls,
            "ssl_tls" | "ssl" | "tls" => Self::ImplicitTls,
            "plaintext" => Self::Plaintext,
            _ if port == implicit_port => Self::ImplicitTls,
            _ => Self::StartTls,
        }
    }

    pub fn as_config(&self) -> &'static str {
        match self {
            Self::ImplicitTls => "ssl_tls",
            Self::StartTls => "starttls",
            Self::Plaintext => "plaintext",
        }
    }

    pub fn is_encrypted(&self) -> bool {
        !matches!(self, Self::Plaintext)
    }
}

/// Failure while opening an SMTP session: the delivery classification for the
/// outbox plus a stable error code/key for connection tests (§3.5).
pub struct SmtpOpenError {
    pub result: SmtpDeliveryResult,
    pub code: ErrorCode,
    pub message_key: &'static str,
}

fn open_fail(result: SmtpDeliveryResult, code: ErrorCode, message_key: &'static str) -> SmtpOpenError {
    SmtpOpenError { result, code, message_key }
}

/// Connect, secure (implicit TLS or mandatory STARTTLS) and authenticate.
/// Credentials are only sent after the TLS handshake validated the server.
fn open_authenticated(
    host: &str,
    port: u16,
    security: MailSecurity,
    username: &str,
    auth: &MailAuth,
) -> Result<SmtpStream, SmtpOpenError> {
    use SmtpDeliveryResult::{Permanent, Retryable};
    let net = ErrorCode::NetworkUnavailable;

    let tcp = connect_any(host, port, Duration::from_secs(15)).map_err(|failure| match failure {
        ConnectFailure::Resolve => open_fail(
            Retryable(format!("Nepodařilo se přeložit adresu serveru SMTP: {}:{}", host, port)),
            net,
            "smtp.resolve_failed",
        ),
        ConnectFailure::Connect => open_fail(
            Retryable("Nepodařilo se navázat spojení se serverem SMTP".to_string()),
            net,
            "smtp.connect_failed",
        ),
    })?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(20)));

    let connector = crate::mail_tls_connector().map_err(|_| {
        open_fail(
            Permanent("Inicializace TLS knihovny selhala".to_string()),
            ErrorCode::TlsValidationFailed,
            "smtp.tls_init_failed",
        )
    })?;

    let mut stream = match security {
        MailSecurity::ImplicitTls => match connector.connect(host, tcp) {
            Ok(tls_stream) => SmtpStream::Tls(BufReader::new(tls_stream)),
            Err(e) => {
                return Err(open_fail(
                    Retryable(format!("TLS handshake se serverem SMTP selhal: {}", e)),
                    ErrorCode::TlsValidationFailed,
                    "smtp.tls_handshake_failed",
                ));
            }
        },
        MailSecurity::StartTls | MailSecurity::Plaintext => SmtpStream::Plain(BufReader::new(tcp)),
    };

    let (code, greeting) = read_smtp_response(&mut stream).map_err(|e| {
        open_fail(
            Retryable(format!("Chyba při čtení uvítací zprávy SMTP: {}", e.message_key)),
            net,
            "smtp.greeting_failed",
        )
    })?;
    if code != 220 {
        return Err(open_fail(
            Retryable(format!("SMTP server není připraven: {}", greeting.trim())),
            net,
            "smtp.server_not_ready",
        ));
    }

    let retry =
        |e: CoreError| open_fail(Retryable(e.message_key), ErrorCode::NetworkUnavailable, "smtp.command_failed");

    let (code, mut ehlo_resp) = smtp_command(&mut stream, "EHLO localhost\r\n").map_err(retry)?;
    if code != 250 {
        // Very old servers know only HELO (RFC 821). Only for an unencrypted
        // connection: HELO announces no STARTTLS, so TLS modes still need EHLO.
        let helo_ok = security == MailSecurity::Plaintext
            && smtp_command(&mut stream, "HELO localhost\r\n").map_err(retry)?.0 == 250;
        if !helo_ok {
            return Err(open_fail(Retryable("Server odmítl příkaz EHLO".to_string()), net, "smtp.ehlo_rejected"));
        }
        ehlo_resp.clear(); // no extensions, no AUTH
    }

    if security == MailSecurity::StartTls {
        if !ehlo_resp.to_ascii_uppercase().contains("STARTTLS") {
            // Strictly reject unencrypted connection per §1, §6.2
            return Err(open_fail(
                Permanent("Server nepodporuje šifrování STARTTLS. Nešifrovaný přenos je zakázán.".to_string()),
                ErrorCode::TlsValidationFailed,
                "smtp.starttls_unsupported",
            ));
        }
        let (stls_code, _) = smtp_command(&mut stream, "STARTTLS\r\n").map_err(retry)?;
        if stls_code != 220 {
            return Err(open_fail(
                Permanent("Server selhal při zahájení STARTTLS".to_string()),
                ErrorCode::TlsValidationFailed,
                "smtp.starttls_failed",
            ));
        }
        let plain_tcp = match stream {
            SmtpStream::Plain(reader) => reader.into_inner(),
            SmtpStream::Tls(_) => unreachable!("STARTTLS starts from a plain stream"),
        };
        let tls_stream = connector.connect(host, plain_tcp).map_err(|e| {
            open_fail(
                Retryable(format!("STARTTLS handshake selhal: {}", e)),
                ErrorCode::TlsValidationFailed,
                "smtp.tls_handshake_failed",
            )
        })?;
        stream = SmtpStream::Tls(BufReader::new(tls_stream));

        // Repeat EHLO after TLS negotiation (RFC 3207)
        let (post_ehlo_code, post_ehlo) = smtp_command(&mut stream, "EHLO localhost\r\n").map_err(retry)?;
        if post_ehlo_code != 250 {
            return Err(open_fail(Retryable("Server odmítl EHLO po STARTTLS".to_string()), net, "smtp.ehlo_rejected"));
        }
        ehlo_resp = post_ehlo; // the capabilities that count are those after TLS
    }

    // OAuth2 accounts authenticate only with XOAUTH2 (no password fallback, §8).
    if let MailAuth::XOAuth2 { user, access_token } = auth {
        let initial = crate::oauth::xoauth2_initial_response(user, access_token);
        let (code, _) = smtp_command(&mut stream, &format!("AUTH XOAUTH2 {initial}\r\n")).map_err(retry)?;
        let code = if code == 334 {
            // Error challenge: an empty response yields the final status (RFC 7628).
            smtp_command(&mut stream, "\r\n").map_err(retry)?.0
        } else {
            code
        };
        if code != 235 {
            return Err(open_fail(
                Permanent("Přihlášení OAuth k serveru SMTP bylo odmítnuto. Přihlaste se k účtu znovu.".to_string()),
                ErrorCode::TokenExpired,
                "oauth.reauth_required",
            ));
        }
        return Ok(stream);
    }

    let password = match auth {
        MailAuth::Password(p) => p.as_str(),
        MailAuth::XOAuth2 { .. } => "",
    };
    if username.is_empty() || password.is_empty() {
        return Ok(stream);
    }
    // A server that offers no AUTH (an internal relay, an old local server)
    // accepts mail without logging in; sending the password would only fail
    // the session (and expose the password for nothing).
    let offers_auth = ehlo_resp
        .lines()
        .any(|l| l.get(4..).is_some_and(|ext| ext.trim_start().to_ascii_uppercase().starts_with("AUTH")));
    if !offers_auth {
        return Ok(stream);
    }

    let rejected = |text: String| open_fail(Permanent(text), ErrorCode::AuthRejected, "smtp.auth_rejected");
    let (auth_code, _) = smtp_command(&mut stream, "AUTH LOGIN\r\n").map_err(retry)?;
    if auth_code == 334 {
        let u_b64 = encode_base64_mime(username.as_bytes()).replace("\r\n", "");
        let p_b64 = encode_base64_mime(password.as_bytes()).replace("\r\n", "");
        let (u_code, _) = smtp_command(&mut stream, &format!("{}\r\n", u_b64)).map_err(retry)?;
        if u_code != 334 {
            return Err(rejected("Server odmítl uživatelské jméno SMTP".to_string()));
        }
        let (p_code, p_resp) = smtp_command(&mut stream, &format!("{}\r\n", p_b64)).map_err(retry)?;
        if p_code != 235 {
            return Err(rejected(format!("Autentizace SMTP selhala (heslo odmítnuto): {}", p_resp.trim())));
        }
    } else {
        // AUTH PLAIN, still inside TLS
        let mut plain_bytes = vec![0u8];
        plain_bytes.extend_from_slice(username.as_bytes());
        plain_bytes.push(0);
        plain_bytes.extend_from_slice(password.as_bytes());
        let plain_b64 = encode_base64_mime(&plain_bytes).replace("\r\n", "");
        let (plain_code, p_resp) =
            smtp_command(&mut stream, &format!("AUTH PLAIN {}\r\n", plain_b64)).map_err(retry)?;
        if plain_code != 235 {
            return Err(rejected(format!("Autentizace SMTP AUTH PLAIN selhala: {}", p_resp.trim())));
        }
    }
    Ok(stream)
}

/// Connection test for the outgoing server: connect, secure, authenticate and
/// QUIT. No message is sent (§8 "incoming/outgoing connection tests").
pub fn test_smtp_login(
    host: &str,
    port: u16,
    security: MailSecurity,
    username: &str,
    auth: &MailAuth,
) -> Result<(), CoreError> {
    let mut stream = open_authenticated(host, port, security, username, auth)
        .map_err(|e| CoreError::new_code(e.code, e.message_key))?;
    let _ = smtp_command(&mut stream, "QUIT\r\n");
    Ok(())
}

/// Execute SMTP delivery for a single outbox item with strict TLS and ambiguous result handling (§7.1).
pub fn send_smtp_message(
    host: &str,
    port: u16,
    security: MailSecurity,
    username: &str,
    auth: &MailAuth,
    sender: &str,
    recipients: &[String],
    rfc5322_bytes: &[u8],
) -> SmtpDeliveryResult {
    if recipients.is_empty() {
        return SmtpDeliveryResult::Permanent("Žádní příjemci zprávy".to_string());
    }

    let mut stream = match open_authenticated(host, port, security, username, auth) {
        Ok(stream) => stream,
        Err(e) => return e.result,
    };

    // MAIL FROM
    let clean_sender = extract_pure_email_address(sender);
    let (mf_code, mf_resp) = match smtp_command(&mut stream, &format!("MAIL FROM:<{}>\r\n", clean_sender)) {
        Ok(res) => res,
        Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
    };
    if mf_code >= 500 {
        return SmtpDeliveryResult::Permanent(format!("Server odmítl odesílatele: {}", mf_resp.trim()));
    } else if mf_code != 250 {
        return SmtpDeliveryResult::Retryable(format!("Dočasná chyba u MAIL FROM: {}", mf_resp.trim()));
    }

    // RCPT TO for each recipient (with pure address extraction)
    let pure_recipients = split_and_extract_email_addresses(recipients);
    if pure_recipients.is_empty() {
        return SmtpDeliveryResult::Permanent("Žádné platné adresy příjemců zprávy".to_string());
    }

    for rcpt in pure_recipients {
        let (rcpt_code, rcpt_resp) = match smtp_command(&mut stream, &format!("RCPT TO:<{}>\r\n", rcpt)) {
            Ok(res) => res,
            Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
        };
        if rcpt_code >= 500 {
            return SmtpDeliveryResult::Permanent(format!(
                "Příjemce <{}> byl serverem trvale odmítnut: {}",
                rcpt,
                rcpt_resp.trim()
            ));
        } else if rcpt_code != 250 && rcpt_code != 251 {
            return SmtpDeliveryResult::Retryable(format!("Dočasná chyba u příjemce <{}>: {}", rcpt, rcpt_resp.trim()));
        }
    }

    // DATA command
    let (data_code, data_resp) = match smtp_command(&mut stream, "DATA\r\n") {
        Ok(res) => res,
        Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
    };
    if data_code != 354 {
        return SmtpDeliveryResult::Retryable(format!("Server nepřijal příkaz DATA: {}", data_resp.trim()));
    }

    // Send payload + CRLF.CRLF
    if stream.write_all(rfc5322_bytes).is_err() {
        return SmtpDeliveryResult::DeliveryUnknown("Přerušení spojení během odesílání těla zprávy".to_string());
    }
    if !rfc5322_bytes.ends_with(b"\r\n") {
        let _ = stream.write_all(b"\r\n");
    }
    if stream.write_all(b".\r\n").is_err() || stream.flush().is_err() {
        return SmtpDeliveryResult::DeliveryUnknown("Chyba při odesílání zakončení zprávy CRLF.CRLF".to_string());
    }

    // Reading confirmation after DATA:
    // Specification section 1 & 7.1: If timeout occurs here, server MAY have accepted the message.
    // MUST transition to DELIVERY_UNKNOWN. Never retry automatically!
    match read_smtp_response(&mut stream) {
        Ok((final_code, final_resp)) => {
            if final_code == 250 {
                let _ = smtp_command(&mut stream, "QUIT\r\n");
                SmtpDeliveryResult::Sent
            } else if final_code >= 500 {
                SmtpDeliveryResult::Permanent(format!("Zpráva byla odmítnuta serverem: {}", final_resp.trim()))
            } else {
                SmtpDeliveryResult::Retryable(format!("Dočasná chyba serveru: {}", final_resp.trim()))
            }
        }
        Err(e) => {
            // Ambiguous result after DATA!
            SmtpDeliveryResult::DeliveryUnknown(format!(
                "Vypršel časový limit čekání na potvrzení po příkazu DATA: {}",
                e.message_key
            ))
        }
    }
}

#[cfg(test)]
mod security_tests {
    use super::{ConnectFailure, MailSecurity, connect_any};
    use std::time::Duration;

    #[test]
    fn connect_tries_every_resolved_address() {
        // "localhost" resolves to ::1 and 127.0.0.1; listen on IPv4 only.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(connect_any("localhost", port, Duration::from_secs(2)).is_ok());
        drop(listener);
        assert_eq!(connect_any("localhost", port, Duration::from_millis(500)).unwrap_err(), ConnectFailure::Connect);
        assert_eq!(
            connect_any("neexistuje.invalid", 1, Duration::from_millis(500)).unwrap_err(),
            ConnectFailure::Resolve
        );
    }

    #[test]
    fn tls_mode_parsing_honours_explicit_choice_and_plaintext_only_when_named() {
        assert_eq!(MailSecurity::from_config("starttls", 587, 465), MailSecurity::StartTls);
        assert_eq!(MailSecurity::from_config("ssl_tls", 465, 465), MailSecurity::ImplicitTls);
        assert_eq!(MailSecurity::from_config("ssl_tls", 993, 993), MailSecurity::ImplicitTls);
        // An explicit choice is never reinterpreted, whatever the port.
        assert_eq!(MailSecurity::from_config("ssl_tls", 587, 465), MailSecurity::ImplicitTls);
        assert_eq!(MailSecurity::from_config("", 993, 993), MailSecurity::ImplicitTls);
        assert_eq!(MailSecurity::from_config("", 143, 993), MailSecurity::StartTls);
        // Only the exact value "plaintext" is unencrypted: "none" (legacy,
        // mistyped) still means an encrypted connection.
        assert_eq!(MailSecurity::from_config("none", 25, 465), MailSecurity::StartTls);
        assert_eq!(MailSecurity::from_config("", 25, 465), MailSecurity::StartTls);
        assert_eq!(MailSecurity::from_config("plaintext", 25, 465), MailSecurity::Plaintext);
        assert_eq!(MailSecurity::from_config(" PlainText ", 143, 993), MailSecurity::Plaintext);
        assert_eq!(MailSecurity::StartTls.as_config(), "starttls");
        assert_eq!(MailSecurity::Plaintext.as_config(), "plaintext");
        assert!(MailSecurity::StartTls.is_encrypted() && !MailSecurity::Plaintext.is_encrypted());
    }
}
