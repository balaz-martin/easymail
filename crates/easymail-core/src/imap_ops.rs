//! Server-side message operations: move, copy, delete to Trash and permanent
//! delete (specification §4.3, §6.2, §18.2).
//!
//! Rules:
//! * Every operation names its scope explicitly; deleting the local cache is a
//!   separate step done only after the server confirmed the operation.
//! * Move uses `UID MOVE` when the server has MOVE (RFC 6851), otherwise
//!   `UID COPY` followed by marking the original `\Deleted` (§4.3).
//! * Expunging only ever removes the one message: `UID EXPUNGE` when the server
//!   has UIDPLUS (RFC 4315); without it a plain `EXPUNGE` is used only when
//!   `UID SEARCH DELETED` proves no other message in the folder is marked for
//!   deletion. Otherwise nothing is expunged and the caller is told so.
//! * "Delete" moves to the account's Trash. It never falls back to a permanent
//!   delete when no Trash folder is known.
//! * When the connection fails after a command was sent, the result is unknown:
//!   `IMAP_CONFLICT` / `imap.result_unknown`, and the next sync re-checks (§4.3).
//!
//! The protocol steps run against [`ImapCommandRunner`], so tests drive them
//! without a server.

use std::collections::HashSet;

use crate::imap_folders::quote_mailbox;
use crate::{CoreError, ErrorCode};

/// Tagged completion status of one IMAP command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyStatus {
    Ok,
    No,
    Bad,
}

/// Reply to one command: status, untagged lines and the completion text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImapReply {
    pub status: ReplyStatus,
    pub untagged: Vec<String>,
    pub text: String,
}

/// Sends one command (without tag) and returns its reply. An error means the
/// connection failed; implementations must use `imap.result_unknown` when the
/// command may already have reached the server.
pub trait ImapCommandRunner {
    fn run(&mut self, command: &str) -> Result<ImapReply, CoreError>;
    /// Send `command {n}`, wait for the server's continuation, then the
    /// `n` literal bytes (RFC 3501 §4.3; used by APPEND).
    fn run_literal(&mut self, command: &str, literal: &[u8]) -> Result<ImapReply, CoreError>;
}

/// What happened on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteOutcome {
    /// Done as requested.
    Done,
    /// Copied to the target and the original marked `\Deleted`, but not
    /// expunged (no UIDPLUS and other messages are marked for deletion).
    /// The original disappears at the next expunge by any client.
    MarkedDeleted,
}

fn conflict(key: &str) -> CoreError {
    CoreError::new_code(ErrorCode::ImapConflict, key)
}

fn require_ok(reply: ImapReply, failure_key: &str) -> Result<ImapReply, CoreError> {
    match reply.status {
        ReplyStatus::Ok => Ok(reply),
        ReplyStatus::No if reply.text.to_ascii_uppercase().contains("NONEXISTENT") => {
            Err(CoreError::new_code(ErrorCode::MessageNotFound, failure_key))
        }
        _ => Err(conflict(failure_key)),
    }
}

/// Capabilities from `CAPABILITY`, upper-cased.
pub fn capabilities(runner: &mut dyn ImapCommandRunner) -> Result<HashSet<String>, CoreError> {
    let reply = require_ok(runner.run("CAPABILITY")?, "imap.capability_failed")?;
    Ok(reply
        .untagged
        .iter()
        .filter_map(|l| l.strip_prefix("* CAPABILITY "))
        .flat_map(|l| l.split_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect())
}

fn select(runner: &mut dyn ImapCommandRunner, mailbox: &str) -> Result<(), CoreError> {
    require_ok(runner.run(&format!("SELECT {}", quote_mailbox(mailbox)))?, "imap.folder_select_failed")?;
    Ok(())
}

fn mark_deleted(runner: &mut dyn ImapCommandRunner, uid: u32) -> Result<(), CoreError> {
    require_ok(runner.run(&format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"))?, "imap.store_failed")?;
    Ok(())
}

/// Expunge exactly `uid`. Returns false when that cannot be done safely.
fn expunge_only(runner: &mut dyn ImapCommandRunner, caps: &HashSet<String>, uid: u32) -> Result<bool, CoreError> {
    if caps.contains("UIDPLUS") {
        require_ok(runner.run(&format!("UID EXPUNGE {uid}"))?, "imap.expunge_failed")?;
        return Ok(true);
    }
    let found = require_ok(runner.run("UID SEARCH DELETED")?, "imap.search_failed")?;
    let deleted: Vec<u32> = found
        .untagged
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .flat_map(|l| l.split_whitespace())
        .filter_map(|n| n.parse().ok())
        .collect();
    if deleted.iter().all(|&d| d == uid) {
        require_ok(runner.run("EXPUNGE")?, "imap.expunge_failed")?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Move `uid` from `source` to `target` (§4.3).
pub fn move_message(
    runner: &mut dyn ImapCommandRunner,
    source: &str,
    uid: u32,
    target: &str,
) -> Result<RemoteOutcome, CoreError> {
    if uid == 0 {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.invalid_uid"));
    }
    if source == target {
        return Err(conflict("message.same_folder"));
    }
    let caps = capabilities(runner)?;
    select(runner, source)?;
    if caps.contains("MOVE") {
        require_ok(runner.run(&format!("UID MOVE {uid} {}", quote_mailbox(target)))?, "imap.move_failed")?;
        return Ok(RemoteOutcome::Done);
    }
    require_ok(runner.run(&format!("UID COPY {uid} {}", quote_mailbox(target)))?, "imap.copy_failed")?;
    mark_deleted(runner, uid)?;
    if expunge_only(runner, &caps, uid)? { Ok(RemoteOutcome::Done) } else { Ok(RemoteOutcome::MarkedDeleted) }
}

/// Copy `uid` from `source` to `target`; the original stays.
pub fn copy_message(
    runner: &mut dyn ImapCommandRunner,
    source: &str,
    uid: u32,
    target: &str,
) -> Result<RemoteOutcome, CoreError> {
    if uid == 0 {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.invalid_uid"));
    }
    select(runner, source)?;
    require_ok(runner.run(&format!("UID COPY {uid} {}", quote_mailbox(target)))?, "imap.copy_failed")?;
    Ok(RemoteOutcome::Done)
}

/// Delete to Trash: a move into the account's Trash folder. A message that is
/// already in Trash is refused (permanent delete is a separate, confirmed action).
pub fn delete_to_trash(
    runner: &mut dyn ImapCommandRunner,
    source: &str,
    uid: u32,
    trash: Option<&str>,
) -> Result<RemoteOutcome, CoreError> {
    let trash = trash
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "folder.trash_not_found"))?;
    if source == trash {
        return Err(conflict("message.already_in_trash"));
    }
    move_message(runner, source, uid, trash)
}

/// Permanently delete `uid` (the user confirmed it). Never expunges other
/// messages: without a safe expunge the flag is removed again and the
/// operation fails, so nothing changes.
pub fn delete_permanently(
    runner: &mut dyn ImapCommandRunner,
    source: &str,
    uid: u32,
) -> Result<RemoteOutcome, CoreError> {
    if uid == 0 {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.invalid_uid"));
    }
    let caps = capabilities(runner)?;
    select(runner, source)?;
    mark_deleted(runner, uid)?;
    if expunge_only(runner, &caps, uid)? {
        return Ok(RemoteOutcome::Done);
    }
    let _ = runner.run(&format!("UID STORE {uid} -FLAGS.SILENT (\\Deleted)"));
    Err(conflict("imap.expunge_unsafe"))
}

/// Set (`add`) or clear one flag of a message; an error unless the server confirmed it.
pub fn store_flag(
    runner: &mut dyn ImapCommandRunner,
    mailbox: &str,
    uid: u32,
    flag: &str,
    add: bool,
) -> Result<(), CoreError> {
    if uid == 0 {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.invalid_uid"));
    }
    select(runner, mailbox)?;
    let op = if add { "+FLAGS.SILENT" } else { "-FLAGS.SILENT" };
    require_ok(runner.run(&format!("UID STORE {uid} {op} ({flag})"))?, "imap.store_failed")?;
    Ok(())
}

/// Result of applying a change made offline after looking at the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagOutcome {
    /// The server had the old state; the change was stored.
    Stored,
    /// Another client had already made the same change; nothing was written.
    AlreadySet,
    /// The message is no longer in the folder (deleted or moved elsewhere).
    Missing,
}

/// Flags of `uid` from the FETCH responses (other messages' unsolicited
/// FETCH lines are ignored).
fn fetched_flags(lines: &[String], uid: u32) -> Option<Vec<String>> {
    lines.iter().filter(|l| l.contains(" FETCH (")).find_map(|line| {
        let upper = line.to_ascii_uppercase();
        let pos = upper.find("UID ")?;
        let digits: String = upper[pos + 4..].chars().take_while(char::is_ascii_digit).collect();
        if digits.parse::<u32>().ok()? != uid {
            return None;
        }
        let start = upper.find("FLAGS (")? + 7;
        let end = start + upper[start..].find(')')?;
        Some(upper[start..end].split_whitespace().map(str::to_string).collect())
    })
}

/// Apply a flag change made offline (§6.4): first look at the message on the
/// server, so a change another client made in the meantime is never written
/// over blindly and a message that is gone is reported, not "changed".
pub fn store_flag_checked(
    runner: &mut dyn ImapCommandRunner,
    mailbox: &str,
    uid: u32,
    flag: &str,
    add: bool,
) -> Result<FlagOutcome, CoreError> {
    if uid == 0 {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.invalid_uid"));
    }
    if let Err(e) = select(runner, mailbox) {
        // The folder itself is gone (deleted or renamed by another client).
        return if e.message_key == "imap.folder_select_failed" { Ok(FlagOutcome::Missing) } else { Err(e) };
    }
    let reply = require_ok(runner.run(&format!("UID FETCH {uid} (FLAGS)"))?, "imap.fetch_failed")?;
    let Some(flags) = fetched_flags(&reply.untagged, uid) else { return Ok(FlagOutcome::Missing) };
    if flags.iter().any(|f| f.eq_ignore_ascii_case(flag)) == add {
        return Ok(FlagOutcome::AlreadySet);
    }
    let op = if add { "+FLAGS.SILENT" } else { "-FLAGS.SILENT" };
    require_ok(runner.run(&format!("UID STORE {uid} {op} ({flag})"))?, "imap.store_failed")?;
    Ok(FlagOutcome::Stored)
}

/// Whether a message with this Message-ID is in the mailbox (UID SEARCH HEADER).
pub fn mailbox_has_message_id(
    runner: &mut dyn ImapCommandRunner,
    mailbox: &str,
    message_id: &str,
) -> Result<bool, CoreError> {
    let clean: String = message_id.trim().chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').collect();
    if clean.is_empty() {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.no_message_id"));
    }
    select(runner, mailbox)?;
    let reply = require_ok(runner.run(&format!("UID SEARCH HEADER Message-ID \"{clean}\""))?, "imap.search_failed")?;
    Ok(reply
        .untagged
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .any(|l| l.split_whitespace().any(|n| n.parse::<u32>().is_ok())))
}

/// Store a message in a mailbox (MBOX import). The bytes are sent unchanged.
pub fn append_message(
    runner: &mut dyn ImapCommandRunner,
    mailbox: &str,
    raw: &[u8],
    seen: bool,
) -> Result<(), CoreError> {
    let flags = if seen { "(\\Seen) " } else { "" };
    require_ok(runner.run_literal(&format!("APPEND {} {flags}", quote_mailbox(mailbox)), raw)?, "imap.append_failed")?;
    Ok(())
}

/// LIST entry of one mailbox (its delimiter and flags), if the server has it.
pub fn list_mailbox(
    runner: &mut dyn ImapCommandRunner,
    name: &str,
) -> Result<Option<crate::imap_folders::ListEntry>, CoreError> {
    let reply = require_ok(runner.run(&format!("LIST \"\" {}", quote_mailbox(name)))?, "imap.list_failed")?;
    Ok(reply.untagged.iter().filter_map(|l| crate::imap_folders::parse_list_line(l)).find(|e| e.raw_name == name))
}

/// Remote name for a new folder `leaf` (encoded) inside `parent`, using the
/// parent's hierarchy delimiter from the server.
pub fn child_mailbox_name(runner: &mut dyn ImapCommandRunner, parent: &str, leaf: &str) -> Result<String, CoreError> {
    let entry = list_mailbox(runner, parent)?
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "folder.unknown_mailbox"))?;
    if entry.flags_upper.contains("\\NOINFERIORS") {
        return Err(conflict("folder.no_subfolders"));
    }
    let delimiter = entry.delimiter.ok_or_else(|| conflict("folder.no_hierarchy"))?;
    if leaf.contains(delimiter) {
        return Err(conflict("folder.name_contains_delimiter"));
    }
    Ok(format!("{parent}{delimiter}{leaf}"))
}

/// Create a mailbox (`folder.new`). `name` is the encoded remote name.
pub fn create_mailbox(runner: &mut dyn ImapCommandRunner, name: &str) -> Result<(), CoreError> {
    if name.trim().is_empty() {
        return Err(conflict("folder.invalid_name"));
    }
    require_ok(runner.run(&format!("CREATE {}", quote_mailbox(name)))?, "imap.create_failed")?;
    let _ = runner.run(&format!("SUBSCRIBE {}", quote_mailbox(name)));
    Ok(())
}

/// Delete a mailbox on the server (confirmed by the user; its messages go
/// with it). The inbox can never be deleted.
pub fn delete_mailbox(runner: &mut dyn ImapCommandRunner, name: &str) -> Result<(), CoreError> {
    if name.trim().is_empty() || name.eq_ignore_ascii_case("INBOX") {
        return Err(conflict("folder.cannot_delete"));
    }
    let _ = runner.run(&format!("UNSUBSCRIBE {}", quote_mailbox(name)));
    require_ok(runner.run(&format!("DELETE {}", quote_mailbox(name)))?, "imap.delete_folder_failed")?;
    Ok(())
}

/// Remote name for renaming `from` to `leaf` (encoded) at the same level of
/// the hierarchy, using the server's delimiter.
pub fn sibling_mailbox_name(runner: &mut dyn ImapCommandRunner, from: &str, leaf: &str) -> Result<String, CoreError> {
    if leaf.trim().is_empty() {
        return Err(conflict("folder.invalid_name"));
    }
    let entry = list_mailbox(runner, from)?
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "folder.unknown_mailbox"))?;
    let Some(delimiter) = entry.delimiter else { return Ok(leaf.to_string()) };
    if leaf.contains(delimiter) {
        return Err(conflict("folder.name_contains_delimiter"));
    }
    Ok(match from.rfind(delimiter) {
        Some(i) => format!("{}{delimiter}{leaf}", &from[..i]),
        None => leaf.to_string(),
    })
}

/// Rename a mailbox on the server and move the subscription along.
pub fn rename_mailbox(runner: &mut dyn ImapCommandRunner, from: &str, to: &str) -> Result<(), CoreError> {
    if from.eq_ignore_ascii_case("INBOX") || to.trim().is_empty() {
        return Err(conflict("folder.cannot_rename"));
    }
    require_ok(
        runner.run(&format!("RENAME {} {}", quote_mailbox(from), quote_mailbox(to)))?,
        "imap.rename_folder_failed",
    )?;
    let _ = runner.run(&format!("UNSUBSCRIBE {}", quote_mailbox(from)));
    let _ = runner.run(&format!("SUBSCRIBE {}", quote_mailbox(to)));
    Ok(())
}

/// Message count, unseen count and UIDVALIDITY of a mailbox (folder properties).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct MailboxStatus {
    pub messages: u32,
    pub unseen: u32,
    pub uidvalidity: u32,
}

pub fn mailbox_status(runner: &mut dyn ImapCommandRunner, name: &str) -> Result<MailboxStatus, CoreError> {
    let reply = require_ok(
        runner.run(&format!("STATUS {} (MESSAGES UNSEEN UIDVALIDITY)", quote_mailbox(name)))?,
        "imap.status_failed",
    )?;
    let mut status = MailboxStatus::default();
    for line in &reply.untagged {
        let Some(open) = line.rfind('(') else { continue };
        let items: Vec<&str> = line[open + 1..].trim_end_matches(')').split_whitespace().collect();
        for pair in items.chunks(2) {
            if let [key, value] = pair {
                let v = value.parse().unwrap_or(0);
                match key.to_ascii_uppercase().as_str() {
                    "MESSAGES" => status.messages = v,
                    "UNSEEN" => status.unseen = v,
                    "UIDVALIDITY" => status.uidvalidity = v,
                    _ => {}
                }
            }
        }
    }
    Ok(status)
}

/// Permanently remove every message in the Trash folder (`tools.empty_trash`,
/// confirmed by the user with the message count). Returns the number removed.
pub fn empty_mailbox(runner: &mut dyn ImapCommandRunner, name: &str) -> Result<u32, CoreError> {
    let status = mailbox_status(runner, name)?;
    if status.messages == 0 {
        return Ok(0);
    }
    select(runner, name)?;
    require_ok(runner.run("STORE 1:* +FLAGS.SILENT (\\Deleted)")?, "imap.store_failed")?;
    require_ok(runner.run("EXPUNGE")?, "imap.expunge_failed")?;
    Ok(status.messages)
}

// --- real connection ---------------------------------------------------------

/// [`ImapCommandRunner`] over an authenticated TLS connection.
pub struct TlsImapRunner<S: std::io::Read + std::io::Write> {
    stream: std::io::BufReader<S>,
    next_tag: u32,
}

impl<S: std::io::Read + std::io::Write> TlsImapRunner<S> {
    pub fn new(stream: std::io::BufReader<S>) -> Self {
        Self { stream, next_tag: 1 }
    }
}

impl<S: std::io::Read + std::io::Write> TlsImapRunner<S> {
    fn next_tag(&mut self) -> String {
        let tag = format!("M{:03}", self.next_tag);
        self.next_tag += 1;
        tag
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        self.stream
            .get_mut()
            .write_all(bytes)
            .and_then(|_| self.stream.get_mut().flush())
            .map_err(|_| conflict("imap.result_unknown"))
    }

    fn read_reply(&mut self, tag: &str) -> Result<ImapReply, CoreError> {
        use std::io::BufRead;
        let mut untagged = Vec::new();
        loop {
            let mut buf = String::new();
            match self.stream.read_line(&mut buf) {
                Ok(0) | Err(_) => return Err(conflict("imap.result_unknown")),
                Ok(_) => {}
            }
            let text = buf.trim_end_matches(['\r', '\n']).to_string();
            if text.starts_with('+') && tag.ends_with('+') {
                return Ok(ImapReply { status: ReplyStatus::Ok, untagged, text });
            }
            if let Some(rest) = text.strip_prefix(&format!("{} ", tag.trim_end_matches('+'))) {
                let upper = rest.to_ascii_uppercase();
                let status = if upper.starts_with("OK") {
                    ReplyStatus::Ok
                } else if upper.starts_with("NO") {
                    ReplyStatus::No
                } else {
                    ReplyStatus::Bad
                };
                return Ok(ImapReply { status, untagged, text: rest.to_string() });
            }
            untagged.push(text);
        }
    }
}

impl<S: std::io::Read + std::io::Write> ImapCommandRunner for TlsImapRunner<S> {
    fn run(&mut self, command: &str) -> Result<ImapReply, CoreError> {
        let tag = self.next_tag();
        self.send(format!("{tag} {command}\r\n").as_bytes())?;
        self.read_reply(&tag)
    }

    fn run_literal(&mut self, command: &str, literal: &[u8]) -> Result<ImapReply, CoreError> {
        let tag = self.next_tag();
        self.send(format!("{tag} {command}{{{}}}\r\n", literal.len()).as_bytes())?;
        // A "+" continuation (marked by the "+" suffix) or a tagged refusal.
        let first = self.read_reply(&format!("{tag}+"))?;
        if !first.text.starts_with('+') {
            return Ok(first);
        }
        self.send(literal)?;
        self.send(b"\r\n")?;
        self.read_reply(&tag)
    }
}

impl<S: std::io::Read + std::io::Write> Drop for TlsImapRunner<S> {
    fn drop(&mut self) {
        let _ = self.stream.get_mut().write_all(b"M999 LOGOUT\r\n");
        let _ = self.stream.get_mut().flush();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Scripted server: records commands, answers from a table.
    pub struct FakeServer {
        pub caps: &'static str,
        pub log: Vec<String>,
        pub deleted: Vec<u32>,
        pub fail_on: Option<&'static str>,
        pub drop_on: Option<&'static str>,
        pub mailbox_messages: u32,
        /// Flags `UID FETCH` reports for any UID; `None`: the message is gone.
        pub fetch_flags: Option<&'static str>,
    }

    impl FakeServer {
        pub fn new(caps: &'static str) -> Self {
            Self {
                caps,
                log: vec![],
                deleted: vec![],
                fail_on: None,
                drop_on: None,
                mailbox_messages: 3,
                fetch_flags: None,
            }
        }
    }

    impl ImapCommandRunner for FakeServer {
        fn run(&mut self, command: &str) -> Result<ImapReply, CoreError> {
            self.log.push(command.to_string());
            if self.drop_on.is_some_and(|p| command.starts_with(p)) {
                return Err(conflict("imap.result_unknown"));
            }
            let ok =
                |untagged: Vec<String>| Ok(ImapReply { status: ReplyStatus::Ok, untagged, text: "OK done".into() });
            if self.fail_on.is_some_and(|p| command.starts_with(p)) {
                return Ok(ImapReply { status: ReplyStatus::No, untagged: vec![], text: "NO failed".into() });
            }
            if command == "CAPABILITY" {
                return ok(vec![format!("* CAPABILITY IMAP4rev1 {}", self.caps)]);
            }
            if let Some(rest) = command.strip_prefix("UID SEARCH HEADER Message-ID ") {
                let hit = if rest.contains("<ano@x>") { "* SEARCH 12" } else { "* SEARCH" };
                return ok(vec![hit.to_string()]);
            }
            if command == "UID SEARCH DELETED" {
                let ids: Vec<String> = self.deleted.iter().map(|d| d.to_string()).collect();
                return ok(vec![format!("* SEARCH {}", ids.join(" "))]);
            }
            if let Some(rest) = command.strip_prefix("UID STORE ") {
                let uid: u32 = rest.split_whitespace().next().unwrap().parse().unwrap();
                if rest.contains("+FLAGS") {
                    self.deleted.push(uid);
                } else {
                    self.deleted.retain(|&d| d != uid);
                }
            }
            if let Some(rest) = command.strip_prefix("UID FETCH ") {
                let uid = rest.split_whitespace().next().unwrap_or("0");
                return ok(self
                    .fetch_flags
                    .map(|f| {
                        vec![
                            "* 2 FETCH (FLAGS (\\Recent) UID 999)".to_string(),
                            format!("* 1 FETCH (UID {uid} FLAGS ({f}))"),
                        ]
                    })
                    .unwrap_or_default());
            }
            if let Some(rest) = command.strip_prefix("LIST \"\" ") {
                let name = rest.trim_matches('"').to_string();
                let line = match name.as_str() {
                    "Flat" => "* LIST () NIL Flat".to_string(),
                    "Leaf" => "* LIST (\\Noinferiors) \"/\" Leaf".to_string(),
                    "Missing" => return ok(vec![]),
                    _ => format!("* LIST (\\HasChildren) \".\" \"{name}\""),
                };
                return ok(vec![line]);
            }
            if command.starts_with("STATUS ") {
                return ok(vec![format!(
                    "* STATUS \"Trash\" (MESSAGES {} UNSEEN 1 UIDVALIDITY 7)",
                    self.mailbox_messages
                )]);
            }
            ok(vec![])
        }

        fn run_literal(&mut self, command: &str, literal: &[u8]) -> Result<ImapReply, CoreError> {
            self.run(&format!("{command}{{{}}}", literal.len()))
        }
    }

    fn sent(s: &FakeServer) -> Vec<&str> {
        s.log.iter().map(String::as_str).filter(|c| *c != "CAPABILITY").collect()
    }

    #[test]
    fn delete_and_rename_folders_never_touch_the_inbox_and_keep_the_level() {
        let mut s = FakeServer::new("");
        delete_mailbox(&mut s, "Projekty.Stare").unwrap();
        assert_eq!(sent(&s), vec!["UNSUBSCRIBE \"Projekty.Stare\"", "DELETE \"Projekty.Stare\""]);
        assert_eq!(delete_mailbox(&mut s, "inbox").unwrap_err().message_key, "folder.cannot_delete");

        let mut s = FakeServer::new("");
        assert_eq!(sibling_mailbox_name(&mut s, "Projekty.Stare", "Nove").unwrap(), "Projekty.Nove");
        assert_eq!(sibling_mailbox_name(&mut s, "Top", "Jiny").unwrap(), "Jiny");
        assert_eq!(sibling_mailbox_name(&mut s, "Flat", "Novy").unwrap(), "Novy", "no hierarchy");
        assert_eq!(
            sibling_mailbox_name(&mut s, "Top", "a.b").unwrap_err().message_key,
            "folder.name_contains_delimiter"
        );
        assert_eq!(sibling_mailbox_name(&mut s, "Missing", "x").unwrap_err().message_key, "folder.unknown_mailbox");

        let mut s = FakeServer::new("");
        rename_mailbox(&mut s, "Projekty.Stare", "Projekty.Nove").unwrap();
        assert_eq!(
            sent(&s),
            vec![
                "RENAME \"Projekty.Stare\" \"Projekty.Nove\"",
                "UNSUBSCRIBE \"Projekty.Stare\"",
                "SUBSCRIBE \"Projekty.Nove\""
            ]
        );
        assert_eq!(rename_mailbox(&mut s, "INBOX", "X").unwrap_err().message_key, "folder.cannot_rename");

        let mut s = FakeServer::new("");
        s.fail_on = Some("DELETE");
        assert_eq!(delete_mailbox(&mut s, "Projekty").unwrap_err().message_key, "imap.delete_folder_failed");
    }

    #[test]
    fn offline_flag_changes_look_at_the_server_first() {
        // The server still has the old state: the change is stored.
        let mut s = FakeServer::new("");
        s.fetch_flags = Some("\\Seen");
        assert_eq!(store_flag_checked(&mut s, "INBOX", 4, "\\Seen", false).unwrap(), FlagOutcome::Stored);
        assert_eq!(sent(&s), vec!["SELECT \"INBOX\"", "UID FETCH 4 (FLAGS)", "UID STORE 4 -FLAGS.SILENT (\\Seen)"]);
        // Another client already did the same: nothing is written.
        let mut s = FakeServer::new("");
        s.fetch_flags = Some("\\Seen \\Flagged");
        assert_eq!(store_flag_checked(&mut s, "INBOX", 4, "\\flagged", true).unwrap(), FlagOutcome::AlreadySet);
        assert!(!s.log.iter().any(|c| c.starts_with("UID STORE")));
        // The message is gone; so is a folder that cannot be selected.
        let mut s = FakeServer::new("");
        assert_eq!(store_flag_checked(&mut s, "INBOX", 4, "\\Seen", true).unwrap(), FlagOutcome::Missing);
        s.fail_on = Some("SELECT");
        assert_eq!(store_flag_checked(&mut s, "Stara", 4, "\\Seen", true).unwrap(), FlagOutcome::Missing);
        // A lost connection is an error, never "missing".
        let mut s = FakeServer::new("");
        s.drop_on = Some("UID FETCH");
        assert!(store_flag_checked(&mut s, "INBOX", 4, "\\Seen", true).is_err());
    }

    #[test]
    fn move_uses_uid_move_when_available() {
        let mut s = FakeServer::new("MOVE UIDPLUS");
        assert_eq!(move_message(&mut s, "INBOX", 7, "Archiv").unwrap(), RemoteOutcome::Done);
        assert_eq!(sent(&s), vec!["SELECT \"INBOX\"", "UID MOVE 7 \"Archiv\""]);
    }

    #[test]
    fn move_without_move_copies_marks_and_expunges_only_that_uid() {
        let mut s = FakeServer::new("UIDPLUS");
        assert_eq!(move_message(&mut s, "INBOX", 7, "Archiv").unwrap(), RemoteOutcome::Done);
        assert_eq!(
            sent(&s),
            vec!["SELECT \"INBOX\"", "UID COPY 7 \"Archiv\"", "UID STORE 7 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 7"]
        );
    }

    #[test]
    fn plain_expunge_never_removes_other_deleted_messages() {
        let mut s = FakeServer::new("");
        s.deleted = vec![3]; // another message already marked by some client
        assert_eq!(move_message(&mut s, "INBOX", 7, "Archiv").unwrap(), RemoteOutcome::MarkedDeleted);
        assert!(!s.log.iter().any(|c| c == "EXPUNGE"));

        let mut alone = FakeServer::new("");
        assert_eq!(move_message(&mut alone, "INBOX", 7, "Archiv").unwrap(), RemoteOutcome::Done);
        assert!(alone.log.iter().any(|c| c == "EXPUNGE"), "safe: only our message is marked");
    }

    #[test]
    fn delete_goes_to_trash_and_never_falls_back_to_permanent() {
        let mut s = FakeServer::new("MOVE");
        delete_to_trash(&mut s, "INBOX", 5, Some("Ko&AWE-")).unwrap();
        assert!(s.log.contains(&"UID MOVE 5 \"Ko&AWE-\"".to_string()));

        let mut no_trash = FakeServer::new("MOVE UIDPLUS");
        let err = delete_to_trash(&mut no_trash, "INBOX", 5, None).unwrap_err();
        assert_eq!(err.message_key, "folder.trash_not_found");
        assert!(no_trash.log.is_empty(), "nothing sent to the server");

        let err = delete_to_trash(&mut FakeServer::new("MOVE"), "Trash", 5, Some("Trash")).unwrap_err();
        assert_eq!(err.message_key, "message.already_in_trash");
    }

    #[test]
    fn permanent_delete_expunges_only_the_message_or_changes_nothing() {
        let mut s = FakeServer::new("UIDPLUS");
        delete_permanently(&mut s, "INBOX", 9).unwrap();
        assert_eq!(sent(&s), vec!["SELECT \"INBOX\"", "UID STORE 9 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 9"]);

        let mut unsafe_server = FakeServer::new("");
        unsafe_server.deleted = vec![2];
        let err = delete_permanently(&mut unsafe_server, "INBOX", 9).unwrap_err();
        assert_eq!(err.message_key, "imap.expunge_unsafe");
        assert!(!unsafe_server.log.iter().any(|c| c == "EXPUNGE"));
        assert_eq!(unsafe_server.deleted, vec![2], "our \\Deleted flag was removed again");
    }

    #[test]
    fn server_refusal_and_lost_connection_are_errors_not_success() {
        let mut s = FakeServer::new("MOVE");
        s.fail_on = Some("UID MOVE");
        assert_eq!(move_message(&mut s, "INBOX", 7, "X").unwrap_err().code, "IMAP_CONFLICT");

        let mut d = FakeServer::new("MOVE");
        d.drop_on = Some("UID MOVE");
        assert_eq!(move_message(&mut d, "INBOX", 7, "X").unwrap_err().message_key, "imap.result_unknown");
    }

    #[test]
    fn append_sends_the_literal_size_and_flags() {
        let mut s = FakeServer::new("");
        append_message(&mut s, "Archiv", b"Subject: x\r\n\r\nahoj\r\n", true).unwrap();
        assert_eq!(s.log, vec!["APPEND \"Archiv\" (\\Seen) {20}"]);
        s.fail_on = Some("APPEND");
        assert!(append_message(&mut s, "Archiv", b"x", false).is_err());
    }

    #[test]
    fn store_flag_reports_refusal() {
        let mut s = FakeServer::new("");
        store_flag(&mut s, "INBOX", 4, "\\Seen", true).unwrap();
        assert_eq!(s.log, vec!["SELECT \"INBOX\"", "UID STORE 4 +FLAGS.SILENT (\\Seen)"]);
        s.fail_on = Some("UID STORE");
        assert!(store_flag(&mut s, "INBOX", 4, "\\Flagged", false).is_err());
    }

    #[test]
    fn subfolder_names_use_the_parents_delimiter() {
        let mut s = FakeServer::new("");
        assert_eq!(child_mailbox_name(&mut s, "INBOX", "Archiv").unwrap(), "INBOX.Archiv");
        assert_eq!(child_mailbox_name(&mut s, "Flat", "x").unwrap_err().message_key, "folder.no_hierarchy");
        assert_eq!(child_mailbox_name(&mut s, "Leaf", "x").unwrap_err().message_key, "folder.no_subfolders");
        assert_eq!(child_mailbox_name(&mut s, "Missing", "x").unwrap_err().message_key, "folder.unknown_mailbox");
        assert_eq!(
            child_mailbox_name(&mut s, "INBOX", "a.b").unwrap_err().message_key,
            "folder.name_contains_delimiter"
        );
    }

    #[test]
    fn message_id_search_finds_and_quotes_safely() {
        let mut s = FakeServer::new("");
        assert!(mailbox_has_message_id(&mut s, "Sent", "<ano@x>").unwrap());
        assert!(!mailbox_has_message_id(&mut s, "Sent", "<ne@x>").unwrap());
        mailbox_has_message_id(&mut s, "Sent", "<a\"b@x>").unwrap();
        assert!(
            s.log.iter().any(|c| c == "UID SEARCH HEADER Message-ID \"<ab@x>\""),
            "quotes cannot break the command"
        );
        assert!(mailbox_has_message_id(&mut s, "Sent", "  ").is_err());
    }

    #[test]
    fn copy_keeps_the_original() {
        let mut s = FakeServer::new("MOVE UIDPLUS");
        copy_message(&mut s, "INBOX", 4, "Archiv").unwrap();
        assert_eq!(s.log, vec!["SELECT \"INBOX\"", "UID COPY 4 \"Archiv\""]);
    }

    #[test]
    fn mailbox_names_are_quoted_safely() {
        let mut s = FakeServer::new("MOVE");
        move_message(&mut s, "INBOX", 1, "a\"b\\c").unwrap();
        assert!(s.log.contains(&"UID MOVE 1 \"a\\\"b\\\\c\"".to_string()));
    }

    #[test]
    fn status_create_and_empty_trash() {
        let mut s = FakeServer::new("");
        assert_eq!(mailbox_status(&mut s, "Trash").unwrap(), MailboxStatus { messages: 3, unseen: 1, uidvalidity: 7 });
        assert_eq!(empty_mailbox(&mut s, "Trash").unwrap(), 3);
        assert!(s.log.contains(&"EXPUNGE".to_string()));
        let mut empty = FakeServer::new("");
        empty.mailbox_messages = 0;
        assert_eq!(empty_mailbox(&mut empty, "Trash").unwrap(), 0);
        assert!(!empty.log.iter().any(|c| c.starts_with("STORE")));

        let mut c = FakeServer::new("");
        create_mailbox(&mut c, "Projekty").unwrap();
        assert_eq!(c.log[0], "CREATE \"Projekty\"");
        assert!(create_mailbox(&mut c, "  ").is_err());
    }
}
