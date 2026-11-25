//! Mail server connection: TLS (validated, §17) or, only when the user chose
//! it explicitly after a warning, an unencrypted TCP connection.
//!
//! The unencrypted mode is an owner-approved exception to §251 ("Unencrypted
//! connections are not allowed"), for testing old servers in a local network
//! (docs/decisions/0008-unencrypted-test-connections.md). It is never a
//! default, never chosen by autodiscovery and never a fallback after a TLS
//! failure: a TLS account whose handshake fails stays failed.

use std::io::{Read, Write};
use std::net::TcpStream;

use native_tls::TlsStream;

/// One connection to a mail server (IMAP, POP3), readable and writable
/// whatever its transport security.
pub enum MailStream {
    Tls(TlsStream<TcpStream>),
    Plain(TcpStream),
}

impl MailStream {
    /// The underlying socket (timeouts, shutdown).
    pub fn tcp(&self) -> &TcpStream {
        match self {
            MailStream::Tls(s) => s.get_ref(),
            MailStream::Plain(s) => s,
        }
    }

    pub fn is_encrypted(&self) -> bool {
        matches!(self, MailStream::Tls(_))
    }
}

impl Read for MailStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            MailStream::Tls(s) => s.read(buf),
            MailStream::Plain(s) => s.read(buf),
        }
    }
}

impl Write for MailStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            MailStream::Tls(s) => s.write(buf),
            MailStream::Plain(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            MailStream::Tls(s) => s.flush(),
            MailStream::Plain(s) => s.flush(),
        }
    }
}

/// A buffered IMAP / POP3 connection.
pub type MailConn = std::io::BufReader<MailStream>;
