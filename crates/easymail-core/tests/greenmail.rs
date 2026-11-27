//! Integration tests against a controlled IMAP/POP3/SMTP server over TLS
//! (§18.2), and without TLS for the owner-approved test mode (ADR 0011).
//!
//! Built only with `--features integration-tests` and run against a local
//! GreenMail (`scripts/integration-server.ps1` or `docker compose -f
//! tests/integration/docker-compose.yml up`). TLS is validated in full: the
//! server certificate for `localhost` is signed by a throwaway test CA that
//! only this feature may trust (`EASYMAIL_TEST_CA_PEM`).
//!
//! Every result the core reports is checked with an independent IMAP client,
//! so a test passes only when the server really has the expected state.
//! Each test uses its own folders and unique subjects, so tests can run in
//! parallel against one server.
#![cfg(feature = "integration-tests")]

use std::io::Read;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use easymail_core::imap_folders::{ROLE_FOLDER, message_id};
use easymail_core::outbox_service::{MemoryOutboxStore, OutboxStore};
use easymail_core::{
    CommandDto, CoreConfig, EasyMailCore, ErrorCode, MailAuth, MailSecurity, OutboxItem, OutboxState, RemoteMessageOp,
    test_imap_login,
};
use native_tls::{Certificate, TlsConnector, TlsStream};

const HOST: &str = "localhost";
const JAN: (&str, &str) = ("jan@example.test", "heslo-jan");
const EVA: (&str, &str) = ("eva@example.test", "heslo-eva");

fn port(var: &str, default: u16) -> u16 {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
fn imaps_port() -> u16 {
    port("EASYMAIL_IT_IMAPS_PORT", 3993)
}
fn smtps_port() -> u16 {
    port("EASYMAIL_IT_SMTPS_PORT", 3465)
}

fn ca_path() -> String {
    std::env::var("EASYMAIL_TEST_CA_PEM")
        .expect("EASYMAIL_TEST_CA_PEM must name the test CA (see scripts/integration-server.ps1)")
}

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

// ---------------------------------------------------------------- independent IMAP client

/// Minimal IMAP client used only to check the server's state.
struct Raw {
    s: BufReader<TlsStream<TcpStream>>,
    n: u32,
}

impl Raw {
    fn login(user: (&str, &str)) -> Raw {
        let mut raw = Raw { s: gm_tls(imaps_port()), n: 0 };
        let mut greeting = String::new();
        raw.s.read_line(&mut greeting).unwrap();
        assert!(greeting.starts_with("* OK"), "{greeting}");
        raw.ok(&format!("LOGIN {} {}", user.0, user.1));
        raw
    }

    fn send(&mut self, data: &[u8]) {
        self.s.get_mut().write_all(data).unwrap();
        self.s.get_mut().flush().unwrap();
    }

    /// Run a command; returns (tagged OK?, untagged lines).
    fn cmd(&mut self, c: &str) -> (bool, Vec<String>) {
        self.n += 1;
        let tag = format!("R{:03}", self.n);
        self.send(format!("{tag} {c}\r\n").as_bytes());
        self.read_until(&tag)
    }

    fn read_until(&mut self, tag: &str) -> (bool, Vec<String>) {
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            assert!(self.s.read_line(&mut line).unwrap() > 0, "connection closed");
            if let Some(rest) = line.strip_prefix(&format!("{tag} ")) {
                return (rest.starts_with("OK"), lines);
            }
            lines.push(line.trim_end().to_string());
        }
    }

    fn ok(&mut self, c: &str) -> Vec<String> {
        let (ok, lines) = self.cmd(c);
        assert!(ok, "{c} failed: {lines:?}");
        lines
    }

    fn create(&mut self, mailbox: &str) {
        self.ok(&format!("CREATE \"{mailbox}\""));
    }

    /// APPEND a message; returns its UID (UIDPLUS APPENDUID).
    fn append(&mut self, mailbox: &str, raw: &[u8], flags: &str) -> u32 {
        self.n += 1;
        let tag = format!("R{:03}", self.n);
        self.send(format!("{tag} APPEND \"{mailbox}\" ({flags}) {{{}}}\r\n", raw.len()).as_bytes());
        let mut cont = String::new();
        self.s.read_line(&mut cont).unwrap();
        assert!(cont.starts_with('+'), "{cont}");
        self.send(raw);
        self.send(b"\r\n");
        let mut line;
        loop {
            line = String::new();
            self.s.read_line(&mut line).unwrap();
            if line.starts_with(&format!("{tag} ")) {
                break;
            }
        }
        assert!(line.contains("OK"), "{line}");
        let at = line.find("APPENDUID").expect("APPENDUID");
        line[at..]
            .trim_end()
            .trim_end_matches(']')
            .split_whitespace()
            .nth(2)
            .unwrap()
            .trim_end_matches(']')
            .parse()
            .unwrap()
    }

    /// UIDs in the mailbox matching an IMAP search (e.g. `ALL`, `SUBJECT "x"`).
    fn search(&mut self, mailbox: &str, criteria: &str) -> Vec<u32> {
        self.ok(&format!("SELECT \"{mailbox}\""));
        let lines = self.ok(&format!("UID SEARCH {criteria}"));
        lines
            .iter()
            .filter_map(|l| l.strip_prefix("* SEARCH"))
            .flat_map(|l| l.split_whitespace().map(|u| u.parse::<u32>().unwrap()).collect::<Vec<_>>())
            .collect()
    }

    fn flags(&mut self, mailbox: &str, uid: u32) -> String {
        self.ok(&format!("SELECT \"{mailbox}\""));
        let lines = self.ok(&format!("UID FETCH {uid} (FLAGS)"));
        lines.into_iter().find(|l| l.contains("FLAGS")).unwrap_or_default()
    }
}

fn message(subject: &str, msg_id: &str) -> Vec<u8> {
    format!(
        "From: Eva <eva@example.test>\r\nTo: jan@example.test\r\nSubject: {subject}\r\n\
         Message-ID: <{msg_id}>\r\nDate: Sat, 21 Nov 2026 10:00:00 +0100\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nZkušební zpráva {subject}.\r\n"
    )
    .into_bytes()
}

// ---------------------------------------------------------------- core under test

fn new_core(outbox: Option<Arc<MemoryOutboxStore>>) -> EasyMailCore {
    let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
        .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
    if let Some(store) = outbox {
        core = core.with_outbox_store(store);
    }
    core.start().unwrap();
    core
}

/// Register jan's account (password in the in-memory store), pointing SMTP
/// to `smtp_port` and naming `sent` as the Sent folder.
fn add_account(core: &EasyMailCore, smtp_port: u16, sent: &str) -> String {
    add_account_at(core, (imaps_port(), "ssl"), (smtp_port, "ssl"), sent)
}

/// Same with explicit IMAP / SMTP ports and transport security ("ssl" or "starttls").
fn add_account_at(core: &EasyMailCore, imap: (u16, &str), smtp: (u16, &str), sent: &str) -> String {
    let id = "acc:jan@example.test".to_string();
    core.execute(CommandDto::with_params(
        "account.create",
        serde_json::json!({
            "id": id, "email_address": JAN.0, "username": JAN.0, "password": JAN.1, "register_only": true,
            "imap_host": HOST, "imap_port": imap.0, "imap_tls": imap.1,
            "smtp_host": HOST, "smtp_port": smtp.0, "smtp_tls": smtp.1,
            "known_folders": { "sent": sent },
        }),
    ))
    .unwrap();
    wait_for(core, |t| t == "account.registered", 5000).expect("account registered");
    id
}

fn wait_for(core: &EasyMailCore, pred: impl Fn(&str) -> bool, ms: u64) -> Option<easymail_core::EventEnvelope> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        for evt in core.poll_events(50, 50) {
            if pred(&evt.event_type) {
                return Some(evt);
            }
        }
    }
    None
}

fn folder_msg(acct: &str, mailbox: &str, uid: u32) -> String {
    message_id(acct, ROLE_FOLDER, mailbox, uid)
}

// ---------------------------------------------------------------- tests

#[test]
fn tls_host_name_is_validated_even_with_the_test_ca_trusted() {
    // The certificate is for "localhost"; 127.0.0.1 must be refused.
    let err =
        test_imap_login("127.0.0.1", imaps_port(), MailSecurity::ImplicitTls, JAN.0, &MailAuth::Password(JAN.1.into()))
            .unwrap_err();
    assert_eq!(err.code, ErrorCode::TlsValidationFailed.as_str());
    test_imap_login(HOST, imaps_port(), MailSecurity::ImplicitTls, JAN.0, &MailAuth::Password(JAN.1.into()))
        .expect("valid certificate and password");
    let err =
        test_imap_login(HOST, imaps_port(), MailSecurity::ImplicitTls, JAN.0, &MailAuth::Password("spatne".into()))
            .unwrap_err();
    assert_ne!(err.code, ErrorCode::TlsValidationFailed.as_str(), "a wrong password is not a TLS error");
}

#[test]
fn read_and_star_flags_change_on_the_server() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let folder = unique("IT-Flags");
    raw.create(&folder);
    let uid = raw.append(&folder, &message("Příznaky", &format!("{}@x", unique("f"))), "");
    let id = folder_msg(&acct, &folder, uid);

    core.set_remote_flag(&id, "\\Seen", true).unwrap();
    assert!(raw.flags(&folder, uid).contains("\\Seen"));
    core.set_remote_flag(&id, "\\Flagged", true).unwrap();
    core.set_remote_flag(&id, "\\Seen", false).unwrap();
    let flags = raw.flags(&folder, uid);
    assert!(flags.contains("\\Flagged") && !flags.contains("\\Seen"), "{flags}");
    core.shutdown(2000).unwrap();
}

#[test]
fn move_and_copy_change_only_the_addressed_message() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let (src, dst) = (unique("IT-Src"), unique("IT-Dst"));
    raw.create(&src);
    // The target folder is created through the core (CREATE over its connection).
    assert_eq!(core.create_remote_folder(&acct, &dst, None).unwrap(), dst);
    let (m1, m2) = (format!("{}@x", unique("m1")), format!("{}@x", unique("m2")));
    let u1 = raw.append(&src, &message("První", &m1), "");
    let u2 = raw.append(&src, &message("Druhá", &m2), "");

    core.apply_remote_message_op(&folder_msg(&acct, &src, u1), &RemoteMessageOp::Move { target: dst.clone() }).unwrap();
    assert_eq!(raw.search(&src, "ALL"), vec![u2], "only the moved message left the source");
    assert_eq!(raw.search(&dst, &format!("HEADER Message-ID \"{m1}\"")).len(), 1);

    core.apply_remote_message_op(&folder_msg(&acct, &src, u2), &RemoteMessageOp::Copy { target: dst.clone() }).unwrap();
    assert_eq!(raw.search(&src, "ALL"), vec![u2], "copy keeps the original");
    assert_eq!(raw.search(&dst, "ALL").len(), 2);

    // Export reads the exact bytes, one connection for the folder.
    let dst_uids = raw.search(&dst, "ALL");
    let ids: Vec<String> = dst_uids.iter().map(|u| folder_msg(&acct, &dst, *u)).collect();
    let sources = core.fetch_message_sources(&ids);
    assert_eq!(sources.len(), 2);
    assert!(sources.iter().all(|(_, r)| r.is_ok()), "{sources:?}");
    assert!(sources.iter().any(|(_, r)| r.as_ref().unwrap() == &message("První", &m1)));
    core.shutdown(2000).unwrap();
}

#[test]
fn delete_goes_to_trash_and_permanent_delete_expunges_only_that_message() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let (src, trash) = (unique("IT-Inbox"), unique("IT-Trash"));
    raw.create(&src);
    raw.create(&trash);
    let doomed = format!("{}@x", unique("d"));
    let u = raw.append(&src, &message("Smazat", &doomed), "");
    let keep = raw.append(&trash, &message("V koši", &format!("{}@x", unique("k"))), "");
    // Marked \Deleted by another client: a permanent delete of a different
    // message must not expunge it (§4.3).
    let foreign = raw.append(&trash, &message("Cizí", &format!("{}@x", unique("c"))), "\\Deleted");

    core.apply_remote_message_op(&folder_msg(&acct, &src, u), &RemoteMessageOp::Trash { trash: Some(trash.clone()) })
        .unwrap();
    assert!(raw.search(&src, "ALL").is_empty());
    let in_trash = raw.search(&trash, &format!("HEADER Message-ID \"{doomed}\""));
    assert_eq!(in_trash.len(), 1, "deleted message is in Trash");

    // No Trash known: refused, never a permanent delete.
    let other = raw.append(&src, &message("Bez koše", &format!("{}@x", unique("n"))), "");
    assert!(
        core.apply_remote_message_op(&folder_msg(&acct, &src, other), &RemoteMessageOp::Trash { trash: None }).is_err()
    );
    assert_eq!(raw.search(&src, "ALL"), vec![other]);

    core.apply_remote_message_op(&folder_msg(&acct, &trash, in_trash[0]), &RemoteMessageOp::Permanent).unwrap();
    let left = raw.search(&trash, "ALL");
    assert!(!left.contains(&in_trash[0]), "expunged");
    assert!(left.contains(&keep), "other message kept");
    assert!(left.contains(&foreign), "message marked by another client not expunged");
    core.shutdown(2000).unwrap();
}

#[test]
fn outbox_sends_over_smtps_and_bcc_stays_out_of_the_headers() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let subject = unique("IT-Odeslani");
    core.execute(CommandDto::with_params(
        "outbox.enqueue",
        serde_json::json!({ "account_id": acct, "to": [EVA.0], "cc": [], "bcc": [JAN.0],
                            "subject": subject, "body": "Dobrý den", "send_delay_seconds": 0 }),
    ))
    .unwrap();
    let evt = wait_for(&core, |t| t == "outbox.sent" || t == "outbox.failed" || t == "outbox.delivery_unknown", 30_000)
        .expect("outbox result");
    assert_eq!(evt.event_type, "outbox.sent", "{:?}", evt.payload);

    let mut eva = Raw::login(EVA);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hits = Vec::new();
    while hits.is_empty() && Instant::now() < deadline {
        hits = eva.search("INBOX", &format!("SUBJECT \"{subject}\""));
    }
    assert_eq!(hits.len(), 1, "recipient got exactly one copy");
    assert!(eva.search("INBOX", &format!("SUBJECT \"{subject}\" HEADER Bcc \"\"")).is_empty(), "no Bcc header");
    let mut jan = Raw::login(JAN);
    assert_eq!(jan.search("INBOX", &format!("SUBJECT \"{subject}\"")).len(), 1, "Bcc recipient got it");
    core.shutdown(2000).unwrap();
}

// ---------------------------------------------------------------- test front ends
//
// Small servers in front of GreenMail for what it cannot do itself: STARTTLS,
// servers without MOVE / UIDPLUS, and connections lost at a chosen moment.
// They relay in lockstep (one client command, then the server's complete
// reply), which covers every command the core sends in these tests.

/// TLS client connection to GreenMail (IMAPS or SMTPS), trusting the test CA.
fn gm_tls(port: u16) -> BufReader<TlsStream<TcpStream>> {
    let pem = std::fs::read(ca_path()).expect("read test CA");
    let tls = TlsConnector::builder().add_root_certificate(Certificate::from_pem(&pem).unwrap()).build().unwrap();
    let tcp = TcpStream::connect((HOST, port)).expect("GreenMail is not running");
    tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    BufReader::new(tls.connect(HOST, tcp).unwrap())
}

/// Server side of TLS with the test certificate for "localhost".
fn acceptor() -> native_tls::TlsAcceptor {
    let p12 = std::fs::read(std::env::var("EASYMAIL_IT_SERVER_P12").expect("EASYMAIL_IT_SERVER_P12")).unwrap();
    native_tls::TlsAcceptor::new(native_tls::Identity::from_pkcs12(&p12, "changeit").unwrap()).unwrap()
}

fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn send_all<W: Write>(w: &mut W, data: &[u8]) {
    let _ = w.write_all(data);
    let _ = w.flush();
}

fn line_from<R: BufRead>(r: &mut R) -> Option<String> {
    let mut line = String::new();
    match r.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

/// Everything the client sends until it closes the connection (at most 3 s).
fn drain(tcp: &mut TcpStream) -> Vec<u8> {
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(3)));
    let mut out = Vec::new();
    let _ = tcp.read_to_end(&mut out);
    out
}

#[derive(Clone, Copy, PartialEq)]
enum ImapFront {
    ImplicitTls,
    StartTls,
    /// Offers STARTTLS but refuses it: the client must give up, never log in.
    StartTlsRefused,
}

/// IMAP front end for GreenMail IMAPS. `strip` removes capabilities from
/// CAPABILITY replies. After a command containing `cut_on` reached the server
/// and the server completed it, the client is dropped without the reply.
/// The receiver gets, for `StartTlsRefused`, what the client sent afterwards.
fn imap_front(
    front: ImapFront,
    strip: &'static [&'static str],
    cut_on: Option<&'static str>,
) -> (u16, Receiver<Vec<u8>>) {
    let acceptor = acceptor();
    let (listener, port) = listen();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for mut tcp in listener.incoming().flatten() {
            let client = if front == ImapFront::ImplicitTls {
                acceptor.accept(tcp)
            } else {
                send_all(&mut tcp, b"* OK [CAPABILITY IMAP4rev1 STARTTLS] test front ready\r\n");
                let Some(line) = line_from(&mut BufReader::new(&tcp)) else { continue };
                let tag = line.split_whitespace().next().unwrap_or("*").to_string();
                if front == ImapFront::StartTlsRefused {
                    send_all(&mut tcp, format!("{tag} BAD STARTTLS not available\r\n").as_bytes());
                    let _ = tx.send(drain(&mut tcp));
                    continue;
                }
                assert!(line.to_ascii_uppercase().contains("STARTTLS"), "{line}");
                send_all(&mut tcp, format!("{tag} OK Begin TLS negotiation now\r\n").as_bytes());
                acceptor.accept(tcp)
            };
            let Ok(client) = client else { continue };
            let mut client = BufReader::new(client);
            let mut server = gm_tls(imaps_port());
            let greeting = line_from(&mut server).unwrap_or_default();
            if front == ImapFront::ImplicitTls {
                send_all(client.get_mut(), greeting.as_bytes());
            }
            relay_imap(&mut client, &mut server, strip, cut_on);
        }
    });
    (port, rx)
}

fn relay_imap(
    client: &mut BufReader<TlsStream<TcpStream>>,
    server: &mut BufReader<TlsStream<TcpStream>>,
    strip: &[&str],
    cut_on: Option<&str>,
) {
    while let Some(line) = line_from(client) {
        let tag = line.split_whitespace().next().unwrap_or("").to_string();
        send_all(server.get_mut(), line.as_bytes());
        let cut = cut_on.is_some_and(|c| line.to_ascii_uppercase().contains(c));
        loop {
            let Some(mut reply) = line_from(server) else { return };
            let done = reply.starts_with(&format!("{tag} "));
            if reply.starts_with("* CAPABILITY") {
                for cap in strip {
                    reply = reply.replace(&format!(" {cap}"), "");
                }
            }
            if !cut {
                send_all(client.get_mut(), reply.as_bytes());
            }
            if done {
                break;
            }
        }
        if cut {
            return; // the server did it; the client never hears back
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SmtpFront {
    /// Implicit TLS (SMTPS).
    Implicit,
    /// Plain start, upgraded with STARTTLS.
    Upgrade,
    /// Plain server without STARTTLS: the client must refuse to continue.
    NoUpgrade,
}

/// SMTP front end for GreenMail SMTPS. With `cut_after_data`, once the server
/// accepted the message data the client is dropped before it sees the reply:
/// the "timeout after DATA" case (§7.3). The receiver gets, for `NoStartTls`,
/// what the client sent after the EHLO reply.
fn smtp_front(front: SmtpFront, cut_after_data: bool) -> (u16, Receiver<Vec<u8>>) {
    let acceptor = acceptor();
    let (listener, port) = listen();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for mut tcp in listener.incoming().flatten() {
            let client = if front == SmtpFront::Implicit {
                acceptor.accept(tcp)
            } else {
                send_all(&mut tcp, b"220 test front ESMTP\r\n");
                let mut reader = BufReader::new(tcp.try_clone().unwrap());
                if line_from(&mut reader).is_none() {
                    continue;
                }
                if front == SmtpFront::NoUpgrade {
                    send_all(&mut tcp, b"250-test front\r\n250 AUTH PLAIN LOGIN\r\n");
                    let _ = tx.send(drain(&mut tcp));
                    continue;
                }
                send_all(&mut tcp, b"250-test front\r\n250 STARTTLS\r\n");
                let line = line_from(&mut reader).unwrap_or_default();
                assert!(line.to_ascii_uppercase().starts_with("STARTTLS"), "{line}");
                send_all(&mut tcp, b"220 Ready to start TLS\r\n");
                acceptor.accept(tcp)
            };
            let Ok(client) = client else { continue };
            let mut client = BufReader::new(client);
            let mut server = gm_tls(smtps_port());
            let greeting = smtp_reply(&mut server);
            if front == SmtpFront::Implicit {
                send_all(client.get_mut(), &greeting);
            }
            relay_smtp(&mut client, &mut server, cut_after_data);
            let _ = client.get_mut().shutdown();
        }
    });
    (port, rx)
}

/// One complete (possibly multi-line) SMTP reply.
fn smtp_reply<R: BufRead>(r: &mut R) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(line) = line_from(r) {
        out.extend_from_slice(line.as_bytes());
        if line.len() < 4 || line.as_bytes()[3] != b'-' {
            break;
        }
    }
    out
}

fn relay_smtp(
    client: &mut BufReader<TlsStream<TcpStream>>,
    server: &mut BufReader<TlsStream<TcpStream>>,
    cut_after_data: bool,
) {
    let mut in_data = false;
    loop {
        let mut line = Vec::new();
        if client.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
            return;
        }
        send_all(server.get_mut(), &line);
        if in_data {
            if line != b".\r\n" {
                continue;
            }
            in_data = false;
            let accepted = smtp_reply(server);
            if cut_after_data {
                assert!(accepted.starts_with(b"250"), "server accepted the data");
                return; // drop the client without the 250 reply
            }
            send_all(client.get_mut(), &accepted);
            continue;
        }
        let reply = smtp_reply(server);
        in_data = reply.starts_with(b"354");
        send_all(client.get_mut(), &reply);
    }
}

#[test]
fn connection_lost_after_data_is_delivery_unknown_and_never_resent() {
    let store = Arc::new(MemoryOutboxStore::default());
    let mut core = new_core(Some(store.clone()));
    let acct = add_account(&core, smtp_front(SmtpFront::Implicit, true).0, "Sent");
    let subject = unique("IT-Nejiste");
    core.execute(CommandDto::with_params(
        "outbox.enqueue",
        serde_json::json!({ "account_id": acct, "to": [EVA.0], "cc": [], "bcc": [],
                            "subject": subject, "body": "Možná odešlo", "send_delay_seconds": 0 }),
    ))
    .unwrap();
    let evt = wait_for(&core, |t| t == "outbox.sent" || t == "outbox.failed" || t == "outbox.delivery_unknown", 60_000)
        .expect("outbox result");
    assert_eq!(evt.event_type, "outbox.delivery_unknown", "{:?}", evt.payload);

    // The server did deliver it, exactly once, and nothing retries it.
    let mut eva = Raw::login(EVA);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hits = Vec::new();
    while hits.is_empty() && Instant::now() < deadline {
        hits = eva.search("INBOX", &format!("SUBJECT \"{subject}\""));
    }
    assert_eq!(hits.len(), 1);
    assert!(wait_for(&core, |t| t.starts_with("outbox."), 5_000).is_none(), "no automatic retry");
    let item = store.load_all().unwrap().into_iter().find(|i| i.subject == subject).unwrap();
    assert_eq!(item.state, OutboxState::DeliveryUnknown);
    assert_eq!(item.attempt_count, 1);
    assert_eq!(eva.search("INBOX", &format!("SUBJECT \"{subject}\"")).len(), 1, "still one copy");
    core.shutdown(2000).unwrap();
}

#[test]
fn delivery_unknown_becomes_sent_only_when_found_in_the_sent_folder() {
    let sent = unique("IT-Sent");
    let msg_id = format!("{}@example.test", unique("ob"));
    let bytes = message("Nejisté doručení", &msg_id);
    // A message that was being sent when the application ended (§7.3).
    let store = Arc::new(MemoryOutboxStore::default());
    let mut item =
        OutboxItem::new("acc:jan@example.test", JAN.0, vec![EVA.0.into()], "Nejisté doručení", bytes.clone(), 0);
    item.state = OutboxState::Sending;
    store.save(&item).unwrap();

    let mut core = new_core(Some(store.clone()));
    add_account(&core, smtps_port(), &sent);
    core.restore_outbox().unwrap();
    let state = || store.load_all().unwrap().into_iter().find(|i| i.id == item.id).unwrap().state;
    assert_eq!(state(), OutboxState::DeliveryUnknown);

    let mut raw = Raw::login(JAN);
    raw.create(&sent);
    raw.append(&sent, &message("Jiná", &format!("{}@x", unique("o"))), "\\Seen");
    assert!(!core.reconcile_outbox(&item.id).unwrap(), "not in Sent yet");
    assert_eq!(state(), OutboxState::DeliveryUnknown, "not found proves nothing");

    raw.append(&sent, &bytes, "\\Seen");
    assert!(core.reconcile_outbox(&item.id).unwrap());
    assert_eq!(state(), OutboxState::Sent);
    assert!(core.reconcile_outbox(&item.id).is_err(), "only DELIVERY_UNKNOWN can be reconciled");
    core.shutdown(2000).unwrap();
}

#[test]
fn starttls_for_imap_and_smtp_works_against_the_real_server() {
    let mut core = new_core(None);
    let (imap_port, _) = imap_front(ImapFront::StartTls, &[], None);
    let (smtp_port, _) = smtp_front(SmtpFront::Upgrade, false);
    let acct = add_account_at(&core, (imap_port, "starttls"), (smtp_port, "starttls"), "Sent");

    let mut raw = Raw::login(JAN);
    let folder = unique("IT-StartTls");
    raw.create(&folder);
    let uid = raw.append(&folder, &message("STARTTLS", &format!("{}@x", unique("s"))), "");
    core.set_remote_flag(&folder_msg(&acct, &folder, uid), "\\Flagged", true).unwrap();
    assert!(raw.flags(&folder, uid).contains("\\Flagged"));

    let subject = unique("IT-StartTls-Odeslani");
    core.execute(CommandDto::with_params(
        "outbox.enqueue",
        serde_json::json!({ "account_id": acct, "to": [EVA.0], "cc": [], "bcc": [],
                            "subject": subject, "body": "Přes STARTTLS", "send_delay_seconds": 0 }),
    ))
    .unwrap();
    let evt = wait_for(&core, |t| t == "outbox.sent" || t == "outbox.failed" || t == "outbox.delivery_unknown", 30_000)
        .expect("outbox result");
    assert_eq!(evt.event_type, "outbox.sent", "{:?}", evt.payload);
    let mut eva = Raw::login(EVA);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hits = Vec::new();
    while hits.is_empty() && Instant::now() < deadline {
        hits = eva.search("INBOX", &format!("SUBJECT \"{subject}\""));
    }
    assert_eq!(hits.len(), 1);
    core.shutdown(2000).unwrap();
}

#[test]
fn refused_starttls_never_sends_credentials_in_plain_text() {
    let password = MailAuth::Password(JAN.1.into());
    let (imap_port, imap_seen) = imap_front(ImapFront::StartTlsRefused, &[], None);
    let err = test_imap_login(HOST, imap_port, MailSecurity::StartTls, JAN.0, &password).unwrap_err();
    assert_eq!(err.code, ErrorCode::TlsValidationFailed.as_str());
    assert_eq!(err.message_key, "imap.starttls_unsupported");
    let after = String::from_utf8_lossy(&imap_seen.recv_timeout(Duration::from_secs(10)).unwrap()).to_string();
    assert!(!after.to_ascii_uppercase().contains("LOGIN") && !after.contains(JAN.1), "sent after refusal: {after:?}");

    let (smtp_port, smtp_seen) = smtp_front(SmtpFront::NoUpgrade, false);
    let err = easymail_core::test_smtp_login(HOST, smtp_port, MailSecurity::StartTls, JAN.0, &password).unwrap_err();
    assert_eq!(err.code, ErrorCode::TlsValidationFailed.as_str());
    assert_eq!(err.message_key, "smtp.starttls_unsupported");
    let after = String::from_utf8_lossy(&smtp_seen.recv_timeout(Duration::from_secs(10)).unwrap()).to_string();
    assert!(!after.to_ascii_uppercase().contains("AUTH") && !after.contains(JAN.1), "sent after EHLO: {after:?}");
}

#[test]
fn xoauth2_logs_in_over_imap_and_smtp() {
    // GreenMail accepts the user's password as the bearer token, so this
    // checks the SASL XOAUTH2 exchange on both protocols, not a token issuer.
    let token = |t: &str| MailAuth::XOAuth2 { user: JAN.0.into(), access_token: t.into() };
    test_imap_login(HOST, imaps_port(), MailSecurity::ImplicitTls, JAN.0, &token(JAN.1)).expect("IMAP XOAUTH2");
    easymail_core::test_smtp_login(HOST, smtps_port(), MailSecurity::ImplicitTls, JAN.0, &token(JAN.1))
        .expect("SMTP XOAUTH2");
    let err = test_imap_login(HOST, imaps_port(), MailSecurity::ImplicitTls, JAN.0, &token("neplatny")).unwrap_err();
    assert_ne!(err.code, ErrorCode::TlsValidationFailed.as_str());
    assert!(
        easymail_core::test_smtp_login(HOST, smtps_port(), MailSecurity::ImplicitTls, JAN.0, &token("neplatny"))
            .is_err()
    );
}

#[test]
fn without_move_and_uidplus_other_deleted_messages_are_never_expunged() {
    let mut core = new_core(None);
    let (imap_port, _) = imap_front(ImapFront::ImplicitTls, &["MOVE", "UIDPLUS"], None);
    let acct = add_account_at(&core, (imap_port, "ssl"), (smtps_port(), "ssl"), "Sent");
    let mut raw = Raw::login(JAN);
    let (src, dst, alone) = (unique("IT-NoMove"), unique("IT-NoMoveDst"), unique("IT-NoMoveAlone"));
    for f in [&src, &dst, &alone] {
        raw.create(f);
    }
    let moved_id = format!("{}@x", unique("mv"));
    let u = raw.append(&src, &message("Přesun bez MOVE", &moved_id), "");
    // Marked for deletion by another client.
    let foreign = raw.append(&src, &message("Cizí", &format!("{}@x", unique("c"))), "\\Deleted");

    // COPY + \Deleted, but no plain EXPUNGE while another message is marked.
    let outcome = core
        .apply_remote_message_op(&folder_msg(&acct, &src, u), &RemoteMessageOp::Move { target: dst.clone() })
        .unwrap();
    assert_eq!(outcome, easymail_core::imap_ops::RemoteOutcome::MarkedDeleted);
    assert_eq!(raw.search(&dst, &format!("HEADER Message-ID \"{moved_id}\"")).len(), 1);
    let left = raw.search(&src, "ALL");
    assert!(left.contains(&foreign) && left.contains(&u), "nothing expunged: {left:?}");
    assert!(raw.flags(&src, u).contains("\\Deleted"));

    // Permanent delete in the same situation is refused and undone.
    let keep = raw.append(&src, &message("Ponechat", &format!("{}@x", unique("p"))), "");
    let err = core.apply_remote_message_op(&folder_msg(&acct, &src, keep), &RemoteMessageOp::Permanent).unwrap_err();
    assert_eq!(err.message_key, "imap.expunge_unsafe");
    assert!(raw.search(&src, "ALL").contains(&keep));
    assert!(!raw.flags(&src, keep).contains("\\Deleted"), "flag removed again");

    // Alone in its folder, the fallback completes the move.
    let only = raw.append(&alone, &message("Sama", &format!("{}@x", unique("a"))), "");
    let outcome = core
        .apply_remote_message_op(&folder_msg(&acct, &alone, only), &RemoteMessageOp::Move { target: dst.clone() })
        .unwrap();
    assert_eq!(outcome, easymail_core::imap_ops::RemoteOutcome::Done);
    assert!(raw.search(&alone, "ALL").is_empty());
    core.shutdown(2000).unwrap();
}

#[test]
fn connection_lost_after_move_is_reported_as_unknown_not_as_failure() {
    let mut core = new_core(None);
    let (imap_port, _) = imap_front(ImapFront::ImplicitTls, &[], Some("UID MOVE"));
    let acct = add_account_at(&core, (imap_port, "ssl"), (smtps_port(), "ssl"), "Sent");
    let mut raw = Raw::login(JAN);
    let (src, dst) = (unique("IT-Cut"), unique("IT-CutDst"));
    raw.create(&src);
    raw.create(&dst);
    let mid = format!("{}@x", unique("cut"));
    let u = raw.append(&src, &message("Přerušeno", &mid), "");

    let err = core
        .apply_remote_message_op(&folder_msg(&acct, &src, u), &RemoteMessageOp::Move { target: dst.clone() })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ImapConflict.as_str());
    assert_eq!(err.message_key, "imap.result_unknown");
    // The server did move it: "unknown" is the only honest answer, and the
    // cache must wait for the next sync instead of assuming either outcome.
    assert_eq!(raw.search(&dst, &format!("HEADER Message-ID \"{mid}\"")).len(), 1);
    assert!(raw.search(&src, "ALL").is_empty());
    core.shutdown(2000).unwrap();
}

/// Headers of `folder` from the `folder.synced` events of one sync run.
fn synced_headers_of(core: &EasyMailCore, folder: &str) -> Vec<u64> {
    let mut uids = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        for evt in core.poll_events(100, 100) {
            if evt.event_type == "folder.synced" {
                for m in evt.payload["messages"].as_array().cloned().unwrap_or_default() {
                    if m["folder"] == folder {
                        uids.push(m["uid"].as_u64().unwrap_or(0));
                    }
                }
            }
            if evt.event_type == "sync.completed" || evt.event_type == "sync.failed" {
                uids.sort();
                return uids;
            }
        }
    }
    panic!("sync did not finish");
}

#[test]
fn all_folders_option_fetches_other_folders_and_then_only_new_mail() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let folder = unique("IT-All");
    raw.create(&folder);
    let u1 = raw.append(&folder, &message("Jedna", &format!("{}@x", unique("a"))), "");
    let u2 = raw.append(&folder, &message("Dva", &format!("{}@x", unique("b"))), "");
    let select = raw.ok(&format!("SELECT \"{folder}\""));
    let uidvalidity: u64 = select
        .iter()
        .find_map(|l| l.split("UIDVALIDITY ").nth(1))
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .expect("UIDVALIDITY");

    // Without the option the folder is not synchronised.
    core.execute(CommandDto::with_params("sync.all", serde_json::json!({}))).unwrap();
    assert!(synced_headers_of(&core, &folder).is_empty(), "other folders only when asked for");

    core.execute(CommandDto::with_params("sync.all", serde_json::json!({"all_folders": true}))).unwrap();
    assert_eq!(synced_headers_of(&core, &folder), vec![u1 as u64, u2 as u64]);

    // With the stored state (as the application passes it), only new mail comes.
    let u3 = raw.append(&folder, &message("Tři", &format!("{}@x", unique("c"))), "");
    let known =
        serde_json::json!({ acct.clone(): { folder.clone(): { "uidvalidity": uidvalidity, "uids": [u1, u2] } } });
    core.execute(CommandDto::with_params("sync.all", serde_json::json!({"all_folders": true, "known": known})))
        .unwrap();
    assert_eq!(synced_headers_of(&core, &folder), vec![u3 as u64], "only the new message");
    core.shutdown(2000).unwrap();
}

#[test]
fn folders_with_czech_names_and_spaces_are_synchronised() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let tag = unique("CZ");
    // Like Gmail: "Odeslaná pošta" and "Koš" in modified UTF-7, one with a space.
    let sent_like = format!("{tag} Odeslan&AOE- po&AWE-ta");
    let trash_like = format!("{tag}.Ko&AWE-");
    raw.create(&tag);
    raw.create(&sent_like);
    raw.create(&trash_like);
    let a = raw.append(&sent_like, &message("Odeslaná", &format!("{}@x", unique("s"))), "");
    let b = raw.append(&trash_like, &message("V koši", &format!("{}@x", unique("t"))), "");

    core.execute(CommandDto::with_params("sync.all", serde_json::json!({"all_folders": true}))).unwrap();
    let mut seen: std::collections::HashMap<String, Vec<u64>> = Default::default();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut finished = None;
    'outer: while Instant::now() < deadline {
        for evt in core.poll_events(100, 100) {
            if evt.event_type == "folder.synced" {
                for m in evt.payload["messages"].as_array().cloned().unwrap_or_default() {
                    seen.entry(m["folder"].as_str().unwrap_or("").to_string())
                        .or_default()
                        .push(m["uid"].as_u64().unwrap_or(0));
                }
            }
            if evt.event_type == "sync.completed" || evt.event_type == "sync.failed" {
                finished = Some((evt.event_type.clone(), evt.payload.clone()));
                break 'outer;
            }
        }
    }
    let (kind, payload) = finished.expect("sync finished");
    assert_eq!(kind, "sync.completed", "{payload}");
    assert_eq!(
        seen.get(&sent_like),
        Some(&vec![a as u64]),
        "folder with a space: {:?}",
        seen.keys().collect::<Vec<_>>()
    );
    assert_eq!(seen.get(&trash_like), Some(&vec![b as u64]), "subfolder with a Czech name");

    // Opening one on demand (sync.folder) works too.
    core.execute(CommandDto::with_params("sync.folder", serde_json::json!({"account_id": acct, "folder": sent_like})))
        .unwrap();
    let evt = wait_for(&core, |t| t == "sync.completed" || t == "sync.failed", 30_000).expect("folder sync result");
    assert_eq!(evt.event_type, "sync.completed", "{}", evt.payload);
    core.shutdown(2000).unwrap();
}

/// Roles of the headers of `folder` from the `folder.synced` events of one run.
fn synced_roles_of(core: &EasyMailCore, folder: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        for evt in core.poll_events(100, 100) {
            if evt.event_type == "folder.synced" {
                for m in evt.payload["messages"].as_array().cloned().unwrap_or_default() {
                    if m["folder"] == folder {
                        out.push((m["uid"].as_u64().unwrap_or(0), m["folder_role"].as_str().unwrap_or("").to_string()));
                    }
                }
            }
            if evt.event_type == "sync.completed" || evt.event_type == "sync.failed" {
                assert_eq!(evt.event_type, "sync.completed", "{}", evt.payload);
                return out;
            }
        }
    }
    panic!("sync did not finish");
}

#[test]
fn opening_sent_syncs_only_sent_and_keeps_its_role() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let _ = raw.cmd("CREATE \"Sent\""); // may exist from another test; recognised by its name
    let mid = format!("{}@x", unique("sent"));
    let uid = raw.append("Sent", &message("Odeslaná", &mid), r"\Seen") as u64;

    core.execute(CommandDto::with_params("sync.folder", serde_json::json!({"account_id": acct, "role": "sent"})))
        .unwrap();
    let got = synced_roles_of(&core, "Sent");
    assert!(got.contains(&(uid, "sent".to_string())), "stored under the Sent role: {got:?}");

    // Opened by its name it keeps the role as well (no duplicate as a plain folder).
    core.execute(CommandDto::with_params("sync.folder", serde_json::json!({"account_id": acct, "folder": "Sent"})))
        .unwrap();
    let got = synced_roles_of(&core, "Sent");
    assert!(got.iter().all(|(_, r)| r == "sent"), "{got:?}");
    core.shutdown(2000).unwrap();
}

#[test]
fn folders_are_renamed_at_their_level_and_deleted_on_the_server() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    // A fresh connection for every check: GreenMail drops other sessions on RENAME.
    let exists =
        |name: &str| Raw::login(JAN).ok(&format!("LIST \"\" \"{name}\"")).iter().any(|l| l.starts_with("* LIST"));
    let parent = unique("IT-Rodic");
    let child = format!("{parent}.Stara");
    raw.create(&parent);
    raw.create(&child);
    let mid = format!("{}@x", unique("r"));
    raw.append(&child, &message("Zůstane", &mid), "");

    // Rename keeps the folder under its parent; Czech names are encoded.
    let renamed = core.rename_remote_folder(&acct, &child, "Nová").unwrap();
    assert_eq!(renamed, format!("{parent}.Nov&AOE-"));
    assert!(exists(&renamed) && !exists(&child));
    assert_eq!(
        Raw::login(JAN).search(&renamed, &format!("HEADER Message-ID \"{mid}\"")).len(),
        1,
        "messages move with it"
    );

    // Delete removes it on the server; the inbox is refused.
    core.delete_remote_folder(&acct, &renamed).unwrap();
    assert!(!exists(&renamed));
    assert_eq!(core.delete_remote_folder(&acct, "INBOX").unwrap_err().message_key, "folder.cannot_delete");
    core.shutdown(2000).unwrap();
}

#[test]
fn sync_finds_read_star_and_deletions_made_by_another_client() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let folder = unique("IT-Flags");
    raw.create(&folder);
    let u1 = raw.append(&folder, &message("Precteno", &format!("{}@x", unique("a"))), "\\Seen");
    let u2 = raw.append(&folder, &message("Nove", &format!("{}@x", unique("b"))), "");
    let u3 = raw.append(&folder, &message("Smazat", &format!("{}@x", unique("c"))), "");
    let select = raw.ok(&format!("SELECT \"{folder}\""));
    let uidvalidity: u64 = select
        .iter()
        .find_map(|l| l.split("UIDVALIDITY ").nth(1))
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .expect("UIDVALIDITY");

    // Another client: u1 unread again, u2 read and starred, u3 deleted.
    raw.ok(&format!("UID STORE {u1} -FLAGS (\\Seen)"));
    raw.ok(&format!("UID STORE {u2} +FLAGS (\\Seen \\Flagged)"));
    raw.ok(&format!("UID STORE {u3} +FLAGS (\\Deleted)"));
    raw.ok("EXPUNGE");

    let known =
        serde_json::json!({ acct.clone(): { folder.clone(): { "uidvalidity": uidvalidity, "uids": [u1, u2, u3] } } });
    core.execute(CommandDto::with_params(
        "sync.folder",
        serde_json::json!({"account_id": acct, "folder": folder, "known": known}),
    ))
    .unwrap();
    let evt = wait_for(&core, |t| t == "folder.flags", 60_000).expect("folder.flags");
    let uids =
        |k: &str| -> Vec<u64> { evt.payload[k].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect() };
    assert_eq!(evt.payload["folder"], folder.as_str());
    assert_eq!(uids("unseen"), vec![u1 as u64]);
    assert_eq!(uids("flagged"), vec![u2 as u64]);
    assert_eq!(uids("removed"), vec![u3 as u64]);
    core.shutdown(2000).unwrap();
}

#[test]
fn idle_reports_new_mail_at_once_and_stops_when_offline() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    assert!(core.start_idle(&acct).unwrap());
    assert!(!core.start_idle(&acct).unwrap(), "one watcher per account");
    let started = wait_for(&core, |t| t == "idle.started" || t == "idle.unsupported", 30_000).expect("idle state");
    assert_eq!(started.event_type, "idle.started", "GreenMail supports IDLE");

    // Another client delivers a message to the inbox: reported without a sync.
    let mut raw = Raw::login(JAN);
    let t = Instant::now();
    raw.append("INBOX", &message("IDLE", &format!("{}@x", unique("idle"))), "");
    let changed = wait_for(&core, |t| t == "mailbox.changed", 30_000).expect("mailbox.changed");
    assert_eq!(changed.payload["folder"], "INBOX");
    assert!(changed.payload["changes"].as_array().unwrap().iter().any(|c| c == "exists"));
    assert!(t.elapsed() < Duration::from_secs(15), "at once, not at the next periodic sync");

    // Work offline: the connection is closed within a few seconds.
    core.set_offline(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !core.idle_accounts().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(core.idle_accounts().is_empty());
    assert!(core.start_idle(&acct).is_err(), "nothing starts offline");
    core.shutdown(2000).unwrap();
}

#[test]
fn without_idle_noop_polling_reports_new_mail() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    assert!(core.start_idle_noop_for_tests(&acct, Duration::from_secs(2)).unwrap());
    let started = wait_for(&core, |t| t == "idle.started", 30_000).expect("started");
    assert_eq!(started.payload["mode"], "noop");
    let mut raw = Raw::login(JAN);
    raw.append("INBOX", &message("NOOP", &format!("{}@x", unique("noop"))), "");
    let changed = wait_for(&core, |t| t == "mailbox.changed", 20_000).expect("mailbox.changed after a NOOP");
    assert!(changed.payload["changes"].as_array().unwrap().iter().any(|c| c == "exists"));
    core.stop_idle(&acct);
    core.shutdown(2000).unwrap();
}

#[test]
fn sync_tells_real_attachments_from_the_bodystructure() {
    let mut core = new_core(None);
    let acct = add_account(&core, smtps_port(), "Sent");
    let mut raw = Raw::login(JAN);
    let folder = unique("IT-Att");
    raw.create(&folder);
    let nested = "From: eva@example.test\r\nSubject: Foto\r\nMessage-ID: <foto@x>\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/alternative; boundary=\"A\"\r\n\r\n--A\r\nContent-Type: text/plain\r\n\r\nFoto\r\n\
--A\r\nContent-Type: multipart/mixed; boundary=\"M\"\r\n\r\n--M\r\nContent-Type: text/html\r\n\r\n<p>Foto</p>\r\n\
--M\r\nContent-Type: image/jpeg; name=\"IMG.jpeg\"\r\nContent-Disposition: inline; filename=\"IMG.jpeg\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\n/9j/\r\n--M--\r\n--A--\r\n";
    let with_photo = raw.append(&folder, nested.as_bytes(), "");
    let plain = raw.append(&folder, &message("Bez prilohy", &format!("{}@x", unique("p"))), "");
    core.execute(CommandDto::with_params("sync.folder", serde_json::json!({"account_id": acct, "folder": folder})))
        .unwrap();
    let mut found = std::collections::HashMap::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    'outer: while Instant::now() < deadline {
        for evt in core.poll_events(100, 100) {
            if evt.event_type == "folder.synced" {
                for m in evt.payload["messages"].as_array().cloned().unwrap_or_default() {
                    found.insert(m["uid"].as_u64().unwrap() as u32, m["has_attachments"].clone());
                }
            }
            if evt.event_type == "sync.completed" {
                break 'outer;
            }
        }
    }
    assert_eq!(found.get(&with_photo), Some(&serde_json::json!(true)), "photo nested under multipart/alternative");
    assert_eq!(found.get(&plain), Some(&serde_json::json!(false)));
    core.shutdown(2000).unwrap();
}

// ---------------------------------------------------------------- POP3 and unencrypted connections (ADR 0011)

fn pop3s_port() -> u16 {
    port("EASYMAIL_IT_POP3S_PORT", 3995)
}
fn pop3_port() -> u16 {
    port("EASYMAIL_IT_POP3_PORT", 3110)
}
fn imap_plain_port() -> u16 {
    port("EASYMAIL_IT_IMAP_PORT", 3143)
}
fn smtp_plain_port() -> u16 {
    port("EASYMAIL_IT_SMTP_PORT", 3025)
}

/// Collect `account.created` / `folder.synced` headers of one request until
/// the last batch (`has_more: false`) or a failure / `sync.completed`.
fn headers_until_done(core: &EasyMailCore, ms: u64) -> (Vec<serde_json::Value>, Option<easymail_core::EventEnvelope>) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut headers = Vec::new();
    while Instant::now() < deadline {
        for evt in core.poll_events(50, 50) {
            match evt.event_type.as_str() {
                "account.created" | "folder.synced" => {
                    headers.extend(evt.payload["messages"].as_array().cloned().unwrap_or_default());
                    if evt.payload["has_more"] != serde_json::json!(true) {
                        return (headers, Some(evt));
                    }
                }
                "account.create_failed" | "folder.sync_failed" | "sync.completed" => return (headers, Some(evt)),
                _ => {}
            }
        }
    }
    (headers, None)
}

fn deliver_to_inbox(user: (&str, &str), subject: &str) {
    let mut raw = Raw::login(user);
    raw.append("INBOX", &message(subject, &format!("{}@x", unique("p"))), "");
}

#[test]
fn pop3s_downloads_new_mail_opens_bodies_and_keeps_mail_on_the_server() {
    let subject = unique("IT-POP3S");
    deliver_to_inbox(JAN, &subject);
    let mut core = new_core(None);
    let acct = "acc:pop3s-jan@example.test";
    core.execute(CommandDto::with_params(
        "account.create",
        serde_json::json!({
            "id": acct, "email_address": JAN.0, "username": JAN.0, "password": JAN.1, "provider": "custom",
            "incoming_protocol": "pop3", "imap_host": HOST, "imap_port": pop3s_port(), "imap_tls": "ssl_tls",
            "smtp_host": HOST, "smtp_port": smtps_port(), "smtp_tls": "ssl_tls",
        }),
    ))
    .unwrap();
    let (headers, last) = headers_until_done(&core, 30_000);
    let last = last.expect("sync result");
    assert_ne!(last.event_type, "account.create_failed", "{:?}", last.payload);
    let ours = headers.iter().find(|h| h["subject"] == subject.as_str()).expect("the new message was downloaded");
    let uid = ours["uid"].as_u64().unwrap() as u32;
    let uidl = ours["pop3_uidl"].as_str().unwrap().to_string();
    assert!(!uidl.is_empty() && ours["uidvalidity"] == 1);

    // The body by its UIDL.
    let id = message_id(acct, easymail_core::imap_folders::ROLE_INBOX, "INBOX", uid);
    core.execute(CommandDto::with_params(
        "message.get_body",
        serde_json::json!({ "message_id": id, "account_id": acct, "uid": uid, "folder": "INBOX", "pop3_uidl": uidl }),
    ))
    .unwrap();
    let evt = wait_for(&core, |t| t == "message.body_loaded" || t == "message.body_failed", 20_000).expect("body");
    assert_eq!(evt.event_type, "message.body_loaded", "{:?}", evt.payload);
    assert!(evt.payload["text_body"].as_str().unwrap().contains(&subject));

    // The next sync with the stored UIDLs downloads nothing again.
    let uidls: serde_json::Map<String, serde_json::Value> = headers
        .iter()
        .map(|h| (h["pop3_uidl"].as_str().unwrap().to_string(), h["uid"].clone()))
        .collect();
    let uids: Vec<serde_json::Value> = headers.iter().map(|h| h["uid"].clone()).collect();
    core.execute(CommandDto::with_params(
        "sync.account",
        serde_json::json!({ "account_id": acct,
                            "known": { acct: { "inbox": { "uidvalidity": 1, "uids": uids, "uidls": uidls } } } }),
    ))
    .unwrap();
    let (again, last) = headers_until_done(&core, 30_000);
    assert_ne!(last.map(|e| e.event_type), Some("folder.sync_failed".to_string()));
    assert!(!again.iter().any(|h| h["subject"] == subject.as_str()), "already stored: not downloaded again");

    // Deleting is local only: the message stays on the server.
    assert!(core.apply_remote_message_op(&id, &RemoteMessageOp::Permanent).is_ok());
    let mut raw = Raw::login(JAN);
    assert_eq!(raw.search("INBOX", &format!("SUBJECT \"{subject}\"")).len(), 1, "never deleted on the server");
    core.shutdown(2000).unwrap();
}

#[test]
fn pop3_without_encryption_needs_the_confirmation_and_then_works_with_smtp() {
    let subject = unique("IT-POP3-plain");
    deliver_to_inbox(EVA, &subject);
    let mut core = new_core(None);
    let mut params = serde_json::json!({
        "email_address": EVA.0, "username": EVA.0, "password": EVA.1, "incoming_protocol": "pop3",
        "imap_host": HOST, "imap_port": pop3_port(), "imap_tls": "plaintext",
        "smtp_host": HOST, "smtp_port": smtp_plain_port(), "smtp_tls": "plaintext",
    });
    core.execute(CommandDto::with_params("account.test", params.clone())).unwrap();
    let evt = wait_for(&core, |t| t.starts_with("account.test_"), 10_000).expect("test result");
    assert_eq!(evt.payload["message_key"], "account.plaintext_not_confirmed", "nothing without the confirmation");

    params["allow_plaintext"] = serde_json::json!(true);
    core.execute(CommandDto::with_params("account.test", params.clone())).unwrap();
    let evt = wait_for(&core, |t| t.starts_with("account.test_"), 20_000).expect("test result");
    assert_eq!(evt.event_type, "account.test_ok", "POP3 and SMTP without TLS: {:?}", evt.payload);

    params["id"] = serde_json::json!("acc:pop3-eva@example.test");
    core.execute(CommandDto::with_params("account.create", params)).unwrap();
    let (headers, last) = headers_until_done(&core, 30_000);
    assert_ne!(last.expect("sync").event_type, "account.create_failed");
    assert!(headers.iter().any(|h| h["subject"] == subject.as_str()));
    core.shutdown(2000).unwrap();
}

/// POP3 front end for GreenMail POP3S: offers STLS (RFC 2595) on a plain
/// connection, or refuses it (`refuse`), and then relays to the server.
/// The receiver gets, after a refusal, what the client sent afterwards.
fn pop3_stls_front(refuse: bool) -> (u16, Receiver<Vec<u8>>) {
    let acceptor = acceptor();
    let (listener, port) = listen();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for mut tcp in listener.incoming().flatten() {
            send_all(&mut tcp, b"+OK test front ready\r\n");
            let Some(line) = line_from(&mut BufReader::new(&tcp)) else { continue };
            if refuse {
                send_all(&mut tcp, b"-ERR STLS not available\r\n");
                let _ = tx.send(drain(&mut tcp));
                continue;
            }
            assert!(line.trim().eq_ignore_ascii_case("STLS"), "{line}");
            send_all(&mut tcp, b"+OK Begin TLS negotiation\r\n");
            let Ok(client) = acceptor.accept(tcp) else { continue };
            let mut client = BufReader::new(client);
            let mut server = gm_tls(pop3s_port());
            let _greeting = line_from(&mut server);
            while let Some(cmd) = line_from(&mut client) {
                send_all(server.get_mut(), cmd.as_bytes());
                let Some(reply) = line_from(&mut server) else { break };
                send_all(client.get_mut(), reply.as_bytes());
                let words = cmd.split_whitespace().count();
                let verb = cmd.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                let multiline = match verb.as_str() {
                    "UIDL" | "LIST" | "CAPA" => words == 1,
                    "TOP" | "RETR" => true,
                    _ => false,
                };
                if reply.starts_with("+OK") && multiline {
                    while let Some(data) = line_from(&mut server) {
                        send_all(client.get_mut(), data.as_bytes());
                        if data == ".\r\n" {
                            break;
                        }
                    }
                }
                if verb == "QUIT" {
                    break;
                }
            }
        }
    });
    (port, rx)
}

#[test]
fn pop3_stls_is_used_and_a_refusal_never_sends_credentials() {
    let password = MailAuth::Password(JAN.1.into());
    let (port_ok, _) = pop3_stls_front(false);
    easymail_core::pop3::test_login(HOST, port_ok, MailSecurity::StartTls, JAN.0, &password)
        .expect("POP3 over STLS with a validated certificate");

    let (port_refused, seen) = pop3_stls_front(true);
    let err = easymail_core::pop3::test_login(HOST, port_refused, MailSecurity::StartTls, JAN.0, &password).unwrap_err();
    assert_eq!(err.message_key, "pop3.stls_unsupported");
    let after = String::from_utf8_lossy(&seen.recv_timeout(Duration::from_secs(10)).unwrap()).to_string();
    assert!(!after.to_ascii_uppercase().contains("USER") && !after.contains(JAN.1), "sent after refusal: {after:?}");

    // POP3S checks the host name like IMAPS.
    let err = easymail_core::pop3::test_login("127.0.0.1", pop3s_port(), MailSecurity::ImplicitTls, JAN.0, &password)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::TlsValidationFailed.as_str());
}

#[test]
fn imap_and_smtp_without_encryption_change_flags_and_send_mail() {
    let mut core = new_core(None);
    let acct = "acc:jan@example.test";
    core.execute(CommandDto::with_params(
        "account.create",
        serde_json::json!({
            "id": acct, "email_address": JAN.0, "username": JAN.0, "password": JAN.1, "register_only": true,
            "imap_host": HOST, "imap_port": imap_plain_port(), "imap_tls": "plaintext",
            "smtp_host": HOST, "smtp_port": smtp_plain_port(), "smtp_tls": "plaintext",
            "known_folders": { "sent": "Sent" },
        }),
    ))
    .unwrap();
    wait_for(&core, |t| t == "account.registered", 5000).expect("a stored account carries its confirmation");

    let mut raw = Raw::login(JAN);
    let folder = unique("IT-Plain");
    raw.create(&folder);
    let uid = raw.append(&folder, &message("Bez šifrování", &format!("{}@x", unique("n"))), "");
    core.set_remote_flag(&folder_msg(acct, &folder, uid), "\\Flagged", true).unwrap();
    assert!(raw.flags(&folder, uid).contains("\\Flagged"), "changed over unencrypted IMAP");

    let subject = unique("IT-Plain-Odeslani");
    core.execute(CommandDto::with_params(
        "outbox.enqueue",
        serde_json::json!({ "account_id": acct, "to": [EVA.0], "cc": [], "bcc": [],
                            "subject": subject, "body": "Bez šifrování", "send_delay_seconds": 0 }),
    ))
    .unwrap();
    let evt = wait_for(&core, |t| t == "outbox.sent" || t == "outbox.failed" || t == "outbox.delivery_unknown", 30_000)
        .expect("outbox result");
    assert_eq!(evt.event_type, "outbox.sent", "{:?}", evt.payload);
    let mut eva = Raw::login(EVA);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hits = Vec::new();
    while hits.is_empty() && Instant::now() < deadline {
        hits = eva.search("INBOX", &format!("SUBJECT \"{subject}\""));
    }
    assert_eq!(hits.len(), 1, "sent over unencrypted SMTP");
    core.shutdown(2000).unwrap();
}
