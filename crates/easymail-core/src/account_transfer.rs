//! Export and import of account settings (ADR 0012).
//!
//! * The file holds only non-secret settings: name, address, provider, sign-in
//!   method, servers, ports, transport security and login name. Passwords and
//!   OAuth tokens never leave the OS credential store (§5.2, §8); after an
//!   import the user enters the password again or signs in in the browser.
//! * The import follows §15: the file is analysed first and compared with the
//!   existing accounts; a malformed entry is reported and skipped, it never
//!   aborts the whole import; nothing is overwritten without confirmation (the
//!   UI decides which entries to apply).
//! * Size and count limits protect against oversized or hostile files. A file
//!   that carries a password or token anyway (not written by EasyMail) is
//!   accepted, but the secret is ignored and the entry says so.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CoreError, CoreResult, ErrorCode};

/// `format` field of the file.
pub const FORMAT: &str = "easymail-accounts";
/// Current file version. A newer version is refused (written by a newer EasyMail).
pub const VERSION: u64 = 1;
/// Largest file read for import.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Most accounts in one file.
pub const MAX_ACCOUNTS: usize = 500;

const PROVIDERS: &[&str] = &["seznam", "centrum", "atlas", "volny", "google", "microsoft", "custom"];
const SECURITIES: &[&str] = &["ssl_tls", "starttls", "plaintext"];
/// Key fragments that mark a secret; such fields are never read.
const SECRET_KEY_PARTS: &[&str] = &["password", "passwd", "secret", "token", "credential"];

/// The non-secret settings of one account, as written to the file and as
/// handed to `account.create` / `account.update` (same field names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferAccount {
    pub display_name: String,
    pub email_address: String,
    pub provider: String,
    pub auth_method: String,
    pub incoming_protocol: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: String,
    pub username: String,
}

impl TransferAccount {
    /// Build from a stored account (the JSON `imap_config` / `smtp_config` of the database).
    pub fn from_stored(
        display_name: &str,
        email_address: &str,
        provider: &str,
        auth_method: &str,
        imap_config: &Value,
        smtp_config: &Value,
    ) -> Self {
        let text =
            |cfg: &Value, k: &str, default: &str| cfg.get(k).and_then(Value::as_str).unwrap_or(default).to_string();
        let port = |cfg: &Value, default: u16| {
            cfg.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(default)
        };
        let protocol = crate::clean_protocol(&text(imap_config, "protocol", "imap")).to_string();
        Self {
            display_name: display_name.to_string(),
            email_address: email_address.to_string(),
            provider: provider.to_string(),
            auth_method: if auth_method == "oauth2" { "oauth2" } else { "password" }.to_string(),
            imap_port: port(imap_config, if protocol == "pop3" { 995 } else { 993 }),
            incoming_protocol: protocol,
            imap_host: text(imap_config, "host", ""),
            imap_tls: text(imap_config, "tls", "ssl_tls"),
            smtp_host: text(smtp_config, "host", ""),
            smtp_port: port(smtp_config, 465),
            smtp_tls: text(smtp_config, "tls", "ssl_tls"),
            username: text(imap_config, "username", ""),
        }
    }

    /// Whether incoming or outgoing mail goes without encryption (ADR 0011).
    pub fn is_plaintext(&self) -> bool {
        self.imap_tls == "plaintext" || self.smtp_tls == "plaintext"
    }

    fn key(&self) -> String {
        self.email_address.trim().to_ascii_lowercase()
    }
}

/// Write the export file (pretty JSON, UTF-8). `created_at` is RFC 3339.
pub fn write_export(accounts: &[TransferAccount], created_at: &str, application: &str) -> String {
    let file = serde_json::json!({
        "format": FORMAT,
        "version": VERSION,
        "created_at": created_at,
        "application": application,
        "note": "Nastavení účtů EasyMailu. Neobsahuje hesla ani přihlašovací tokeny.",
        "accounts": accounts,
    });
    let mut text = serde_json::to_string_pretty(&file).unwrap_or_default();
    text.push('\n');
    text
}

/// One entry of the file after validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEntry {
    /// Position in the file, from 1.
    pub index: usize,
    /// The account, or the reason (message key) why the entry is invalid.
    pub account: Result<TransferAccount, &'static str>,
    /// The entry carried a password or token, which was ignored.
    pub ignored_secret: bool,
    /// Address as written in the file (for the summary of an invalid entry).
    pub label: String,
}

/// Parse and validate an export file. Errors concern the whole file (not
/// JSON, another format, a newer version, too large); problems of single
/// entries are returned per entry.
pub fn parse_export(bytes: &[u8]) -> CoreResult<Vec<ParsedEntry>> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "account_import.too_large"));
    }
    let root: Value = serde_json::from_slice(bytes)
        .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "account_import.not_json"))?;
    let wrong_format = || CoreError::new_code(ErrorCode::InternalError, "account_import.wrong_format");
    if root.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(wrong_format());
    }
    let version = root.get("version").and_then(Value::as_u64).ok_or_else(wrong_format)?;
    if version > VERSION {
        return Err(CoreError::new_code(ErrorCode::MigrationFailed, "account_import.newer_version"));
    }
    if version == 0 {
        return Err(wrong_format());
    }
    let entries = root.get("accounts").and_then(Value::as_array).ok_or_else(wrong_format)?;
    if entries.len() > MAX_ACCOUNTS {
        return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "account_import.too_many"));
    }
    Ok(entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let label = entry.get("email_address").and_then(Value::as_str).unwrap_or("").chars().take(254).collect();
            ParsedEntry { index: i + 1, account: parse_entry(entry), ignored_secret: carries_secret(entry), label }
        })
        .collect())
}

fn carries_secret(entry: &Value) -> bool {
    entry.as_object().is_some_and(|obj| {
        obj.iter().any(|(k, v)| {
            let k = k.to_ascii_lowercase();
            SECRET_KEY_PARTS.iter().any(|p| k.contains(p)) && !v.is_null() && v != &Value::String(String::new())
        })
    })
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn valid_email(email: &str) -> bool {
    let len = email.chars().count();
    if !(3..=254).contains(&len) || has_control(email) || email.chars().any(char::is_whitespace) {
        return false;
    }
    match email.split_once('@') {
        Some((local, domain)) => !local.is_empty() && !domain.is_empty() && !domain.contains('@'),
        None => false,
    }
}

/// Host name (RFC 1123 labels) or IPv4 / bracket-free IPv6 literal.
fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    })
}

fn parse_entry(entry: &Value) -> Result<TransferAccount, &'static str> {
    let obj = entry.as_object().ok_or("account_import.entry_not_object")?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).map(str::trim);
    let port = |k: &str| -> Result<u16, &'static str> {
        obj.get(k)
            .and_then(Value::as_u64)
            .filter(|p| (1..=65535).contains(p))
            .map(|p| p as u16)
            .ok_or("account_import.invalid_port")
    };
    let security = |k: &str| -> Result<String, &'static str> {
        let v = text(k).unwrap_or("").to_ascii_lowercase();
        if SECURITIES.contains(&v.as_str()) { Ok(v) } else { Err("account_import.invalid_security") }
    };

    let email = text("email_address").unwrap_or("");
    if !valid_email(email) {
        return Err("account_import.invalid_email");
    }
    let display_name = text("display_name").filter(|n| !n.is_empty()).unwrap_or(email);
    if display_name.chars().count() > 200 || has_control(display_name) {
        return Err("account_import.invalid_name");
    }
    let provider = text("provider").unwrap_or("custom").to_ascii_lowercase();
    if !PROVIDERS.contains(&provider.as_str()) {
        return Err("account_import.invalid_provider");
    }
    let auth_method = match text("auth_method").unwrap_or("password") {
        "password" => "password",
        "oauth2" => "oauth2",
        _ => return Err("account_import.invalid_auth_method"),
    };
    let incoming_protocol = match text("incoming_protocol").unwrap_or("imap").to_ascii_lowercase().as_str() {
        "imap" => "imap",
        "pop3" => "pop3",
        _ => return Err("account_import.invalid_protocol"),
    };
    let imap_host = text("imap_host").unwrap_or("");
    let smtp_host = text("smtp_host").unwrap_or("");
    if !valid_host(imap_host) || !valid_host(smtp_host) {
        return Err("account_import.invalid_host");
    }
    let imap_port = port("imap_port")?;
    let smtp_port = port("smtp_port")?;
    let imap_tls = security("imap_tls")?;
    let smtp_tls = security("smtp_tls")?;
    let raw_username = text("username").unwrap_or("");
    let username = crate::clean_username(raw_username);
    if username.is_empty() && !raw_username.is_empty() {
        return Err("account_import.invalid_username");
    }

    if auth_method == "oauth2" {
        // OAuth exists only for Gmail and Microsoft 365, over IMAP and TLS (§8, ADR 0011).
        if provider != "google" && provider != "microsoft" {
            return Err("account_import.oauth_provider");
        }
        if incoming_protocol == "pop3" {
            return Err("pop3.oauth_unsupported");
        }
        if imap_tls == "plaintext" || smtp_tls == "plaintext" {
            return Err("account.plaintext_oauth_refused");
        }
    }

    Ok(TransferAccount {
        display_name: display_name.to_string(),
        email_address: email.to_string(),
        provider,
        auth_method: auth_method.to_string(),
        incoming_protocol: incoming_protocol.to_string(),
        imap_host: imap_host.to_string(),
        imap_port,
        imap_tls,
        smtp_host: smtp_host.to_string(),
        smtp_port,
        smtp_tls,
        username: if auth_method == "oauth2" { String::new() } else { username },
    })
}

/// How an entry relates to the existing accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    /// No account with this address yet.
    New,
    /// Same address, same settings: nothing to do.
    Unchanged,
    /// Same address, other settings: changed only after confirmation.
    Changed,
    /// Same address, but another sign-in method or provider: cannot be
    /// changed in place (the account has to be removed first).
    Conflict,
    /// The address appears earlier in the same file.
    Duplicate,
    /// The entry is not valid (see `reason`).
    Invalid,
}

/// One row of the import preview.
#[derive(Debug, Clone, Serialize)]
pub struct ImportEntry {
    pub index: usize,
    pub status: ImportStatus,
    pub label: String,
    pub account: Option<TransferAccount>,
    /// Message key for `Invalid`, `Conflict` and `Duplicate`.
    pub reason: Option<&'static str>,
    /// Fields that differ from the existing account (`Changed`).
    pub changes: Vec<&'static str>,
    pub existing_id: Option<String>,
    pub plaintext: bool,
    pub ignored_secret: bool,
}

/// Summary of an import preview.
#[derive(Debug, Clone, Serialize)]
pub struct ImportAnalysis {
    pub entries: Vec<ImportEntry>,
    pub new: usize,
    pub unchanged: usize,
    pub changed: usize,
    pub conflict: usize,
    pub duplicate: usize,
    pub invalid: usize,
    pub ignored_secrets: usize,
}

/// Fields compared for `Changed`. OAuth accounts keep the provider's servers
/// (`account.update` does not change them), so only the name counts there.
fn changed_fields(existing: &TransferAccount, new: &TransferAccount) -> Vec<&'static str> {
    let mut out = Vec::new();
    if existing.display_name != new.display_name {
        out.push("display_name");
    }
    if new.auth_method == "oauth2" {
        return out;
    }
    let pairs: [(&'static str, bool); 8] = [
        ("incoming_protocol", existing.incoming_protocol != new.incoming_protocol),
        ("imap_host", !existing.imap_host.eq_ignore_ascii_case(&new.imap_host)),
        ("imap_port", existing.imap_port != new.imap_port),
        ("imap_tls", existing.imap_tls != new.imap_tls),
        ("smtp_host", !existing.smtp_host.eq_ignore_ascii_case(&new.smtp_host)),
        ("smtp_port", existing.smtp_port != new.smtp_port),
        ("smtp_tls", existing.smtp_tls != new.smtp_tls),
        ("username", existing.username != new.username),
    ];
    out.extend(pairs.into_iter().filter(|(_, differs)| *differs).map(|(k, _)| k));
    out
}

/// Compare the parsed file with the existing accounts `(id, settings)`.
pub fn analyze_import(parsed: Vec<ParsedEntry>, existing: &[(String, TransferAccount)]) -> ImportAnalysis {
    let mut seen = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(parsed.len());
    for p in parsed {
        let mut row = ImportEntry {
            index: p.index,
            status: ImportStatus::Invalid,
            label: p.label,
            account: None,
            reason: None,
            changes: Vec::new(),
            existing_id: None,
            plaintext: false,
            ignored_secret: p.ignored_secret,
        };
        match p.account {
            Err(reason) => row.reason = Some(reason),
            Ok(acct) => {
                row.label = acct.email_address.clone();
                row.plaintext = acct.is_plaintext();
                let key = acct.key();
                if !seen.insert(key.clone()) {
                    row.status = ImportStatus::Duplicate;
                    row.reason = Some("account_import.duplicate_in_file");
                } else if let Some((id, current)) = existing.iter().find(|(_, a)| a.key() == key) {
                    row.existing_id = Some(id.clone());
                    if current.auth_method != acct.auth_method || current.provider != acct.provider {
                        row.status = ImportStatus::Conflict;
                        row.reason = Some("account_import.auth_method_differs");
                    } else {
                        row.changes = changed_fields(current, &acct);
                        row.status =
                            if row.changes.is_empty() { ImportStatus::Unchanged } else { ImportStatus::Changed };
                    }
                } else {
                    row.status = ImportStatus::New;
                }
                row.account = Some(acct);
            }
        }
        entries.push(row);
    }
    let count = |s: ImportStatus| entries.iter().filter(|e| e.status == s).count();
    ImportAnalysis {
        new: count(ImportStatus::New),
        unchanged: count(ImportStatus::Unchanged),
        changed: count(ImportStatus::Changed),
        conflict: count(ImportStatus::Conflict),
        duplicate: count(ImportStatus::Duplicate),
        invalid: count(ImportStatus::Invalid),
        ignored_secrets: entries.iter().filter(|e| e.ignored_secret).count(),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(email: &str) -> TransferAccount {
        TransferAccount {
            display_name: "Jan Novák".into(),
            email_address: email.into(),
            provider: "custom".into(),
            auth_method: "password".into(),
            incoming_protocol: "imap".into(),
            imap_host: "imap.example.test".into(),
            imap_port: 993,
            imap_tls: "ssl_tls".into(),
            smtp_host: "smtp.example.test".into(),
            smtp_port: 465,
            smtp_tls: "ssl_tls".into(),
            username: "jan".into(),
        }
    }

    fn file_with(accounts: Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "format": FORMAT, "version": 1, "accounts": accounts })).unwrap()
    }

    fn only_account(bytes: &[u8]) -> Result<TransferAccount, &'static str> {
        let mut parsed = parse_export(bytes).unwrap();
        assert_eq!(parsed.len(), 1);
        parsed.remove(0).account
    }

    #[test]
    fn export_roundtrips_and_has_no_secret_fields() {
        let mut pop = acct("eva@example.test");
        pop.incoming_protocol = "pop3".into();
        pop.imap_port = 995;
        let text = write_export(&[acct("jan@example.test"), pop.clone()], "2026-11-28T10:00:00Z", "EasyMail 1.0");
        let root: Value = serde_json::from_str(&text).unwrap();
        for entry in root["accounts"].as_array().unwrap() {
            assert!(!carries_secret(entry), "no secret field in the export");
            assert_eq!(entry.as_object().unwrap().len(), 12, "only the documented fields");
        }
        let parsed = parse_export(text.as_bytes()).unwrap();
        assert_eq!(parsed[0].account, Ok(acct("jan@example.test")));
        assert_eq!(parsed[1].account, Ok(pop));
        assert!(parsed.iter().all(|p| !p.ignored_secret));
    }

    #[test]
    fn whole_file_errors() {
        let key = |b: &[u8]| parse_export(b).unwrap_err().message_key;
        assert_eq!(key(b"not json"), "account_import.not_json");
        assert_eq!(key(br#"{"format":"other","version":1,"accounts":[]}"#), "account_import.wrong_format");
        assert_eq!(key(br#"{"format":"easymail-accounts","accounts":[]}"#), "account_import.wrong_format");
        assert_eq!(key(br#"{"format":"easymail-accounts","version":1}"#), "account_import.wrong_format");
        assert_eq!(key(br#"{"format":"easymail-accounts","version":2,"accounts":[]}"#), "account_import.newer_version");
        let big = vec![b' '; MAX_FILE_BYTES as usize + 1];
        assert_eq!(key(&big), "account_import.too_large");
        let many: Vec<Value> = (0..=MAX_ACCOUNTS).map(|_| serde_json::json!({})).collect();
        assert_eq!(key(&file_with(Value::Array(many))), "account_import.too_many");
    }

    #[test]
    fn invalid_entries_are_reported_not_fatal() {
        let good = serde_json::to_value(acct("jan@example.test")).unwrap();
        let mut cases: Vec<(Value, &str)> = Vec::new();
        let with = |k: &str, v: Value| {
            let mut e = good.clone();
            e[k] = v;
            e
        };
        cases.push((serde_json::json!("text"), "account_import.entry_not_object"));
        cases.push((with("email_address", "bez-zavinace".into()), "account_import.invalid_email"));
        cases.push((with("email_address", "a b@example.test".into()), "account_import.invalid_email"));
        cases.push((with("imap_host", "imap example".into()), "account_import.invalid_host"));
        cases.push((with("smtp_host", "".into()), "account_import.invalid_host"));
        cases.push((with("imap_host", "-bad.example".into()), "account_import.invalid_host"));
        cases.push((with("imap_port", 0.into()), "account_import.invalid_port"));
        cases.push((with("smtp_port", 70000.into()), "account_import.invalid_port"));
        cases.push((with("imap_tls", "none".into()), "account_import.invalid_security"));
        cases.push((with("provider", "yahoo".into()), "account_import.invalid_provider"));
        cases.push((with("auth_method", "kerberos".into()), "account_import.invalid_auth_method"));
        cases.push((with("incoming_protocol", "jmap".into()), "account_import.invalid_protocol"));
        cases.push((with("display_name", "a\u{7}b".into()), "account_import.invalid_name"));
        cases.push((with("username", "x\ny".into()), "account_import.invalid_username"));
        cases.push((with("auth_method", "oauth2".into()), "account_import.oauth_provider"));
        let mut oauth_pop = with("auth_method", "oauth2".into());
        oauth_pop["provider"] = "google".into();
        oauth_pop["incoming_protocol"] = "pop3".into();
        cases.push((oauth_pop, "pop3.oauth_unsupported"));
        let mut oauth_plain = with("auth_method", "oauth2".into());
        oauth_plain["provider"] = "microsoft".into();
        oauth_plain["smtp_tls"] = "plaintext".into();
        cases.push((oauth_plain, "account.plaintext_oauth_refused"));

        let mut all: Vec<Value> = cases.iter().map(|(v, _)| v.clone()).collect();
        all.push(good.clone());
        let parsed = parse_export(&file_with(Value::Array(all))).unwrap();
        for ((_, want), got) in cases.iter().zip(&parsed) {
            assert_eq!(got.account.as_ref().err(), Some(want), "entry {}", got.index);
        }
        assert_eq!(parsed.last().unwrap().account, Ok(acct("jan@example.test")), "valid entry still imported");
    }

    #[test]
    fn czech_password_presets_are_known_providers() {
        for p in ["seznam", "centrum", "atlas", "volny"] {
            let mut e = serde_json::to_value(acct("jan@example.test")).unwrap();
            e["provider"] = p.into();
            let a = only_account(&file_with(Value::Array(vec![e]))).unwrap();
            assert_eq!((a.provider.as_str(), a.auth_method.as_str()), (p, "password"));
        }
    }

    #[test]
    fn defaults_and_normalisation() {
        let mut e = serde_json::to_value(acct("Jan@Example.test")).unwrap();
        let obj = e.as_object_mut().unwrap();
        for k in ["display_name", "provider", "auth_method", "incoming_protocol", "username"] {
            obj.remove(k);
        }
        obj.insert("imap_tls".into(), "STARTTLS".into());
        obj.insert("future_field".into(), 42.into());
        let a = only_account(&file_with(Value::Array(vec![e]))).unwrap();
        assert_eq!(a.display_name, "Jan@Example.test");
        assert_eq!((a.provider.as_str(), a.auth_method.as_str()), ("custom", "password"));
        assert_eq!(a.incoming_protocol, "imap");
        assert_eq!(a.imap_tls, "starttls");
        assert_eq!(a.username, "");
        // IP literals are valid hosts.
        let mut ip = serde_json::to_value(acct("x@example.test")).unwrap();
        ip["imap_host"] = "192.168.1.10".into();
        ip["smtp_host"] = "::1".into();
        assert!(only_account(&file_with(Value::Array(vec![ip]))).is_ok());
    }

    #[test]
    fn secrets_in_the_file_are_ignored_and_flagged() {
        let mut e = serde_json::to_value(acct("jan@example.test")).unwrap();
        e["password"] = "tajne-heslo".into();
        e["oauth_refresh_token"] = "1//abc".into();
        let parsed = parse_export(&file_with(Value::Array(vec![e]))).unwrap();
        assert!(parsed[0].ignored_secret);
        let a = parsed[0].account.clone().unwrap();
        let text = serde_json::to_string(&a).unwrap();
        assert!(!text.contains("tajne-heslo") && !text.contains("1//abc"));
        // An empty password field is not a secret.
        let mut empty = serde_json::to_value(acct("jan@example.test")).unwrap();
        empty["password"] = "".into();
        assert!(!parse_export(&file_with(Value::Array(vec![empty]))).unwrap()[0].ignored_secret);
    }

    #[test]
    fn oauth_account_drops_username_and_is_valid_for_google() {
        let mut e = serde_json::to_value(acct("jan@gmail.com")).unwrap();
        e["auth_method"] = "oauth2".into();
        e["provider"] = "google".into();
        let a = only_account(&file_with(Value::Array(vec![e]))).unwrap();
        assert_eq!(a.auth_method, "oauth2");
        assert_eq!(a.username, "");
    }

    #[test]
    fn gmail_with_app_password_is_valid() {
        // Owner decision 2026-12-14 (ADR 0017): Gmail may also use a password.
        let mut e = serde_json::to_value(acct("jan@gmail.com")).unwrap();
        e["provider"] = "google".into();
        e["auth_method"] = "password".into();
        e["imap_host"] = "imap.gmail.com".into();
        e["smtp_host"] = "smtp.gmail.com".into();
        let a = only_account(&file_with(Value::Array(vec![e]))).unwrap();
        assert_eq!((a.provider.as_str(), a.auth_method.as_str()), ("google", "password"));
    }

    #[test]
    fn analysis_classifies_against_existing_accounts() {
        let existing = vec![
            ("id-same".to_string(), acct("same@example.test")),
            ("id-changed".to_string(), acct("changed@example.test")),
            ("id-oauth".to_string(), {
                let mut a = acct("oauth@example.test");
                a.auth_method = "oauth2".into();
                a.provider = "google".into();
                a
            }),
        ];
        let mut changed = acct("CHANGED@example.test");
        changed.imap_port = 143;
        changed.imap_tls = "starttls".into();
        let mut plain = acct("plain@example.test");
        plain.smtp_tls = "plaintext".into();
        let file = write_export(
            &[
                acct("new@example.test"),
                acct("same@example.test"),
                changed,
                acct("oauth@example.test"),
                acct("new@example.test"),
                plain,
            ],
            "now",
            "test",
        );
        let mut raw: Value = serde_json::from_str(&file).unwrap();
        raw["accounts"].as_array_mut().unwrap().push(serde_json::json!({ "email_address": "broken" }));
        let analysis = analyze_import(parse_export(&serde_json::to_vec(&raw).unwrap()).unwrap(), &existing);

        let status: Vec<ImportStatus> = analysis.entries.iter().map(|e| e.status).collect();
        use ImportStatus::*;
        assert_eq!(status, vec![New, Unchanged, Changed, Conflict, Duplicate, New, Invalid]);
        assert_eq!(analysis.entries[2].changes, vec!["imap_port", "imap_tls"]);
        assert_eq!(analysis.entries[2].existing_id.as_deref(), Some("id-changed"));
        assert_eq!(analysis.entries[3].reason, Some("account_import.auth_method_differs"));
        assert!(analysis.entries[5].plaintext && !analysis.entries[0].plaintext);
        assert_eq!(analysis.entries[6].reason, Some("account_import.invalid_email"));
        assert_eq!(analysis.entries[6].label, "broken");
        assert_eq!(
            (
                analysis.new,
                analysis.unchanged,
                analysis.changed,
                analysis.conflict,
                analysis.duplicate,
                analysis.invalid
            ),
            (2, 1, 1, 1, 1, 1)
        );
    }

    #[test]
    fn oauth_existing_account_compares_only_the_name() {
        let mut stored = acct("o@gmail.com");
        stored.auth_method = "oauth2".into();
        stored.provider = "google".into();
        stored.username = String::new();
        let mut incoming = stored.clone();
        incoming.imap_host = "imap.gmail.com".into();
        let analysis = analyze_import(
            parse_export(write_export(&[incoming], "now", "t").as_bytes()).unwrap(),
            &[("id".into(), stored)],
        );
        assert_eq!(analysis.entries[0].status, ImportStatus::Unchanged);
    }

    #[test]
    fn from_stored_reads_database_configs() {
        let imap = serde_json::json!({ "host": "pop.example.test", "port": 995, "tls": "ssl_tls",
                                       "username": "jan", "protocol": "pop3" });
        let smtp = serde_json::json!({ "host": "smtp.example.test", "port": 587, "tls": "starttls" });
        let a = TransferAccount::from_stored("Jan", "jan@example.test", "custom", "password", &imap, &smtp);
        assert_eq!(a.incoming_protocol, "pop3");
        assert_eq!((a.imap_host.as_str(), a.imap_port), ("pop.example.test", 995));
        assert_eq!((a.smtp_port, a.smtp_tls.as_str()), (587, "starttls"));
        assert_eq!(a.username, "jan");
        // What the database holds is always importable again.
        let text = write_export(std::slice::from_ref(&a), "now", "t");
        assert_eq!(parse_export(text.as_bytes()).unwrap()[0].account, Ok(a));
    }
}
