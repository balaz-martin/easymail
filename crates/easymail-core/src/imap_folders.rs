//! IMAP folder handling: LIST parsing, modified UTF-7 names, special-use roles,
//! incremental-sync state and message references (specification §4.2, §6.1, §6.2).

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;

/// Role of a synchronised folder. Only these folders are synchronised today.
pub const ROLE_INBOX: &str = "inbox";
pub const ROLE_SENT: &str = "sent";
/// Any other server folder (Trash, Junk, custom), synchronised on demand.
pub const ROLE_FOLDER: &str = "folder";

/// Folder key inside the id of a message in a non-inbox/sent folder:
/// `M` + hex of the remote (encoded) name, so any name is safe in the id.
pub fn folder_message_key(remote_name: &str) -> String {
    let hex: String = remote_name.bytes().map(|b| format!("{b:02x}")).collect();
    format!("M{hex}")
}

fn decode_folder_key(key: &str) -> Option<String> {
    let hex = key.strip_prefix('M')?;
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let bytes: Option<Vec<u8>> =
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect();
    String::from_utf8(bytes?).ok()
}

/// Local id of a message: `{account}:INBOX|SENT|M<hex>:{uid}`.
pub fn message_id(account_id: &str, role: &str, mailbox: &str, uid: u32) -> String {
    let key = if role == ROLE_FOLDER { folder_message_key(mailbox) } else { folder_key(role).to_string() };
    format!("{account_id}:{key}:{uid}")
}

/// Folder key used inside local message ids: `{account_id}:{KEY}:{uid}`.
pub fn folder_key(role: &str) -> &'static str {
    if role == ROLE_SENT { "SENT" } else { "INBOX" }
}

/// Decode an IMAP modified UTF-7 mailbox name (RFC 3501 §5.1.3).
/// Malformed input is returned unchanged rather than guessed.
pub fn decode_imap_utf7(name: &str) -> String {
    let mut out = String::new();
    let mut rest = name;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('-') else {
            return name.to_string();
        };
        let chunk = &after[..end];
        if chunk.is_empty() {
            out.push('&');
        } else {
            let b64 = chunk.replace(',', "/");
            let Ok(bytes) = STANDARD_NO_PAD.decode(b64.trim_end_matches('=')) else {
                return name.to_string();
            };
            if bytes.len() % 2 != 0 {
                return name.to_string();
            }
            let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            match String::from_utf16(&units) {
                Ok(s) => out.push_str(&s),
                Err(_) => return name.to_string(),
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// One `* LIST` response: upper-cased flags and the raw (encoded) mailbox name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub flags_upper: String,
    pub raw_name: String,
    /// Hierarchy delimiter from the LIST response (`None` for NIL: flat).
    pub delimiter: Option<char>,
}

impl ListEntry {
    /// `\Noselect` / `\NonExistent` folders only hold other folders.
    pub fn selectable(&self) -> bool {
        !(self.flags_upper.contains("\\NOSELECT") || self.flags_upper.contains("\\NONEXISTENT"))
    }
}

/// Remote name of the parent folder, from the server's delimiter.
pub fn parent_name<'a>(remote_name: &'a str, delimiter: Option<&str>) -> Option<&'a str> {
    let d = delimiter.filter(|d| !d.is_empty())?;
    let (parent, leaf) = remote_name.rsplit_once(d)?;
    (!parent.is_empty() && !leaf.is_empty()).then_some(parent)
}

/// Parse `* LIST (\HasNoChildren \Sent) "/" "Sent Items"` and the atom form
/// `* LIST () "." INBOX.Sent`. Literal names (`{n}`) are not supported and skipped.
pub fn parse_list_line(line: &str) -> Option<ListEntry> {
    let line = line.trim_end_matches(['\r', '\n']);
    let rest = line.strip_prefix("* LIST ").or_else(|| line.strip_prefix("* XLIST "))?;
    let open = rest.find('(')?;
    let close = rest[open..].find(')')? + open;
    let flags_upper = rest[open + 1..close].to_ascii_uppercase();
    let mut tail = rest[close + 1..].trim_start();

    // Hierarchy delimiter: quoted char or NIL.
    let delimiter;
    if let Some(stripped) = tail.strip_prefix('"') {
        let mut chars = stripped.char_indices();
        let mut end = None;
        let mut value = None;
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                value = chars.next().map(|(_, e)| e);
                continue;
            }
            if c == '"' {
                end = Some(i);
                break;
            }
            value.get_or_insert(c);
        }
        delimiter = value;
        tail = stripped[end? + 1..].trim_start();
    } else if tail.len() >= 3 && tail[..3].eq_ignore_ascii_case("NIL") {
        delimiter = None;
        tail = tail[3..].trim_start();
    } else {
        return None;
    }

    let raw_name = if let Some(quoted) = tail.strip_prefix('"') {
        let mut name = String::new();
        let mut chars = quoted.chars();
        loop {
            match chars.next()? {
                '\\' => name.push(chars.next()?),
                '"' => break,
                c => name.push(c),
            }
        }
        name
    } else if tail.starts_with('{') {
        return None;
    } else {
        tail.trim().to_string()
    };
    if raw_name.is_empty() {
        return None;
    }
    Some(ListEntry { flags_upper, raw_name, delimiter })
}

/// Known names of sent folders (lower case, without a parent prefix).
const SENT_NAMES: &[&str] = &[
    "sent",
    "sent items",
    "sent messages",
    "sent mail",
    "odeslaná",
    "odeslané",
    "odeslaná pošta",
    "odeslane",
    "odeslana",
    "odeslana posta",
    "odeslané zprávy",
    "odeslane zpravy",
    "odesláno",
    "odeslano",
    "odeslaná pošta (sent)",
    "sent-mail",
    "outbox sent",
];

/// If a LIST line ends with a literal `{n}` (the name follows as `n` raw bytes),
/// return `n` and the line without the literal marker.
pub fn list_literal(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if !(trimmed.starts_with("* LIST ") || trimmed.starts_with("* XLIST ")) || !trimmed.ends_with('}') {
        return None;
    }
    let open = trimmed.rfind('{')?;
    let n = trimmed[open + 1..trimmed.len() - 1].trim_end_matches('+').parse::<usize>().ok()?;
    if n == 0 || n > 4096 {
        return None;
    }
    Some((n, trimmed[..open].trim_end().to_string()))
}

/// Role from SPECIAL-USE flags (RFC 6154), falling back to well-known names.
pub fn folder_role(entry: &ListEntry) -> Option<&'static str> {
    if entry.raw_name.eq_ignore_ascii_case("INBOX") {
        return Some(ROLE_INBOX);
    }
    if entry.flags_upper.contains("\\NOSELECT") || entry.flags_upper.contains("\\NONEXISTENT") {
        return None;
    }
    if entry.flags_upper.contains("\\SENT") {
        return Some(ROLE_SENT);
    }
    let decoded = decode_imap_utf7(&entry.raw_name).to_lowercase();
    let leaf = decoded.rsplit(['/', '.']).next().unwrap_or(&decoded).trim().to_string();
    if SENT_NAMES.contains(&leaf.as_str()) || SENT_NAMES.contains(&decoded.as_str()) {
        return Some(ROLE_SENT);
    }
    None
}

const TRASH_NAMES: &[&str] = &["trash", "deleted items", "deleted messages", "koš", "kos", "odstraněná pošta", "bin"];
const JUNK_NAMES: &[&str] =
    &["junk", "spam", "junk e-mail", "junk email", "nevyžádaná pošta", "nevyzadana posta", "bulk mail"];
const DRAFT_NAMES: &[&str] = &["drafts", "draft", "koncepty", "rozepsané"];

/// RFC 6154 special-use of a listed folder: from its flags, else from a
/// well-known name. `\Inbox` / `\Sent` follow [`folder_role`].
pub fn special_use(entry: &ListEntry) -> Option<&'static str> {
    match folder_role(entry) {
        Some(ROLE_INBOX) => return Some("\\Inbox"),
        Some(ROLE_SENT) => return Some("\\Sent"),
        _ => {}
    }
    if entry.flags_upper.contains("\\NOSELECT") || entry.flags_upper.contains("\\NONEXISTENT") {
        return None;
    }
    for (flag, value) in
        [("\\TRASH", "\\Trash"), ("\\JUNK", "\\Junk"), ("\\DRAFTS", "\\Drafts"), ("\\ARCHIVE", "\\Archive")]
    {
        if entry.flags_upper.contains(flag) {
            return Some(value);
        }
    }
    let decoded = decode_imap_utf7(&entry.raw_name).to_lowercase();
    let leaf = decoded.rsplit(['/', '.']).next().unwrap_or(&decoded).trim().to_string();
    let named = |names: &[&str]| names.contains(&leaf.as_str()) || names.contains(&decoded.as_str());
    if named(TRASH_NAMES) {
        Some("\\Trash")
    } else if named(JUNK_NAMES) {
        Some("\\Junk")
    } else if named(DRAFT_NAMES) {
        Some("\\Drafts")
    } else {
        None
    }
}

/// Encode a folder name as IMAP modified UTF-7 (RFC 3501 §5.1.3).
pub fn encode_imap_utf7(name: &str) -> String {
    use base64::Engine as _;
    let mut out = String::new();
    let mut pending: Vec<u16> = Vec::new();
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if pending.is_empty() {
            return;
        }
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        out.push('&');
        out.push_str(&STANDARD_NO_PAD.encode(bytes).replace('/', ","));
        out.push('-');
        pending.clear();
    };
    for c in name.chars() {
        if ('\u{20}'..='\u{7e}').contains(&c) {
            flush(&mut pending, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

/// Quote a mailbox name for SELECT/EXAMINE.
pub fn quote_mailbox(raw: &str) -> String {
    format!("\"{}\"", raw.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Locally known state of one folder for incremental sync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownFolder {
    pub uidvalidity: u32,
    pub uids: HashSet<u32>,
    /// Stored messages whose headers predate Content-Type / threading fields:
    /// fetched again, in batches, so filters and threads work for them too.
    pub refresh: Vec<u32>,
    /// POP3 accounts: UIDL → local number of every stored message.
    pub uidls: HashMap<String, u32>,
}

/// Parse `params.known[account_id][role] = {"uidvalidity": n, "uids": [...]}`.
pub fn parse_known(params: &serde_json::Value, account_id: &str) -> HashMap<String, KnownFolder> {
    let mut out = HashMap::new();
    let Some(per_role) = params.get("known").and_then(|k| k.get(account_id)).and_then(|v| v.as_object()) else {
        return out;
    };
    for (role, state) in per_role {
        let uidvalidity = state.get("uidvalidity").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let uids = state
            .get("uids")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|u| u.as_u64()).map(|u| u as u32).collect())
            .unwrap_or_default();
        let refresh = state
            .get("refresh")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|u| u.as_u64()).map(|u| u as u32).collect())
            .unwrap_or_default();
        let uidls = state
            .get("uidls")
            .and_then(|v| v.as_object())
            .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_u64()? as u32))).collect())
            .unwrap_or_default();
        out.insert(role.clone(), KnownFolder { uidvalidity, uids, refresh, uidls });
    }
    out
}

/// UIDs that still have to be fetched. If UIDVALIDITY changed, the local UIDs
/// refer to other messages, so everything is fetched again (§4.2).
pub fn missing_uids(server_uids: &[u32], server_uidvalidity: u32, known: Option<&KnownFolder>) -> Vec<u32> {
    let valid_known = known.filter(|k| k.uidvalidity == server_uidvalidity && server_uidvalidity != 0);
    let mut missing: Vec<u32> =
        server_uids.iter().copied().filter(|u| valid_known.is_none_or(|k| !k.uids.contains(u))).collect();
    missing.sort_unstable_by(|a, b| b.cmp(a));
    missing.dedup();
    missing
}

/// Parsed local message id `{account_id}:{INBOX|SENT}:{uid}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRef {
    pub account_id: Option<String>,
    pub role: &'static str,
    pub uid: u32,
    /// Remote mailbox named by the id (`ROLE_FOLDER` messages only).
    pub mailbox: Option<String>,
}

pub fn parse_message_ref(message_id: &str) -> MessageRef {
    let id = message_id.trim();
    let Some((rest, uid)) = id.rsplit_once(':') else {
        return MessageRef { account_id: None, role: ROLE_INBOX, uid: id.parse().unwrap_or(0), mailbox: None };
    };
    let uid = uid.parse().unwrap_or(0);
    match rest.rsplit_once(':') {
        Some((acct, "SENT")) => MessageRef { account_id: Some(acct.to_string()), role: ROLE_SENT, uid, mailbox: None },
        Some((acct, key)) if key.eq_ignore_ascii_case("INBOX") => {
            MessageRef { account_id: Some(acct.to_string()), role: ROLE_INBOX, uid, mailbox: None }
        }
        Some((acct, key)) => match decode_folder_key(key) {
            Some(mailbox) => {
                MessageRef { account_id: Some(acct.to_string()), role: ROLE_FOLDER, uid, mailbox: Some(mailbox) }
            }
            None => MessageRef { account_id: None, role: ROLE_INBOX, uid, mailbox: None },
        },
        _ => MessageRef { account_id: None, role: ROLE_INBOX, uid, mailbox: None },
    }
}

/// Remembered remote mailbox names per account and role (e.g. the real name of
/// the Sent folder), so that flag/delete/body operations hit the right folder.
#[derive(Default)]
pub struct FolderNames {
    names: std::sync::Mutex<HashMap<String, String>>,
    /// POP3 accounts: account id → local number → UIDL (from every sync).
    pop3: std::sync::Mutex<HashMap<String, HashMap<u32, String>>>,
}

impl FolderNames {
    /// Remember the UIDLs of a POP3 account's messages (replaces the old map).
    pub fn set_pop3_uidls(&self, account_id: &str, uidls: HashMap<u32, String>) {
        self.pop3.lock().unwrap().insert(account_id.to_string(), uidls);
    }

    pub fn add_pop3_uidl(&self, account_id: &str, uid: u32, uidl: &str) {
        self.pop3.lock().unwrap().entry(account_id.to_string()).or_default().insert(uid, uidl.to_string());
    }

    pub fn pop3_uidl(&self, account_id: &str, uid: u32) -> Option<String> {
        self.pop3.lock().unwrap().get(account_id).and_then(|m| m.get(&uid)).cloned()
    }

    pub fn set(&self, account_id: &str, role: &str, raw_name: &str) {
        self.names.lock().unwrap().insert(format!("{account_id}|{role}"), raw_name.to_string());
    }

    /// Remote mailbox for a role. INBOX is always "INBOX"; other roles must
    /// have been discovered, otherwise `None` (never guess another folder).
    /// Remote mailbox of a message: named by its id, else by its role.
    pub fn mailbox_for(&self, account_id: &str, msg_ref: &MessageRef) -> Option<String> {
        msg_ref.mailbox.clone().or_else(|| self.mailbox(account_id, msg_ref.role))
    }

    pub fn mailbox(&self, account_id: &str, role: &str) -> Option<String> {
        if role == ROLE_INBOX {
            return Some("INBOX".to_string());
        }
        self.names.lock().unwrap().get(&format!("{account_id}|{role}")).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_keeps_the_delimiter_and_selectability() {
        let e = parse_list_line("* LIST (\\HasChildren \\Noselect) \"/\" \"Projekty\"").unwrap();
        assert_eq!(e.delimiter, Some('/'));
        assert!(!e.selectable());
        let e = parse_list_line("* LIST () \".\" INBOX.Archiv.2026").unwrap();
        assert_eq!(e.delimiter, Some('.'));
        assert!(e.selectable());
        assert_eq!(parse_list_line("* LIST () \"\\\\\" \"A\\\\B\"").unwrap().delimiter, Some('\\'));
        assert_eq!(parse_list_line("* LIST () NIL Flat").unwrap().delimiter, None);
        assert_eq!(parent_name("INBOX.Archiv.2026", Some(".")), Some("INBOX.Archiv"));
        assert_eq!(parent_name("Projekty/EasyMail", Some("/")), Some("Projekty"));
        assert_eq!(parent_name("Projekty", Some("/")), None);
        assert_eq!(parent_name("a/b", None), None, "no delimiter: flat");
        assert_eq!(parent_name("/x", Some("/")), None);
    }

    #[test]
    fn folder_message_ids_round_trip_any_mailbox_name() {
        for name in ["Ko&AWE-", "INBOX.Trash", "a:b c", "[Gmail]/Spam"] {
            let id = message_id("acc:jan@x.cz", ROLE_FOLDER, name, 42);
            let r = parse_message_ref(&id);
            assert_eq!(
                (r.account_id.as_deref(), r.role, r.uid, r.mailbox.as_deref()),
                (Some("acc:jan@x.cz"), ROLE_FOLDER, 42, Some(name))
            );
        }
        assert_eq!(message_id("acc:j@x.cz", ROLE_SENT, "Sent", 3), "acc:j@x.cz:SENT:3");
        let inbox = parse_message_ref("acc:j@x.cz:INBOX:3");
        assert_eq!((inbox.role, inbox.mailbox), (ROLE_INBOX, None));
        assert_eq!(parse_message_ref("acc:j@x.cz:Mzz:3").account_id, None, "invalid key is not trusted");
    }

    #[test]
    fn modified_utf7_round_trip_and_special_use_names() {
        for name in ["Koš", "Odeslaná pošta", "Tom & Jerry", "Projekty/2026", "Žluťoučký kůň"] {
            assert_eq!(decode_imap_utf7(&encode_imap_utf7(name)), name);
        }
        assert_eq!(encode_imap_utf7("Koš"), "Ko&AWE-");
        assert_eq!(encode_imap_utf7("Tom & Jerry"), "Tom &- Jerry");
        let su = |line: &str| special_use(&parse_list_line(line).unwrap());
        assert_eq!(su("* LIST (\\Trash) \"/\" \"[Gmail]/Bin\""), Some("\\Trash"));
        assert_eq!(su("* LIST () \"/\" \"Ko&AWE-\""), Some("\\Trash"));
        assert_eq!(su("* LIST () \".\" \"INBOX.Trash\""), Some("\\Trash"));
        assert_eq!(su("* LIST () \"/\" \"Spam\""), Some("\\Junk"));
        assert_eq!(su("* LIST () \"/\" INBOX"), Some("\\Inbox"));
        assert_eq!(su("* LIST () \"/\" \"Archiv\""), None);
        assert_eq!(su("* LIST (\\Noselect) \"/\" \"Trash\""), None);
    }

    #[test]
    fn modified_utf7_names_are_decoded() {
        assert_eq!(decode_imap_utf7("Odeslan&AOE-"), "Odeslaná");
        assert_eq!(decode_imap_utf7("Ko&AWE-"), "Koš");
        assert_eq!(decode_imap_utf7("Tom &- Jerry"), "Tom & Jerry");
        assert_eq!(decode_imap_utf7("INBOX"), "INBOX");
        assert_eq!(decode_imap_utf7("broken&AOE"), "broken&AOE", "malformed stays unchanged");
    }

    #[test]
    fn list_lines_with_quotes_spaces_and_atoms() {
        let e = parse_list_line("* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Items\"\r\n").unwrap();
        assert_eq!(e.raw_name, "Sent Items");
        assert!(e.flags_upper.contains("\\SENT"));
        let e = parse_list_line("* LIST () \".\" INBOX.Sent\r\n").unwrap();
        assert_eq!(e.raw_name, "INBOX.Sent");
        let e = parse_list_line("* LIST (\\Noselect) NIL \"[Gmail]\"").unwrap();
        assert_eq!(e.raw_name, "[Gmail]");
        let e = parse_list_line(r#"* LIST () "/" "a \"q\" b""#).unwrap();
        assert_eq!(e.raw_name, "a \"q\" b");
        assert!(parse_list_line("* LIST () \"/\" {5}").is_none());
        let (n, prefix) = list_literal("* LIST (\\Sent) \"/\" {12}\r\n").unwrap();
        assert_eq!(n, 12);
        let e = parse_list_line(&format!("{prefix} {}", quote_mailbox("Sent Items 2"))).unwrap();
        assert_eq!(e.raw_name, "Sent Items 2");
        assert!(list_literal("* LIST () \"/\" INBOX").is_none());
        assert!(parse_list_line("A02 OK done").is_none());
    }

    #[test]
    fn roles_from_special_use_and_names() {
        let role = |line: &str| folder_role(&parse_list_line(line).unwrap());
        assert_eq!(role("* LIST () \"/\" INBOX"), Some(ROLE_INBOX));
        assert_eq!(role("* LIST (\\Sent) \"/\" \"[Gmail]/Sent Mail\""), Some(ROLE_SENT));
        assert_eq!(role("* LIST () \"/\" \"Odeslan&AOE-\""), Some(ROLE_SENT));
        assert_eq!(role("* LIST () \".\" \"INBOX.Sent\""), Some(ROLE_SENT));
        assert_eq!(role("* LIST () \"/\" \"Sent Items\""), Some(ROLE_SENT));
        assert_eq!(role("* LIST () \"/\" \"Archiv\""), None);
        assert_eq!(role("* LIST (\\Noselect \\Sent) \"/\" \"x\""), None);
    }

    #[test]
    fn missing_uids_respect_uidvalidity() {
        let known = KnownFolder {
            uidvalidity: 7,
            uids: [1, 2, 3].into_iter().collect(),
            refresh: vec![],
            ..Default::default()
        };
        assert_eq!(missing_uids(&[1, 2, 3, 4, 5], 7, Some(&known)), vec![5, 4]);
        assert_eq!(missing_uids(&[1, 2], 8, Some(&known)), vec![2, 1], "UIDVALIDITY changed");
        assert_eq!(missing_uids(&[3, 1], 7, None), vec![3, 1]);
    }

    #[test]
    fn known_state_is_per_account_and_role() {
        let params = serde_json::json!({"known": {
            "acc:a@x.cz": {"inbox": {"uidvalidity": 5, "uids": [1, 2]}, "sent": {"uidvalidity": 9, "uids": [7]}},
            "acc:b@x.cz": {"inbox": {"uidvalidity": 1, "uids": [99]}},
        }});
        let a = parse_known(&params, "acc:a@x.cz");
        assert_eq!(a["inbox"].uids.len(), 2);
        assert_eq!(a["sent"].uidvalidity, 9);
        assert!(!a["inbox"].uids.contains(&99), "other accounts never leak in");
        assert!(parse_known(&params, "acc:none").is_empty());
    }

    #[test]
    fn message_refs_identify_account_and_folder() {
        assert_eq!(
            parse_message_ref("acc:jan@seznam.cz:SENT:42"),
            MessageRef { account_id: Some("acc:jan@seznam.cz".into()), role: ROLE_SENT, uid: 42, mailbox: None }
        );
        assert_eq!(
            parse_message_ref("acc:jan@seznam.cz:INBOX:7"),
            MessageRef { account_id: Some("acc:jan@seznam.cz".into()), role: ROLE_INBOX, uid: 7, mailbox: None }
        );
        assert_eq!(parse_message_ref("15"), MessageRef { account_id: None, role: ROLE_INBOX, uid: 15, mailbox: None });
    }

    #[test]
    fn unknown_sent_mailbox_is_never_guessed() {
        let names = FolderNames::default();
        assert_eq!(names.mailbox("acc:a", ROLE_INBOX).as_deref(), Some("INBOX"));
        assert_eq!(names.mailbox("acc:a", ROLE_SENT), None);
        names.set("acc:a", ROLE_SENT, "Odeslan&AOE-");
        assert_eq!(names.mailbox("acc:a", ROLE_SENT).as_deref(), Some("Odeslan&AOE-"));
        assert_eq!(names.mailbox("acc:b", ROLE_SENT), None);
    }
}
