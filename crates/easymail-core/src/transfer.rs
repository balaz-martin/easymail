//! Import and export of messages (MBOX) and contacts (vCard) — specification §15.
//!
//! * Files are analysed first; the UI shows a summary before anything changes.
//! * A malformed item never aborts a whole import; it is counted and skipped.
//! * Size limits protect against oversized files and messages (§9.1).
//! * MBOX variants are explicit: `mboxrd` (escapes every `>*From ` line) and
//!   `mboxo` (escapes only `From `). Export always writes mboxrd.

use crate::mime::clean_header_value;
use crate::{CoreError, CoreResult, ErrorCode};

/// Largest MBOX file read for import.
pub const MAX_MBOX_BYTES: u64 = 512 * 1024 * 1024;
/// Largest single message taken from an MBOX file.
pub const MAX_MBOX_MESSAGE_BYTES: usize = 50 * 1024 * 1024;
/// Largest vCard file.
pub const MAX_VCF_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MboxVariant {
    Mboxrd,
    Mboxo,
}

impl MboxVariant {
    pub fn parse(name: &str) -> CoreResult<Self> {
        match name.to_ascii_lowercase().as_str() {
            "mboxrd" => Ok(Self::Mboxrd),
            "mboxo" => Ok(Self::Mboxo),
            _ => Err(CoreError::new_code(ErrorCode::InternalError, "mbox.unknown_variant")),
        }
    }
}

/// Result of splitting an MBOX file.
#[derive(Debug, Default)]
pub struct MboxAnalysis {
    /// Messages that look like RFC 5322 messages (with `From ` lines removed and unescaped).
    pub messages: Vec<Vec<u8>>,
    /// Entries without a header block, or over the size limit.
    pub malformed: usize,
    pub oversized: usize,
    pub total_bytes: u64,
}

fn is_separator(line: &[u8]) -> bool {
    line.starts_with(b"From ")
}

fn unescape(line: &[u8], variant: MboxVariant) -> &[u8] {
    match variant {
        MboxVariant::Mboxrd => {
            let quotes = line.iter().take_while(|&&b| b == b'>').count();
            if quotes > 0 && line[quotes..].starts_with(b"From ") { &line[1..] } else { line }
        }
        MboxVariant::Mboxo => {
            if line.starts_with(b">From ") {
                &line[1..]
            } else {
                line
            }
        }
    }
}

fn looks_like_message(raw: &[u8]) -> bool {
    // The first line must be a header field: a printable name without spaces, then ":".
    let first = raw.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let Some(colon) = first.iter().position(|&b| b == b':') else { return false };
    if colon == 0 || !first[..colon].iter().all(|&b| (33..=126).contains(&b)) {
        return false;
    }
    match mailparse::parse_headers(raw) {
        Ok((headers, _)) => !headers.is_empty() && headers.iter().all(|h| !h.get_key().trim().is_empty()),
        Err(_) => false,
    }
}

/// Split MBOX content into messages (lines end with LF or CRLF).
pub fn split_mbox(content: &[u8], variant: MboxVariant) -> MboxAnalysis {
    let mut analysis = MboxAnalysis { total_bytes: content.len() as u64, ..Default::default() };
    let mut current: Option<Vec<u8>> = None;
    let finish = |msg: Option<Vec<u8>>, analysis: &mut MboxAnalysis| {
        let Some(mut msg) = msg else { return };
        // The blank line before the next separator belongs to the format.
        while msg.ends_with(b"\r\n\r\n") || msg.ends_with(b"\n\n") {
            msg.truncate(msg.len() - if msg.ends_with(b"\r\n") { 2 } else { 1 });
        }
        if msg.len() > MAX_MBOX_MESSAGE_BYTES {
            analysis.oversized += 1;
        } else if looks_like_message(&msg) {
            analysis.messages.push(msg);
        } else {
            analysis.malformed += 1;
        }
    };
    let mut previous_blank = true;
    let mut preamble_counted = false;
    for line in content.split_inclusive(|&b| b == b'\n') {
        if previous_blank && is_separator(line) {
            finish(current.take(), &mut analysis);
            current = Some(Vec::new());
            previous_blank = false;
            continue;
        }
        let blank = line == b"\n" || line == b"\r\n";
        match current.as_mut() {
            Some(msg) => {
                let body = unescape(line, variant);
                if msg.len() <= MAX_MBOX_MESSAGE_BYTES {
                    msg.extend_from_slice(body);
                } else {
                    msg.push(b' '); // keep counting it as oversized without growing
                }
            }
            None if !blank && !preamble_counted => {
                // Text before the first separator is not a valid entry (counted once).
                analysis.malformed += 1;
                preamble_counted = true;
            }
            None => {}
        }
        previous_blank = blank;
    }
    finish(current.take(), &mut analysis);
    analysis
}

/// `From ` separator line for a message (sender and date from its headers).
fn separator_for(raw: &[u8]) -> String {
    let headers = mailparse::parse_headers(raw).map(|(h, _)| h).unwrap_or_default();
    let get = |n: &str| headers.iter().find(|h| h.get_key().eq_ignore_ascii_case(n)).map(|h| h.get_value());
    let sender = get("From")
        .map(|f| crate::outbox::extract_pure_email_address(&f))
        .filter(|s| !s.is_empty() && !s.contains(' '))
        .unwrap_or_else(|| "MAILER-DAEMON".to_string());
    let date = get("Date")
        .and_then(|d| chrono::DateTime::parse_from_rfc2822(d.trim()).ok())
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(chrono::Utc::now);
    format!("From {} {}\n", sender, date.format("%a %b %e %H:%M:%S %Y"))
}

/// Append one message in mboxrd format (every `>*From ` line gets one more `>`).
pub fn append_mboxrd(out: &mut Vec<u8>, raw: &[u8]) {
    out.extend_from_slice(separator_for(raw).as_bytes());
    for line in raw.split_inclusive(|&b| b == b'\n') {
        let quotes = line.iter().take_while(|&&b| b == b'>').count();
        if line[quotes..].starts_with(b"From ") {
            out.push(b'>');
        }
        out.extend_from_slice(line);
    }
    if !raw.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.push(b'\n');
}

// --- vCard ---------------------------------------------------------------------

/// One contact from a vCard file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VcardContact {
    pub name: String,
    pub email: String,
    pub note: String,
}

/// Parsed vCard file: valid contacts and the number of cards without a usable address.
#[derive(Debug, Default, serde::Serialize)]
pub struct VcardAnalysis {
    pub contacts: Vec<VcardContact>,
    pub invalid: usize,
}

fn unescape_vcard(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape_vcard(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\n', "\\n").replace(',', "\\,").replace(';', "\\;")
}

/// Parse vCard 2.1/3.0/4.0 text: folded lines are unfolded, values unescaped;
/// the first e-mail address of a card is used.
pub fn parse_vcards(text: &str) -> VcardAnalysis {
    let mut unfolded: Vec<String> = Vec::new();
    for line in text.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !unfolded.is_empty() {
            unfolded.last_mut().unwrap().push_str(&line[1..]);
        } else {
            unfolded.push(line.trim_end_matches('\r').to_string());
        }
    }
    let mut analysis = VcardAnalysis::default();
    let mut card: Option<VcardContact> = None;
    for line in unfolded {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VCARD" {
            card = Some(VcardContact { name: String::new(), email: String::new(), note: String::new() });
            continue;
        }
        if upper == "END:VCARD" {
            if let Some(c) = card.take() {
                let email = c.email.trim().to_string();
                if email.contains('@') && !email.contains(char::is_whitespace) {
                    let name = if c.name.trim().is_empty() { email.clone() } else { c.name.trim().to_string() };
                    analysis.contacts.push(VcardContact { name, email, note: c.note });
                } else {
                    analysis.invalid += 1;
                }
            }
            continue;
        }
        let Some(c) = card.as_mut() else { continue };
        let Some((key, value)) = line.split_once(':') else { continue };
        let prop = key.split(';').next().unwrap_or("").to_ascii_uppercase();
        let prop = prop.rsplit('.').next().unwrap_or("").to_string(); // item1.EMAIL
        let raw_value = unescape_vcard(value.trim());
        let value = clean_header_value(&raw_value);
        match prop.as_str() {
            "FN" => c.name = value,
            "EMAIL" if c.email.is_empty() => c.email = value.trim_start_matches("mailto:").to_string(),
            // Notes keep their line breaks; other control characters are dropped.
            "NOTE" => c.note = raw_value.chars().filter(|ch| *ch == '\n' || !ch.is_control()).collect(),
            _ => {}
        }
    }
    if card.is_some() {
        analysis.invalid += 1; // BEGIN without END
    }
    analysis
}

/// vCard 3.0 text for contacts (name, address, note).
pub fn write_vcards(contacts: &[VcardContact]) -> String {
    let mut out = String::new();
    for c in contacts {
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        out.push_str(&format!("FN:{}\r\n", escape_vcard(&c.name)));
        out.push_str(&format!("EMAIL;TYPE=INTERNET:{}\r\n", c.email));
        if !c.note.is_empty() {
            out.push_str(&format!("NOTE:{}\r\n", escape_vcard(&c.note)));
        }
        out.push_str("END:VCARD\r\n");
    }
    out
}

pub fn read_limited(path: &std::path::Path, limit: u64) -> CoreResult<Vec<u8>> {
    let meta =
        std::fs::metadata(path).map_err(|_| CoreError::new_code(ErrorCode::MessageNotFound, "import.not_found"))?;
    if !meta.is_file() {
        return Err(CoreError::new_code(ErrorCode::MessageNotFound, "import.not_found"));
    }
    if meta.len() > limit {
        return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "import.too_large"));
    }
    std::fs::read(path).map_err(|_| CoreError::new_code(ErrorCode::MessageNotFound, "import.read_failed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MBOX: &[u8] = b"From a@x.cz Thu Nov 19 10:00:00 2026\n\
From: a@x.cz\nSubject: Prvni\n\nAhoj\n>From the start\n>>From quoted\n\n\
From b@x.cz Thu Nov 19 11:00:00 2026\n\
this is not a header block\n\n\
From c@x.cz Thu Nov 19 12:00:00 2026\n\
Subject: Treti\nFrom: c@x.cz\n\nText\n";

    #[test]
    fn mbox_split_counts_malformed_and_unescapes_by_variant() {
        let rd = split_mbox(MBOX, MboxVariant::Mboxrd);
        assert_eq!(rd.messages.len(), 2);
        assert_eq!(rd.malformed, 1, "a bad entry is skipped, the rest is imported");
        let first = String::from_utf8_lossy(&rd.messages[0]);
        assert!(first.contains("\nFrom the start\n") && first.contains("\n>From quoted\n"));

        let o = split_mbox(MBOX, MboxVariant::Mboxo);
        let first = String::from_utf8_lossy(&o.messages[0]);
        assert!(first.contains("\nFrom the start\n") && first.contains("\n>>From quoted\n"));
        assert!(MboxVariant::parse("mboxcl2").is_err());
    }

    #[test]
    fn mboxrd_export_round_trips() {
        let msg =
            b"From: a@x.cz\r\nDate: Thu, 19 Nov 2026 10:00:00 +0100\r\nSubject: S\r\n\r\nFrom here\r\n>From there\r\n";
        let mut out = Vec::new();
        append_mboxrd(&mut out, msg);
        append_mboxrd(&mut out, msg);
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("From a@x.cz Thu Nov 19 09:00:00 2026\n"));
        assert!(text.contains("\n>From here") && text.contains("\n>>From there"));
        let back = split_mbox(&out, MboxVariant::Mboxrd);
        assert_eq!(back.messages.len(), 2);
        assert_eq!(back.messages[0], msg.to_vec());
    }

    #[test]
    fn vcards_unfold_unescape_and_count_invalid_cards() {
        let text = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nov\u{e1}k\\, Jan\r\nitem1.EMAIL;TYPE=INTERNET:jan@\r\n x.cz\r\nNOTE:\u{0159}\u{e1}dek 1\\nřádek 2\r\nEND:VCARD\r\n\
BEGIN:VCARD\r\nFN:Bez adresy\r\nEND:VCARD\r\nBEGIN:VCARD\r\nEMAIL:eva@x.cz\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Rozbita";
        let a = parse_vcards(text);
        assert_eq!(
            a.contacts[0],
            VcardContact { name: "Novák, Jan".into(), email: "jan@x.cz".into(), note: "řádek 1\nřádek 2".into() }
        );
        assert_eq!(a.contacts[1].name, "eva@x.cz");
        assert_eq!(a.invalid, 2);
        let back = parse_vcards(&write_vcards(&a.contacts));
        assert_eq!(back.contacts, a.contacts);
    }
}
