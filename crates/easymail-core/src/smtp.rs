//! SMTP client and sender enforcing strict TLS per specification sections 1, 6.2, 7.1, 7.2, and 17.
//!
//! Mandatory rules:
//! - Unencrypted connections are prohibited. Strict TLS validation is enforced.
//! - Cleartext passwords/tokens are read strictly on-demand from SecretStore and NEVER logged.
//! - After a timeout following SMTP DATA, server may have accepted the message even if no confirmation
//!   was received. State MUST be marked `DELIVERY_UNKNOWN` and automatic retry is strictly forbidden (§7.1).
//! - 5xx errors are classified as FAILED_PERMANENT; 4xx errors as FAILED_RETRYABLE.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use native_tls::{TlsConnector, TlsStream};

use crate::outbox::{encode_base64_mime, extract_pure_email_address, split_and_extract_email_addresses};
use crate::{CoreError, ErrorCode};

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
    stream
        .flush()
        .map_err(|_| CoreError::new_code(ErrorCode::NetworkUnavailable, "smtp.flush_failed"))?;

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
            return Err(CoreError::new_code(
                ErrorCode::NetworkUnavailable,
                "smtp.connection_closed_prematurely",
            ));
        }

        full_response.push_str(&line);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() >= 3 {
            if let Ok(c) = trimmed[..3].parse::<u16>() {
                // If character at index 3 is '-', it's a multiline response continuation
                if trimmed.len() == 3 || trimmed.as_bytes().get(3) != Some(&b'-') {
                    return Ok((c, full_response));
                }
            }
        }
    }
}

/// Resolve host and port to a concrete SocketAddr.
fn resolve_socket_addr(host: &str, port: u16) -> Option<SocketAddr> {
    format!("{}:{}", host, port)
        .to_socket_addrs()
        .ok()?
        .next()
}

/// Execute SMTP delivery for a single outbox item with strict TLS and ambiguous result handling (§7.1).
pub fn send_smtp_message(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    sender: &str,
    recipients: &[String],
    rfc5322_bytes: &[u8],
) -> SmtpDeliveryResult {
    if recipients.is_empty() {
        return SmtpDeliveryResult::Permanent("Žádní příjemci zprávy".to_string());
    }

    let socket_addr = match resolve_socket_addr(host, port) {
        Some(addr) => addr,
        None => {
            return SmtpDeliveryResult::Retryable(
                format!("Nepodařilo se přeložit adresu serveru SMTP: {}:{}", host, port),
            );
        }
    };

    // Connect via TCP with timeout
    let tcp = match TcpStream::connect_timeout(&socket_addr, Duration::from_secs(15)) {
        Ok(s) => s,
        Err(_) => {
            return SmtpDeliveryResult::Retryable(
                "Nepodařilo se navázat spojení se serverem SMTP".to_string(),
            );
        }
    };

    let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(20)));

    let connector = match TlsConnector::builder().build() {
        Ok(c) => c,
        Err(_) => {
            return SmtpDeliveryResult::Permanent(
                "Inicializace TLS knihovny selhala".to_string(),
            );
        }
    };

    let mut stream = if port == 465 {
        // Implicit TLS (SMTPS)
        match connector.connect(host, tcp) {
            Ok(tls_stream) => SmtpStream::Tls(BufReader::new(tls_stream)),
            Err(e) => {
                return SmtpDeliveryResult::Retryable(format!(
                    "TLS handshake se serverem SMTP selhal: {}",
                    e
                ));
            }
        }
    } else {
        // Explicit TLS / STARTTLS on port 587 or 25
        SmtpStream::Plain(BufReader::new(tcp))
    };

    // Read initial greeting (220)
    let (code, greeting) = match read_smtp_response(&mut stream) {
        Ok(res) => res,
        Err(e) => return SmtpDeliveryResult::Retryable(format!("Chyba při čtení uvítací zprávy SMTP: {}", e.message_key)),
    };

    if code != 220 {
        return SmtpDeliveryResult::Retryable(format!("SMTP server není připraven: {}", greeting.trim()));
    }

    // EHLO
    let (code, ehlo_resp) = match smtp_command(&mut stream, "EHLO localhost\r\n") {
        Ok(res) => res,
        Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
    };
    if code != 250 {
        return SmtpDeliveryResult::Retryable("Server odmítl příkaz EHLO".to_string());
    }

    // Upgrade with STARTTLS if port is not 465
    if port != 465 {
        if !ehlo_resp.to_ascii_uppercase().contains("STARTTLS") {
            // Strictly reject unencrypted connection per §1, §6.2
            return SmtpDeliveryResult::Permanent(
                "Server nepodporuje šifrování STARTTLS. Nešifrovaný přenos je zakázán.".to_string(),
            );
        }

        let (stls_code, _) = match smtp_command(&mut stream, "STARTTLS\r\n") {
            Ok(res) => res,
            Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
        };
        if stls_code != 220 {
            return SmtpDeliveryResult::Permanent("Server selhal při zahájení STARTTLS".to_string());
        }

        // Upgrade TCP stream to TLS
        let plain_tcp = match stream {
            SmtpStream::Plain(reader) => reader.into_inner(),
            _ => unreachable!(),
        };

        let tls_stream = match connector.connect(host, plain_tcp) {
            Ok(s) => s,
            Err(e) => {
                return SmtpDeliveryResult::Retryable(format!(
                    "STARTTLS handshake selhal: {}",
                    e
                ));
            }
        };
        stream = SmtpStream::Tls(BufReader::new(tls_stream));

        // Repeat EHLO after TLS negotiation (RFC 3207)
        let (post_ehlo_code, _) = match smtp_command(&mut stream, "EHLO localhost\r\n") {
            Ok(res) => res,
            Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
        };
        if post_ehlo_code != 250 {
            return SmtpDeliveryResult::Retryable("Server odmítl EHLO po STARTTLS".to_string());
        }
    }

    // Authenticate if username and password provided
    if !username.is_empty() && !password.is_empty() {
        let (auth_code, _) = match smtp_command(&mut stream, "AUTH LOGIN\r\n") {
            Ok(res) => res,
            Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
        };

        if auth_code == 334 {
            let u_b64 = encode_base64_mime(username.as_bytes()).replace("\r\n", "");
            let p_b64 = encode_base64_mime(password.as_bytes()).replace("\r\n", "");

            let (u_code, _) = match smtp_command(&mut stream, &format!("{}\r\n", u_b64)) {
                Ok(res) => res,
                Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
            };
            if u_code != 334 {
                return SmtpDeliveryResult::Permanent("Server odmítl uživatelské jméno SMTP".to_string());
            }

            let (p_code, p_resp) = match smtp_command(&mut stream, &format!("{}\r\n", p_b64)) {
                Ok(res) => res,
                Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
            };
            if p_code != 235 {
                return SmtpDeliveryResult::Permanent(format!(
                    "Autentizace SMTP selhala (heslo odmítnuto): {}",
                    p_resp.trim()
                ));
            }
        } else {
            // Try AUTH PLAIN as fallback
            let mut plain_bytes = Vec::new();
            plain_bytes.push(0);
            plain_bytes.extend_from_slice(username.as_bytes());
            plain_bytes.push(0);
            plain_bytes.extend_from_slice(password.as_bytes());
            let plain_b64 = encode_base64_mime(&plain_bytes).replace("\r\n", "");

            let (plain_code, p_resp) =
                match smtp_command(&mut stream, &format!("AUTH PLAIN {}\r\n", plain_b64)) {
                    Ok(res) => res,
                    Err(e) => return SmtpDeliveryResult::Retryable(e.message_key),
                };
            if plain_code != 235 {
                return SmtpDeliveryResult::Permanent(format!(
                    "Autentizace SMTP AUTH PLAIN selhala: {}",
                    p_resp.trim()
                ));
            }
        }
    }

    // MAIL FROM
    let clean_sender = extract_pure_email_address(sender);
    let (mf_code, mf_resp) =
        match smtp_command(&mut stream, &format!("MAIL FROM:<{}>\r\n", clean_sender)) {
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
        let (rcpt_code, rcpt_resp) =
            match smtp_command(&mut stream, &format!("RCPT TO:<{}>\r\n", rcpt)) {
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
            return SmtpDeliveryResult::Retryable(format!(
                "Dočasná chyba u příjemce <{}>: {}",
                rcpt,
                rcpt_resp.trim()
            ));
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
        return SmtpDeliveryResult::DeliveryUnknown(
            "Přerušení spojení během odesílání těla zprávy".to_string(),
        );
    }
    if !rfc5322_bytes.ends_with(b"\r\n") {
        let _ = stream.write_all(b"\r\n");
    }
    if stream.write_all(b".\r\n").is_err() || stream.flush().is_err() {
        return SmtpDeliveryResult::DeliveryUnknown(
            "Chyba při odesílání zakončení zprávy CRLF.CRLF".to_string(),
        );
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
