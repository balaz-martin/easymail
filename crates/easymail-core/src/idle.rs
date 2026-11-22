//! IMAP IDLE (RFC 2177, specification §6.2): the server tells EasyMail at
//! once when the inbox changes, so new mail, deletions and read / star changes
//! made elsewhere appear without waiting for the periodic sync.
//!
//! One watcher thread per account holds its own connection on INBOX. It never
//! changes anything: on a change it reports `mailbox.changed` and the UI starts
//! the usual incremental sync of that account (which stores, plays the
//! new-mail sound, runs rules). Behaviour:
//!
//! * no IDLE capability (Seznam.cz, for example): the same connection sends
//!   `NOOP` every minute instead; the server reports new mail, removals and
//!   flag changes in the answer, so mail still appears within a minute;
//! * IDLE is renewed every 9 minutes: home routers and some servers drop a
//!   silent connection well before the 29 minutes RFC 2177 allows, and the
//!   renewal (`DONE` and a new `IDLE`) finds a dead connection;
//! * a lost connection is retried with exponential backoff and jitter
//!   (5 s doubling up to 5 min, ±20 %);
//! * work offline, account removal and shutdown stop the watcher within a few
//!   seconds (the socket is read in 5 s steps to notice the stop flag);
//! * an authentication problem stops it (`idle.stopped`), never a retry loop
//!   against the server.
//!
//! Watchers are plain threads, not runtime tasks, so shutting the runtime down
//! never waits for an idling connection.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{AccountItem, CoreError, ErrorCode, EventEnvelope, EventQueue};

/// IDLE is ended and started again after this long (RFC 2177: < 29 min;
/// shorter, so a connection a router dropped silently is noticed soon).
pub const IDLE_RENEW: Duration = Duration::from_secs(9 * 60);
/// Socket read step: how quickly a stop request is noticed.
const READ_STEP: Duration = Duration::from_secs(5);
const BACKOFF_FIRST: Duration = Duration::from_secs(5);
/// Without IDLE: how often `NOOP` asks the server for changes.
pub const NOOP_EVERY: Duration = Duration::from_secs(60);
const BACKOFF_MAX: Duration = Duration::from_secs(300);

/// What an untagged line during IDLE means for the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleLine {
    /// `* n EXISTS`: new mail (or the count changed).
    Exists,
    /// `* n EXPUNGE` / `* VANISHED`: messages were removed.
    Expunge,
    /// `* n FETCH (FLAGS ...)`: read / star state changed.
    Flags,
    /// `* BYE`: the server closes the connection.
    Bye,
    Other,
}

pub fn classify(line: &str) -> IdleLine {
    let upper = line.trim().to_ascii_uppercase();
    if !upper.starts_with('*') {
        return IdleLine::Other;
    }
    let mut words = upper.split_whitespace().skip(1);
    let first = words.next().unwrap_or("");
    if first == "BYE" {
        return IdleLine::Bye;
    }
    if first == "VANISHED" {
        return IdleLine::Expunge;
    }
    match words.next() {
        Some("EXISTS") if first.parse::<u32>().is_ok() => IdleLine::Exists,
        Some("EXPUNGE") if first.parse::<u32>().is_ok() => IdleLine::Expunge,
        Some("FETCH") if first.parse::<u32>().is_ok() => IdleLine::Flags,
        _ => IdleLine::Other,
    }
}

/// Wait before reconnect attempt `failures` (1, 2, ...), with ±20 % jitter.
pub fn backoff(failures: u32) -> Duration {
    let base = BACKOFF_FIRST.saturating_mul(1u32 << failures.saturating_sub(1).min(10)).min(BACKOFF_MAX);
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let jitter = (nanos % 401) as f64 / 1000.0 - 0.2; // -0.2 ..= 0.2
    base.mul_f64(1.0 + jitter)
}

/// Running watchers: account id → stop flag.
#[derive(Default)]
pub struct IdleWatchers {
    running: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl IdleWatchers {
    pub fn is_running(&self, account_id: &str) -> bool {
        self.running.lock().unwrap().contains_key(account_id)
    }

    pub fn running_accounts(&self) -> Vec<String> {
        let mut v: Vec<String> = self.running.lock().unwrap().keys().cloned().collect();
        v.sort();
        v
    }

    pub fn stop(&self, account_id: &str) {
        if let Some(flag) = self.running.lock().unwrap().remove(account_id) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub fn stop_all(&self) {
        for (_, flag) in self.running.lock().unwrap().drain() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Register a watcher; `None` when one already runs for the account.
    fn register(&self, account_id: &str) -> Option<Arc<AtomicBool>> {
        let mut map = self.running.lock().unwrap();
        if map.contains_key(account_id) {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(false));
        map.insert(account_id.to_string(), flag.clone());
        Some(flag)
    }

    /// The watcher ended by itself: forget it (unless a new one took its place).
    fn finished(&self, account_id: &str, flag: &Arc<AtomicBool>) {
        let mut map = self.running.lock().unwrap();
        if map.get(account_id).is_some_and(|f| Arc::ptr_eq(f, flag)) {
            map.remove(account_id);
        }
    }
}

/// Everything a watcher thread needs from the core.
pub(crate) struct WatcherContext {
    pub account_id: String,
    pub accounts: Arc<Mutex<HashMap<String, AccountItem>>>,
    pub secrets: Arc<dyn easymail_crypto::SecretStore>,
    pub oauth: Arc<crate::oauth::OAuthRuntime>,
    pub offline: Arc<AtomicBool>,
    pub queue: Arc<EventQueue>,
    pub watchers: Arc<IdleWatchers>,
    /// Use `NOOP` even when the server offers IDLE (tests of the fallback).
    pub force_noop: bool,
    pub noop_every: Duration,
}

/// Start the watcher thread for an account. Returns false when one runs.
pub(crate) fn start(ctx: WatcherContext) -> bool {
    let Some(stop) = ctx.watchers.register(&ctx.account_id) else { return false };
    let spawned = std::thread::Builder::new().name("easymail-idle".into()).spawn({
        let stop = stop.clone();
        move || run(ctx, stop)
    });
    spawned.is_ok()
}

fn emit(queue: &EventQueue, account_id: &str, event: &str, payload: serde_json::Value) {
    let mut payload = payload;
    payload["account_id"] = serde_json::json!(account_id);
    queue.push(EventEnvelope::new(event, None).with_account_id(account_id.to_string()).with_payload(payload));
}

/// Sleep in short steps; false when stopped meanwhile.
fn wait(stop: &AtomicBool, offline: &AtomicBool, total: Duration) -> bool {
    let until = Instant::now() + total;
    while Instant::now() < until {
        if stop.load(Ordering::SeqCst) || offline.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250).min(until.saturating_duration_since(Instant::now())));
    }
    true
}

fn run(ctx: WatcherContext, stop: Arc<AtomicBool>) {
    let mut failures = 0u32;
    let mut announced = false;
    while !stop.load(Ordering::SeqCst) && !ctx.offline.load(Ordering::SeqCst) {
        let Some(acct) = ctx.accounts.lock().unwrap().get(&ctx.account_id).cloned() else { break };
        let auth = match crate::mail_auth_for(ctx.secrets.as_ref(), &ctx.oauth, &acct) {
            Ok(a) => a,
            Err(e) => {
                emit(
                    &ctx.queue,
                    &ctx.account_id,
                    "idle.stopped",
                    serde_json::json!({ "code": e.code, "message_key": e.message_key }),
                );
                break;
            }
        };
        match session(&acct, &auth, &stop, &ctx, &mut announced) {
            Ok(()) => failures = 0,
            Err(e) if e.message_key == "idle.unsupported" => {
                emit(&ctx.queue, &ctx.account_id, "idle.unsupported", serde_json::json!({}));
                break;
            }
            Err(e) if matches!(e.code.as_str(), "AUTH_REQUIRED" | "AUTH_REJECTED" | "TOKEN_EXPIRED") => {
                emit(
                    &ctx.queue,
                    &ctx.account_id,
                    "idle.stopped",
                    serde_json::json!({ "code": e.code, "message_key": e.message_key }),
                );
                break;
            }
            Err(_) => {
                failures += 1;
                announced = false;
                if !wait(&stop, &ctx.offline, backoff(failures)) {
                    break;
                }
            }
        }
    }
    ctx.watchers.finished(&ctx.account_id, &stop);
}

type Stream = BufReader<native_tls::TlsStream<TcpStream>>;

fn send(stream: &mut Stream, text: &str) -> Result<(), CoreError> {
    let lost = || CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.connection_lost");
    stream.get_mut().write_all(text.as_bytes()).map_err(|_| lost())?;
    stream.get_mut().flush().map_err(|_| lost())
}

enum Read {
    Line(String),
    Timeout,
}

/// One line, or a read step without data (the partial line is kept in `buf`).
fn read_line(stream: &mut Stream, buf: &mut String) -> Result<Read, CoreError> {
    let lost = || CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.connection_lost");
    match stream.read_line(buf) {
        Ok(0) => Err(lost()),
        Ok(_) if buf.ends_with('\n') => Ok(Read::Line(std::mem::take(buf))),
        Ok(_) => Ok(Read::Timeout),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
            Ok(Read::Timeout)
        }
        Err(_) => Err(lost()),
    }
}

/// Read until the tagged answer, within `limit`; untagged lines are returned.
fn until_tagged(stream: &mut Stream, tag: &str, limit: Duration) -> Result<(bool, Vec<String>), CoreError> {
    let deadline = Instant::now() + limit;
    let mut buf = String::new();
    let mut untagged = Vec::new();
    while Instant::now() < deadline {
        if let Read::Line(line) = read_line(stream, &mut buf)? {
            if let Some(rest) = line.strip_prefix(&format!("{tag} ")) {
                return Ok((rest.to_ascii_uppercase().starts_with("OK"), untagged));
            }
            untagged.push(line);
        }
    }
    Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.no_answer"))
}

fn session(
    acct: &AccountItem,
    auth: &crate::MailAuth,
    stop: &AtomicBool,
    ctx: &WatcherContext,
    announced: &mut bool,
) -> Result<(), CoreError> {
    let mut stream =
        crate::connect_and_login_imap(&acct.imap_host, acct.imap_port, acct.imap_security(), acct.login_name(), auth)?;
    let _ = stream.get_ref().get_ref().set_read_timeout(Some(READ_STEP));

    send(&mut stream, "I0 CAPABILITY\r\n")?;
    let (_, caps) = until_tagged(&mut stream, "I0", Duration::from_secs(30))?;
    let has_idle = caps.iter().any(|l| l.to_ascii_uppercase().split_whitespace().any(|w| w == "IDLE"));
    send(&mut stream, "I1 EXAMINE INBOX\r\n")?; // read-only: never changes \Recent or flags
    let (ok, _) = until_tagged(&mut stream, "I1", Duration::from_secs(30))?;
    if !ok {
        return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.select_failed"));
    }
    let mode = if has_idle && !ctx.force_noop { "idle" } else { "noop" };
    if !*announced {
        emit(&ctx.queue, &ctx.account_id, "idle.started", serde_json::json!({ "folder": "INBOX", "mode": mode }));
        *announced = true;
    }
    if mode == "noop" {
        return noop_loop(&mut stream, stop, ctx);
    }

    let mut n = 1u32;
    loop {
        n += 1;
        let tag = format!("I{n}");
        send(&mut stream, &format!("{tag} IDLE\r\n"))?;
        // Wait for the continuation "+ idling".
        let mut buf = String::new();
        let started = Instant::now();
        loop {
            match read_line(&mut stream, &mut buf)? {
                Read::Line(l) if l.starts_with('+') => break,
                Read::Line(l) if l.starts_with(&format!("{tag} ")) => {
                    return Err(CoreError::new_code(ErrorCode::ImapConflict, "idle.unsupported"));
                }
                Read::Line(_) => {}
                Read::Timeout if started.elapsed() > Duration::from_secs(30) => {
                    return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.no_answer"));
                }
                Read::Timeout => {}
            }
            if stop.load(Ordering::SeqCst) {
                break;
            }
        }
        let idle_since = Instant::now();
        let mut changes: Vec<&'static str> = Vec::new();
        let mut ended = false;
        while !ended {
            if stop.load(Ordering::SeqCst) || ctx.offline.load(Ordering::SeqCst) {
                let _ = send(&mut stream, "DONE\r\n");
                let _ = until_tagged(&mut stream, &tag, Duration::from_secs(5));
                let _ = send(&mut stream, "I0 LOGOUT\r\n");
                return Ok(());
            }
            match read_line(&mut stream, &mut buf)? {
                Read::Line(line) => match classify(&line) {
                    IdleLine::Exists => changes.push("exists"),
                    IdleLine::Expunge => changes.push("expunge"),
                    IdleLine::Flags => changes.push("flags"),
                    IdleLine::Bye => return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.bye")),
                    IdleLine::Other => {}
                },
                // A quiet step: report what arrived (several lines come in a burst).
                Read::Timeout => ended = !changes.is_empty() || idle_since.elapsed() >= IDLE_RENEW,
            }
            if !changes.is_empty() && changes.len() >= 50 {
                ended = true;
            }
        }
        send(&mut stream, "DONE\r\n")?;
        until_tagged(&mut stream, &tag, Duration::from_secs(30))?;
        if !changes.is_empty() {
            changes.sort_unstable();
            changes.dedup();
            emit(
                &ctx.queue,
                &ctx.account_id,
                "mailbox.changed",
                serde_json::json!({ "folder": "INBOX", "changes": changes }),
            );
        }
    }
}

/// Changes reported in untagged lines (`EXISTS`, `EXPUNGE`, `FETCH`), sorted.
fn changes_of(lines: &[String]) -> Result<Vec<&'static str>, CoreError> {
    let mut changes = Vec::new();
    for line in lines {
        match classify(line) {
            IdleLine::Exists => changes.push("exists"),
            IdleLine::Expunge => changes.push("expunge"),
            IdleLine::Flags => changes.push("flags"),
            IdleLine::Bye => return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.bye")),
            IdleLine::Other => {}
        }
    }
    changes.sort_unstable();
    changes.dedup();
    Ok(changes)
}

/// Server without IDLE: ask with `NOOP` every `noop_every`; the answer
/// carries what changed since the last one (RFC 3501 §6.1.2).
fn noop_loop(stream: &mut Stream, stop: &AtomicBool, ctx: &WatcherContext) -> Result<(), CoreError> {
    let mut n = 1u32;
    let mut last = Instant::now();
    let mut buf = String::new();
    loop {
        if stop.load(Ordering::SeqCst) || ctx.offline.load(Ordering::SeqCst) {
            let _ = send(stream, "I0 LOGOUT\r\n");
            return Ok(());
        }
        if last.elapsed() < ctx.noop_every {
            // Between polls: notice a closed connection or BYE early.
            if let Read::Line(line) = read_line(stream, &mut buf)? {
                changes_of(std::slice::from_ref(&line))?;
            }
            continue;
        }
        n += 1;
        let tag = format!("N{n}");
        send(stream, &format!("{tag} NOOP\r\n"))?;
        let (ok, untagged) = until_tagged(stream, &tag, Duration::from_secs(30))?;
        if !ok {
            return Err(CoreError::new_code(ErrorCode::NetworkUnavailable, "idle.noop_failed"));
        }
        last = Instant::now();
        let changes = changes_of(&untagged)?;
        if !changes.is_empty() {
            emit(
                &ctx.queue,
                &ctx.account_id,
                "mailbox.changed",
                serde_json::json!({ "folder": "INBOX", "changes": changes }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_lines_are_classified() {
        assert_eq!(classify("* 23 EXISTS\r\n"), IdleLine::Exists);
        assert_eq!(classify("* 5 expunge"), IdleLine::Expunge);
        assert_eq!(classify("* VANISHED 41"), IdleLine::Expunge);
        assert_eq!(classify("* 7 FETCH (FLAGS (\\Seen))"), IdleLine::Flags);
        assert_eq!(classify("* BYE timeout"), IdleLine::Bye);
        assert_eq!(classify("* 3 RECENT"), IdleLine::Other);
        assert_eq!(classify("* OK Still here"), IdleLine::Other);
        assert_eq!(classify("I2 OK IDLE done"), IdleLine::Other);
        assert_eq!(classify("* EXISTS EXISTS"), IdleLine::Other, "the count must be a number");
    }

    #[test]
    fn noop_answers_report_changes_once() {
        let lines: Vec<String> = ["* 12 EXISTS", "* 1 RECENT", "* 13 EXISTS", "* 4 FETCH (FLAGS (\\Seen))"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(changes_of(&lines).unwrap(), vec!["exists", "flags"]);
        assert!(changes_of(&["* OK nothing".to_string()]).unwrap().is_empty());
        assert!(changes_of(&["* BYE server shutting down".to_string()]).is_err());
    }

    #[test]
    fn backoff_doubles_up_to_five_minutes_with_jitter() {
        let within = |d: Duration, base: u64| {
            let s = d.as_secs_f64();
            s >= base as f64 * 0.79 && s <= base as f64 * 1.21
        };
        assert!(within(backoff(1), 5));
        assert!(within(backoff(2), 10));
        assert!(within(backoff(4), 40));
        assert!(within(backoff(9), 300) && within(backoff(40), 300));
    }

    #[test]
    fn one_watcher_per_account_and_stop_flags() {
        let w = IdleWatchers::default();
        let flag = w.register("a").unwrap();
        assert!(w.register("a").is_none(), "never two connections for one account");
        assert!(w.is_running("a"));
        w.stop("a");
        assert!(flag.load(Ordering::SeqCst) && !w.is_running("a"));
        let b = w.register("b").unwrap();
        let c = w.register("c").unwrap();
        assert_eq!(w.running_accounts(), vec!["b", "c"]);
        w.stop_all();
        assert!(b.load(Ordering::SeqCst) && c.load(Ordering::SeqCst) && w.running_accounts().is_empty());
        // A finished watcher only forgets itself, not a newer one.
        let old = w.register("d").unwrap();
        w.stop("d");
        let new = w.register("d").unwrap();
        w.finished("d", &old);
        assert!(w.is_running("d"));
        w.finished("d", &new);
        assert!(!w.is_running("d"));
    }
}
