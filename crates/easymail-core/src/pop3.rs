//! POP3 / POP3S incoming mail (RFC 1939, STLS RFC 2595), "keep on server".
//!
//! A POP3 server has one mailbox and no flags or folders. EasyMail downloads
//! the headers of new messages (`TOP n 0`) into the account's local Inbox and
//! fetches a body (`RETR`) when it is opened, like with IMAP. Nothing is ever
//! deleted on the server (no `DELE`): deleting or flagging a message changes
//! only the local copy.
//!
//! Identity: the server's `UIDL` (unique, stable per message). Each new UIDL
//! gets the next local number (`uid`), so the rest of EasyMail can treat the
//! message like any other; the pair is stored with the message
//! (`pop3_uidl`) and handed back by the persistence layer on every sync. A
//! server without UIDL is refused: without it, "keep on server" would
//! download the same mail again on every sync.
//!
//! Transport security as for IMAP: implicit TLS (995), STLS before any
//! credential (no fallback), or, only after the user's confirmation, no
//! encryption (`MailSecurity::Plaintext`, see `net.rs`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::net::{MailConn, MailStream};
use crate::smtp::{self, MailSecurity};
use crate::{CoreError, DiscoveredFolder, ErrorCode, FetchedHeader, MailAuth, imap_folders};

/// UIDVALIDITY of the local POP3 Inbox: local numbers never change meaning.
pub const POP3_UIDVALIDITY: u32 = 1;
/// Largest message that is downloaded (same limit as an opened .eml file).
pub const MAX_MESSAGE_BYTES: usize = crate::MAX_EML_BYTES as usize;
/// Largest header block of `TOP n 0`.
const MAX_HEADER_BYTES: usize = 256 * 1024;
/// Headers handed to the UI per batch.
const BATCH: usize = 50;

fn net_err(key: &str) -> CoreError {
    CoreError::new_code(ErrorCode::NetworkUnavailable, key)
}

/// One session per mailbox at a time. A POP3 server locks the mailbox for
/// the session (RFC 1939 §8) and refuses or closes any other connection, so
/// a sync, a body fetch and a prefetch that overlap must take turns.
struct MailboxSlot {
    key: String,
}

static BUSY: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static FREED: std::sync::Condvar = std::sync::Condvar::new();
/// How long a POP3 job waits for the previous one on the same mailbox.
const SLOT_WAIT: Duration = Duration::from_secs(180);

impl MailboxSlot {
    fn acquire(key: String) -> Result<Self, CoreError> {
        let deadline = std::time::Instant::now() + SLOT_WAIT;
        let mut busy = BUSY.lock().unwrap();
        while busy.contains(&key) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(net_err("pop3.mailbox_in_use"));
            }
            busy = FREED.wait_timeout(busy, left).unwrap().0;
        }
        busy.push(key.clone());
        Ok(Self { key })
    }
}

impl Drop for MailboxSlot {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap();
        busy.retain(|k| *k != self.key);
        FREED.notify_all();
    }
}

pub struct Pop3Session {
    conn: MailConn,
    /// Released when the session ends (after QUIT).
    _slot: Option<MailboxSlot>,
}

impl Pop3Session {
    fn send(&mut self, line: &str) -> Result<(), CoreError> {
        let stream = self.conn.get_mut();
        stream.write_all(line.as_bytes()).map_err(|_| net_err("pop3.send_failed"))?;
        stream.write_all(b"\r\n").map_err(|_| net_err("pop3.send_failed"))?;
        stream.flush().map_err(|_| net_err("pop3.send_failed"))
    }

    fn read_line(&mut self) -> Result<String, CoreError> {
        let mut raw = Vec::new();
        let n = (&mut self.conn).take(8192).read_until(b'\n', &mut raw).map_err(|_| net_err("pop3.read_failed"))?;
        if n == 0 {
            return Err(net_err("pop3.connection_closed"));
        }
        Ok(String::from_utf8_lossy(&raw).trim_end_matches(['\r', '\n']).to_string())
    }

    /// One command with a single-line answer: the text after `+OK`.
    fn command(&mut self, line: &str, failure: (ErrorCode, &str)) -> Result<String, CoreError> {
        self.send(line)?;
        let answer = self.read_line()?;
        match answer.strip_prefix("+OK") {
            Some(rest) => Ok(rest.trim().to_string()),
            None => Err(CoreError::new_code(failure.0, failure.1)),
        }
    }

    /// The data of a multi-line answer (after `+OK`), dot-unstuffed, up to `limit` bytes.
    fn multiline(&mut self, limit: usize) -> Result<Vec<u8>, CoreError> {
        let mut out = Vec::new();
        loop {
            let mut raw = Vec::new();
            let n = (&mut self.conn)
                .take(64 * 1024)
                .read_until(b'\n', &mut raw)
                .map_err(|_| net_err("pop3.read_failed"))?;
            if n == 0 {
                return Err(net_err("pop3.connection_closed"));
            }
            let line = raw.strip_suffix(b"\r\n").or_else(|| raw.strip_suffix(b"\n")).unwrap_or(&raw);
            if line == b"." {
                return Ok(out);
            }
            let line = line.strip_prefix(b".").unwrap_or(line); // RFC 1939 byte-stuffing
            if out.len() + line.len() + 2 > limit {
                return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "pop3.message_too_large"));
            }
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }

    /// `(message number, UIDL)` of every message, in server order.
    pub fn uidl(&mut self) -> Result<Vec<(u32, String)>, CoreError> {
        self.command("UIDL", (ErrorCode::ImapConflict, "pop3.uidl_unsupported"))?;
        let data = self.multiline(16 * 1024 * 1024)?;
        Ok(String::from_utf8_lossy(&data)
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                let n = parts.next()?.parse::<u32>().ok()?;
                let id = parts.next()?;
                // RFC 1939: 1–70 printable characters.
                (!id.is_empty() && id.len() <= 70 && id.bytes().all(|b| (0x21..=0x7e).contains(&b)))
                    .then(|| (n, id.to_string()))
            })
            .collect())
    }

    /// Message sizes by number (`LIST`).
    pub fn sizes(&mut self) -> Result<HashMap<u32, u32>, CoreError> {
        self.command("LIST", (ErrorCode::ImapConflict, "pop3.list_failed"))?;
        let data = self.multiline(16 * 1024 * 1024)?;
        Ok(String::from_utf8_lossy(&data)
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
            })
            .collect())
    }

    /// The header block of a message (`TOP n 0`; the whole message is read
    /// and cut when the server has no TOP).
    pub fn headers(&mut self, number: u32) -> Result<Vec<u8>, CoreError> {
        self.send(&format!("TOP {number} 0"))?;
        if self.read_line()?.starts_with("+OK") {
            return self.multiline(MAX_HEADER_BYTES);
        }
        let full = self.retr(number)?;
        let end = full.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 2).unwrap_or(full.len());
        Ok(full[..end].to_vec())
    }

    /// The exact message (`RETR n`). It stays on the server.
    pub fn retr(&mut self, number: u32) -> Result<Vec<u8>, CoreError> {
        self.command(&format!("RETR {number}"), (ErrorCode::MessageNotFound, "pop3.message_gone"))?;
        self.multiline(MAX_MESSAGE_BYTES)
    }

    /// End the session. QUIT also ends the server's transaction; since
    /// EasyMail never sends DELE, nothing is removed.
    pub fn quit(mut self) {
        let _ = self.send("QUIT");
        let _ = self.read_line();
    }
}

/// Connect, secure and log in (USER / PASS). Credentials are sent only after
/// the TLS handshake validated the server, unless the user chose no
/// encryption. OAuth accounts never use POP3. Waits for an earlier session of
/// EasyMail on the same mailbox; a mailbox still locked by the server (just
/// released, or open in another program) is tried once more after a pause.
pub fn connect_and_login(
    host: &str,
    port: u16,
    security: MailSecurity,
    user: &str,
    auth: &MailAuth,
) -> Result<Pop3Session, CoreError> {
    let slot = MailboxSlot::acquire(format!("{}:{port}:{}", host.to_ascii_lowercase(), user.to_ascii_lowercase()))?;
    let mut session = match open_session(host, port, security, user, auth) {
        Err(e)
            if matches!(
                e.message_key.as_str(),
                "pop3.mailbox_in_use" | "pop3.connection_closed" | "pop3.greeting_failed"
            ) =>
        {
            std::thread::sleep(Duration::from_secs(3));
            open_session(host, port, security, user, auth)?
        }
        other => other?,
    };
    session._slot = Some(slot);
    Ok(session)
}

fn open_session(
    host: &str,
    port: u16,
    security: MailSecurity,
    user: &str,
    auth: &MailAuth,
) -> Result<Pop3Session, CoreError> {
    let password = match auth {
        MailAuth::Password(p) => p.as_str(),
        MailAuth::XOAuth2 { .. } => {
            return Err(CoreError::new_code(ErrorCode::AuthRejected, "pop3.oauth_unsupported"));
        }
    };
    // A line break would start another command.
    if [user, password].iter().any(|v| v.contains(['\r', '\n'])) {
        return Err(CoreError::new_code(ErrorCode::AuthRejected, "pop3.auth_rejected"));
    }
    let tcp = smtp::connect_any(host, port, Duration::from_secs(10)).map_err(|f| match f {
        smtp::ConnectFailure::Resolve => net_err("pop3.connect_failed"),
        smtp::ConnectFailure::Connect => net_err("pop3.connect_timeout"),
    })?;
    tcp.set_read_timeout(Some(Duration::from_secs(25))).map_err(|_| net_err("pop3.socket_config"))?;
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(25)));
    let tls_failed = || CoreError::new_code(ErrorCode::TlsValidationFailed, "pop3.tls_handshake_failed");
    let connector = crate::mail_tls_connector()
        .map_err(|_| CoreError::new_code(ErrorCode::TlsValidationFailed, "pop3.tls_init_failed"))?;

    let greeting_ok = |s: &mut Pop3Session| -> Result<(), CoreError> {
        let greeting = s.read_line().map_err(|_| net_err("pop3.greeting_failed"))?;
        if greeting.starts_with("+OK") { Ok(()) } else { Err(net_err("pop3.server_not_ready")) }
    };
    let mut session = match security {
        MailSecurity::ImplicitTls => {
            let tls = connector.connect(host, tcp).map_err(|_| tls_failed())?;
            let mut s = Pop3Session { conn: BufReader::new(MailStream::Tls(tls)), _slot: None };
            greeting_ok(&mut s)?;
            s
        }
        MailSecurity::StartTls => {
            let mut s = Pop3Session { conn: BufReader::new(MailStream::Plain(tcp)), _slot: None };
            greeting_ok(&mut s)?;
            // Mandatory upgrade before USER/PASS; a refusal is final (no fallback).
            s.command("STLS", (ErrorCode::TlsValidationFailed, "pop3.stls_unsupported"))?;
            let MailStream::Plain(tcp) = s.conn.into_inner() else { unreachable!("STLS starts unencrypted") };
            let tls = connector.connect(host, tcp).map_err(|_| tls_failed())?;
            Pop3Session { conn: BufReader::new(MailStream::Tls(tls)), _slot: None }
        }
        MailSecurity::Plaintext => {
            let mut s = Pop3Session { conn: BufReader::new(MailStream::Plain(tcp)), _slot: None };
            greeting_ok(&mut s)?;
            s
        }
    };
    let rejected = (ErrorCode::AuthRejected, "pop3.auth_rejected");
    session.command(&format!("USER {user}"), rejected)?;
    session.send(&format!("PASS {password}"))?;
    let answer = session.read_line()?;
    if !answer.starts_with("+OK") {
        // "-ERR [IN-USE]" (RFC 2449) or a lock message: the password was right,
        // the mailbox is open in another session.
        let upper = answer.to_ascii_uppercase();
        if upper.contains("IN-USE") || upper.contains("LOCK") || upper.contains("BUSY") {
            return Err(net_err("pop3.mailbox_in_use"));
        }
        return Err(CoreError::new_code(rejected.0, rejected.1));
    }
    Ok(session)
}

/// Connection test: log in and QUIT; nothing is downloaded.
pub fn test_login(host: &str, port: u16, security: MailSecurity, user: &str, auth: &MailAuth) -> Result<(), CoreError> {
    connect_and_login(host, port, security, user, auth)?.quit();
    Ok(())
}

/// The local Inbox of a POP3 account.
pub fn inbox_folder() -> DiscoveredFolder {
    DiscoveredFolder {
        remote_name: "INBOX".to_string(),
        display_name: "INBOX".to_string(),
        special_use: Some("\\Inbox".to_string()),
        role: Some(imap_folders::ROLE_INBOX.to_string()),
        delimiter: None,
        selectable: true,
    }
}

pub struct Pop3SyncResult {
    pub headers: Vec<FetchedHeader>,
    /// Every message on the server: local number → UIDL.
    pub uidls: HashMap<u32, String>,
}

/// Download the headers of messages not stored yet. `known` maps the UIDL of
/// each stored message to its local number. New messages get numbers above
/// every known one, oldest first, so numbers never repeat. `on_batch`
/// receives `(folders, headers, remaining, has_more)` like the IMAP sync.
pub fn sync_inbox<F>(
    session: &mut Pop3Session,
    known: &HashMap<String, u32>,
    cancel: &AtomicBool,
    mut on_batch: F,
) -> Result<Pop3SyncResult, CoreError>
where
    F: FnMut(&[DiscoveredFolder], &[FetchedHeader], usize, bool) -> Result<(), CoreError>,
{
    let listing = session.uidl()?;
    let sizes = session.sizes().unwrap_or_default();
    let mut next = known.values().copied().max().unwrap_or(0) + 1;
    let mut uidls = HashMap::new();
    let mut new: Vec<(u32, u32, String)> = Vec::new(); // (number, local uid, UIDL)
    for (number, uidl) in &listing {
        let uid = match known.get(uidl) {
            Some(uid) => *uid,
            None if new.iter().any(|(_, _, u)| u == uidl) => continue, // duplicate UIDL on the server
            None => {
                let uid = next;
                next += 1;
                new.push((*number, uid, uidl.clone()));
                uid
            }
        };
        uidls.insert(uid, uidl.clone());
    }
    // Newest first, so the latest mail appears at once.
    new.reverse();
    let folders = vec![inbox_folder()];
    let mut headers = Vec::new();
    let total = new.len();
    for (i, chunk) in new.chunks(BATCH).enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(CoreError::new_code(ErrorCode::Cancelled, "sync.cancelled"));
        }
        let mut batch = Vec::with_capacity(chunk.len());
        for (number, uid, uidl) in chunk {
            let block = session.headers(*number)?;
            let size = sizes.get(number).copied().unwrap_or(block.len() as u32);
            let mut h = crate::header_from_block(*uid, POP3_UIDVALIDITY, size, Vec::new(), &block);
            h.folder = "INBOX".to_string();
            h.folder_role = imap_folders::ROLE_INBOX.to_string();
            h.pop3_uidl = uidl.clone();
            batch.push(h);
        }
        let done = ((i + 1) * BATCH).min(total);
        on_batch(&folders, &batch, total - done, done < total)?;
        headers.extend(batch);
    }
    if total == 0 {
        on_batch(&folders, &[], 0, false)?;
    }
    Ok(Pop3SyncResult { headers, uidls })
}

/// The exact message with this UIDL; `pop3.message_gone` when it is no
/// longer on the server (the local copy stays as it was).
pub fn fetch_by_uidl(session: &mut Pop3Session, uidl: &str) -> Result<Vec<u8>, CoreError> {
    let number = session
        .uidl()?
        .into_iter()
        .find(|(_, u)| u == uidl)
        .map(|(n, _)| n)
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "pop3.message_gone"))?;
    session.retr(number)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A small POP3 server over plain TCP: USER/PASS, UIDL, LIST, TOP, RETR,
    /// STLS (refused), QUIT. Records every command it received.
    pub(crate) fn fake_pop3(
        messages: Vec<(&'static str, &'static str)>,
        password: &'static str,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let rec = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut sock) = stream else { return };
                let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let _ = sock.write_all(b"+OK fake POP3\r\n");
                let mut authed = false;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let cmd = line.trim_end().to_string();
                    rec.lock().unwrap().push(cmd.clone());
                    let mut words = cmd.split_whitespace();
                    let verb = words.next().unwrap_or("").to_ascii_uppercase();
                    let arg = |w: Option<&str>| {
                        w.and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=messages.len()).contains(n))
                    };
                    let reply = match verb.as_str() {
                        "USER" => "+OK\r\n".to_string(),
                        "PASS" if words.next() == Some(password) => {
                            authed = true;
                            "+OK logged in\r\n".to_string()
                        }
                        "PASS" => "-ERR bad password\r\n".to_string(),
                        "STLS" => "-ERR no TLS here\r\n".to_string(),
                        _ if !authed && verb != "QUIT" => "-ERR log in first\r\n".to_string(),
                        "UIDL" => {
                            let mut r = "+OK\r\n".to_string();
                            for (i, (uidl, _)) in messages.iter().enumerate() {
                                r.push_str(&format!("{} {uidl}\r\n", i + 1));
                            }
                            r + ".\r\n"
                        }
                        "LIST" => {
                            let mut r = "+OK\r\n".to_string();
                            for (i, (_, m)) in messages.iter().enumerate() {
                                r.push_str(&format!("{} {}\r\n", i + 1, m.len()));
                            }
                            r + ".\r\n"
                        }
                        "TOP" | "RETR" => match arg(words.next()) {
                            Some(n) => {
                                let msg = messages[n - 1].1;
                                let part = if verb == "TOP" {
                                    msg.split("\r\n\r\n").next().unwrap().to_string() + "\r\n"
                                } else {
                                    msg.to_string()
                                };
                                let stuffed: String = part
                                    .split_inclusive("\r\n")
                                    .map(|l| if l.starts_with('.') { format!(".{l}") } else { l.to_string() })
                                    .collect();
                                format!("+OK\r\n{stuffed}.\r\n")
                            }
                            None => "-ERR no such message\r\n".to_string(),
                        },
                        "QUIT" => {
                            let _ = sock.write_all(b"+OK bye\r\n");
                            break;
                        }
                        _ => "-ERR unknown\r\n".to_string(),
                    };
                    let _ = sock.write_all(reply.as_bytes());
                }
            }
        });
        (port, log)
    }

    pub(crate) const M1: &str = "From: Eva <eva@firma.cz>\r\nSubject: =?utf-8?q?Dobr=C3=BD_den?=\r\nDate: Mon, 23 Nov 2026 10:00:00 +0100\r\nMessage-ID: <1@firma.cz>\r\n\r\nPrvni zprava\r\n.tecka na zacatku\r\n";
    pub(crate) const M2: &str = "From: Jan <jan@firma.cz>\r\nSubject: Druha\r\n\r\nTelo 2\r\n";

    fn password() -> MailAuth {
        MailAuth::Password("heslo-123".into())
    }

    #[test]
    fn sessions_on_the_same_mailbox_take_turns() {
        let first = MailboxSlot::acquire("h:110:eva-test-slot".into()).unwrap();
        let other = MailboxSlot::acquire("h:110:jan-test-slot".into()).unwrap(); // another mailbox: at once
        let started = std::time::Instant::now();
        let waiter = std::thread::spawn(move || {
            let _second = MailboxSlot::acquire("h:110:eva-test-slot".into()).unwrap();
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(300));
        drop(first);
        assert!(waiter.join().unwrap() >= Duration::from_millis(250), "waited for the first session");
        drop(other);
    }

    #[test]
    fn locked_mailbox_is_reported_as_in_use_not_as_a_wrong_password() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut sock) = stream else { return };
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let _ = sock.write_all(b"+OK\r\n");
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let _ = sock.write_all(b"+OK\r\n");
                line.clear();
                let _ = reader.read_line(&mut line);
                let _ = sock.write_all(b"-ERR [IN-USE] maildrop already locked\r\n");
            }
        });
        let err = connect_and_login("127.0.0.1", port, MailSecurity::Plaintext, "eva", &password()).err().unwrap();
        assert_eq!(err.message_key, "pop3.mailbox_in_use", "tried twice, then reported");
    }

    #[test]
    fn plaintext_login_sync_and_fetch_keep_mail_on_the_server() {
        let (port, log) = fake_pop3(vec![("uid-a", M1), ("uid-b", M2)], "heslo-123");
        let mut s = connect_and_login("127.0.0.1", port, MailSecurity::Plaintext, "eva", &password()).unwrap();
        let mut batches = Vec::new();
        let result = sync_inbox(&mut s, &HashMap::new(), &AtomicBool::new(false), |f, h, rest, more| {
            batches.push((f.len(), h.len(), rest, more));
            Ok(())
        })
        .unwrap();
        assert_eq!(batches, vec![(1, 2, 0, false)]);
        // Newest first; numbers by server order: uid-a = 1, uid-b = 2.
        assert_eq!(result.headers[0].uid, 2);
        assert_eq!(result.headers[1].subject, "Dobrý den");
        assert_eq!(result.headers[1].pop3_uidl, "uid-a");
        assert_eq!(result.headers[1].uidvalidity, POP3_UIDVALIDITY);
        assert_eq!(result.headers[1].folder_role, "inbox");
        assert_eq!(result.uidls.get(&1).map(String::as_str), Some("uid-a"));

        let raw = fetch_by_uidl(&mut s, "uid-a").unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("\r\n.tecka na zacatku\r\n"), "dot-unstuffed: {text}");
        assert_eq!(fetch_by_uidl(&mut s, "uid-x").unwrap_err().message_key, "pop3.message_gone");
        s.quit();
        std::thread::sleep(Duration::from_millis(100));
        let sent = log.lock().unwrap().clone();
        assert!(!sent.iter().any(|c| c.to_ascii_uppercase().starts_with("DELE")), "never deleted: {sent:?}");
        assert!(!sent.iter().any(|c| c == "STLS"));
    }

    #[test]
    fn only_new_messages_are_downloaded_and_numbers_continue() {
        let (port, log) = fake_pop3(vec![("uid-a", M1), ("uid-b", M2)], "heslo-123");
        let mut s = connect_and_login("127.0.0.1", port, MailSecurity::Plaintext, "eva", &password()).unwrap();
        let known = HashMap::from([("uid-a".to_string(), 7u32)]);
        let result = sync_inbox(&mut s, &known, &AtomicBool::new(false), |_, _, _, _| Ok(())).unwrap();
        assert_eq!(result.headers.len(), 1);
        assert_eq!((result.headers[0].uid, result.headers[0].pop3_uidl.as_str()), (8, "uid-b"));
        assert_eq!(result.uidls.get(&7).map(String::as_str), Some("uid-a"));
        s.quit();
        std::thread::sleep(Duration::from_millis(100));
        let tops: Vec<String> = log.lock().unwrap().iter().filter(|c| c.starts_with("TOP")).cloned().collect();
        assert_eq!(tops, vec!["TOP 2 0"]);
    }

    #[test]
    fn wrong_password_refused_stls_refusal_is_final_and_oauth_never_used() {
        let (port, _log) = fake_pop3(vec![], "heslo-123");
        let err = connect_and_login("127.0.0.1", port, MailSecurity::Plaintext, "eva", &MailAuth::Password("x".into()))
            .err()
            .unwrap();
        assert_eq!(err.message_key, "pop3.auth_rejected");

        let (port, log) = fake_pop3(vec![], "heslo-123");
        let err = connect_and_login("127.0.0.1", port, MailSecurity::StartTls, "eva", &password()).err().unwrap();
        assert_eq!(err.message_key, "pop3.stls_unsupported");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(log.lock().unwrap().clone(), vec!["STLS".to_string()], "no credentials without TLS");

        let oauth = MailAuth::XOAuth2 { user: "a@gmail.com".into(), access_token: "t".into() };
        assert_eq!(
            connect_and_login("127.0.0.1", 1, MailSecurity::ImplicitTls, "a", &oauth).err().unwrap().message_key,
            "pop3.oauth_unsupported"
        );
        assert_eq!(
            connect_and_login("127.0.0.1", 1, MailSecurity::Plaintext, "eva\r\nDELE 1", &password())
                .err()
                .unwrap()
                .message_key,
            "pop3.auth_rejected",
            "no command injection through the user name"
        );
    }
}
