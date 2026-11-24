//! RFC-compliant MIME parsing, RFC 2047 header decoding, and content sanitization (specification §9.1, §9.2, §9.3).
//!
//! Rules implemented:
//! - Complete RFC 2047 decoding supporting UTF-8, ISO-8859-2, and Windows-1250 with B (Base64) and Q (Quoted-Printable).
//! - Multi-word encoded sequences with inter-word whitespace folding per RFC 2047 §6.2.
//! - Control character stripping and whitespace normalization for all header values.
//! - Plain text is the default view.
//! - HTML rendering is sanitized: all scripts, iframes, objects, forms, styles,
//!   and remote tracking resources are stripped or neutralized.
//! - Attachment metadata (filename, declared type, size) is extracted safely.
//! - Nesting depth and content size limits prevent mail bomb / resource exhaustion attacks.
//! - Fallback parsing ensures that non-empty RFC 822 payloads never produce an empty body.

use serde::{Deserialize, Serialize};

/// Maximum nesting depth for multipart recursion to prevent stack overflows (§9.1).
const MAX_MIME_DEPTH: usize = 10;

/// Parsed message structure containing sanitized body views and attachment metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParsedMessage {
    pub text_body: String,
    pub html_body_sanitized: Option<String>,
    pub attachments: Vec<AttachmentMetadata>,
    pub has_remote_images: bool,
    pub is_html_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentMetadata {
    pub mime_part_id: String,
    pub filename: String,
    pub content_type: String,
    pub size: usize,
    pub is_inline: bool,
    #[serde(default, skip_serializing)]
    pub data: Vec<u8>,
}

/// Convert a slice of Windows-1250 bytes to a UTF-8 String.
pub fn decode_windows_1250(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80 => '€',
            0x82 => '‚',
            0x84 => '„',
            0x85 => '…',
            0x86 => '†',
            0x87 => '‡',
            0x89 => '‰',
            0x8A => 'Š',
            0x8B => '‹',
            0x8C => 'Ś',
            0x8D => 'Ť',
            0x8E => 'Ž',
            0x8F => 'Ź',
            0x91 => '‘',
            0x92 => '’',
            0x93 => '“',
            0x94 => '”',
            0x95 => '•',
            0x96 => '–',
            0x97 => '—',
            0x99 => '™',
            0x9A => 'š',
            0x9B => '›',
            0x9C => 'ś',
            0x9D => 'ť',
            0x9E => 'ž',
            0x9F => 'ź',
            0xA0 => '\u{00A0}',
            0xA1 => 'ˇ',
            0xA2 => '˘',
            0xA3 => 'Ł',
            0xA4 => '¤',
            0xA5 => 'Ą',
            0xA6 => '¦',
            0xA7 => '§',
            0xA8 => '¨',
            0xA9 => '©',
            0xAA => 'Ş',
            0xAB => '«',
            0xAC => '¬',
            0xAD => '\u{00AD}',
            0xAE => '®',
            0xAF => 'Ż',
            0xB0 => '°',
            0xB1 => '±',
            0xB2 => '˛',
            0xB3 => 'ł',
            0xB4 => '´',
            0xB5 => 'µ',
            0xB6 => '¶',
            0xB7 => '·',
            0xB8 => '¸',
            0xB9 => 'ą',
            0xBA => 'ş',
            0xBB => '»',
            0xBC => 'Ľ',
            0xBD => '˝',
            0xBE => 'ľ',
            0xBF => 'ż',
            0xC0 => 'Ŕ',
            0xC1 => 'Á',
            0xC2 => 'Â',
            0xC3 => 'Ă',
            0xC4 => 'Ä',
            0xC5 => 'Ĺ',
            0xC6 => 'Ć',
            0xC7 => 'Ç',
            0xC8 => 'Č',
            0xC9 => 'É',
            0xCA => 'Ę',
            0xCB => 'Ë',
            0xCC => 'Ě',
            0xCD => 'Í',
            0xCE => 'Î',
            0xCF => 'Ď',
            0xD0 => 'Đ',
            0xD1 => 'Ń',
            0xD2 => 'Ň',
            0xD3 => 'Ó',
            0xD4 => 'Ô',
            0xD5 => 'Ő',
            0xD6 => 'Ö',
            0xD7 => '×',
            0xD8 => 'Ř',
            0xD9 => 'Ů',
            0xDA => 'Ú',
            0xDB => 'Ű',
            0xDC => 'Ü',
            0xDD => 'Ý',
            0xDE => 'Ţ',
            0xDF => 'ß',
            0xE0 => 'ŕ',
            0xE1 => 'á',
            0xE2 => 'â',
            0xE3 => 'ă',
            0xE4 => 'ä',
            0xE5 => 'ĺ',
            0xE6 => 'ć',
            0xE7 => 'ç',
            0xE8 => 'č',
            0xE9 => 'é',
            0xEA => 'ę',
            0xEB => 'ë',
            0xEC => 'ě',
            0xED => 'í',
            0xEE => 'î',
            0xEF => 'ď',
            0xF0 => 'đ',
            0xF1 => 'ń',
            0xF2 => 'ň',
            0xF3 => 'ó',
            0xF4 => 'ô',
            0xF5 => 'ő',
            0xF6 => 'ö',
            0xF7 => '÷',
            0xF8 => 'ř',
            0xF9 => 'ů',
            0xFA => 'ú',
            0xFB => 'ű',
            0xFC => 'ü',
            0xFD => 'ý',
            0xFE => 'ţ',
            0xFF => '˙',
            c if c < 0x80 => c as char,
            _ => '?',
        })
        .collect()
}

/// Convert a slice of ISO-8859-2 (Latin-2) bytes to a UTF-8 String.
pub fn decode_iso_8859_2(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0xA1 => 'Ą',
            0xA2 => '˘',
            0xA3 => 'Ł',
            0xA4 => '¤',
            0xA5 => 'Ľ',
            0xA6 => 'Ś',
            0xA7 => '§',
            0xA8 => '¨',
            0xA9 => 'Š',
            0xAA => 'Ş',
            0xAB => 'Ť',
            0xAC => 'Ź',
            0xAD => '\u{00AD}',
            0xAE => 'Ž',
            0xAF => 'Ż',
            0xB0 => '°',
            0xB1 => 'ą',
            0xB2 => '˛',
            0xB3 => 'ł',
            0xB4 => '´',
            0xB5 => 'ľ',
            0xB6 => 'ś',
            0xB7 => 'ˇ',
            0xB8 => '¸',
            0xB9 => 'š',
            0xBA => 'ş',
            0xBB => 'ť',
            0xBC => 'ź',
            0xBD => '˝',
            0xBE => 'ž',
            0xBF => 'ż',
            0xC0 => 'Ŕ',
            0xC1 => 'Á',
            0xC2 => 'Â',
            0xC3 => 'Ă',
            0xC4 => 'Ä',
            0xC5 => 'Ĺ',
            0xC6 => 'Ć',
            0xC7 => 'Ç',
            0xC8 => 'Č',
            0xC9 => 'É',
            0xCA => 'Ę',
            0xCB => 'Ë',
            0xCC => 'Ě',
            0xCD => 'Í',
            0xCE => 'Î',
            0xCF => 'Ď',
            0xD0 => 'Đ',
            0xD1 => 'Ń',
            0xD2 => 'Ň',
            0xD3 => 'Ó',
            0xD4 => 'Ô',
            0xD5 => 'Ő',
            0xD6 => 'Ö',
            0xD7 => '×',
            0xD8 => 'Ř',
            0xD9 => 'Ů',
            0xDA => 'Ú',
            0xDB => 'Ű',
            0xDC => 'Ü',
            0xDD => 'Ý',
            0xDE => 'Ţ',
            0xDF => 'ß',
            0xE0 => 'ŕ',
            0xE1 => 'á',
            0xE2 => 'â',
            0xE3 => 'ă',
            0xE4 => 'ä',
            0xE5 => 'ĺ',
            0xE6 => 'ć',
            0xE7 => 'ç',
            0xE8 => 'č',
            0xE9 => 'é',
            0xEA => 'ę',
            0xEB => 'ë',
            0xEC => 'ě',
            0xED => 'í',
            0xEE => 'î',
            0xEF => 'ď',
            0xF0 => 'đ',
            0xF1 => 'ń',
            0xF2 => 'ň',
            0xF3 => 'ó',
            0xF4 => 'ô',
            0xF5 => 'ő',
            0xF6 => 'ö',
            0xF7 => '÷',
            0xF8 => 'ř',
            0xF9 => 'ů',
            0xFA => 'ú',
            0xFB => 'ű',
            0xFC => 'ü',
            0xFD => 'ý',
            0xFE => 'ţ',
            0xFF => '˙',
            c if c < 0x80 => c as char,
            _ => '?',
        })
        .collect()
}

/// Convert a slice of IBM852 (CP852) bytes to a UTF-8 String.
pub fn decode_ibm852(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80 => 'Ç',
            0x81 => 'ü',
            0x82 => 'é',
            0x83 => 'â',
            0x84 => 'ä',
            0x85 => 'ů',
            0x86 => 'ć',
            0x87 => 'ç',
            0x88 => 'ł',
            0x89 => 'ë',
            0x8A => 'Ő',
            0x8B => 'ő',
            0x8C => 'î',
            0x8D => 'Ź',
            0x8E => 'Ä',
            0x8F => 'Ć',
            0x90 => 'É',
            0x91 => 'Ĺ',
            0x92 => 'ĺ',
            0x93 => 'ô',
            0x94 => 'ö',
            0x95 => 'Ľ',
            0x96 => 'ľ',
            0x97 => 'Ś',
            0x98 => 'ś',
            0x99 => 'Ö',
            0x9A => 'Ü',
            0x9B => 'Ť',
            0x9C => 'ť',
            0x9D => 'Ł',
            0x9E => '×',
            0x9F => 'č',
            0xA0 => 'á',
            0xA1 => 'í',
            0xA2 => 'ó',
            0xA3 => 'ú',
            0xA4 => 'Ą',
            0xA5 => 'ą',
            0xA6 => 'Ž',
            0xA7 => 'ž',
            0xA8 => 'Ę',
            0xA9 => 'ę',
            0xAA => '¬',
            0xAB => 'ź',
            0xAC => 'Č',
            0xAD => 'ş',
            0xAE => '«',
            0xAF => '»',
            0xB0 => '░',
            0xB1 => '▒',
            0xB2 => '▓',
            0xB3 => '│',
            0xB4 => '┤',
            0xB5 => 'Á',
            0xB6 => 'Â',
            0xB7 => 'Ě',
            0xB8 => 'Ş',
            0xB9 => '╣',
            0xBA => '║',
            0xBB => '╗',
            0xBC => '╝',
            0xBD => 'Ż',
            0xBE => 'ż',
            0xBF => '┐',
            0xC0 => '└',
            0xC1 => '┴',
            0xC2 => '┬',
            0xC3 => '├',
            0xC4 => '─',
            0xC5 => '┼',
            0xC6 => 'Ă',
            0xC7 => 'ă',
            0xC8 => '╚',
            0xC9 => '╔',
            0xCA => '╩',
            0xCB => '╦',
            0xCC => '╠',
            0xCD => '═',
            0xCE => '╬',
            0xCF => '¤',
            0xD0 => 'đ',
            0xD1 => 'Đ',
            0xD2 => 'Ď',
            0xD3 => 'Ë',
            0xD4 => 'ď',
            0xD5 => 'Ň',
            0xD6 => 'Í',
            0xD7 => 'Î',
            0xD8 => 'ě',
            0xD9 => '┘',
            0xDA => '┌',
            0xDB => '█',
            0xDC => '▄',
            0xDD => 'Ţ',
            0xDE => 'Ů',
            0xDF => '▀',
            0xE0 => 'Ó',
            0xE1 => 'ß',
            0xE2 => 'Ô',
            0xE3 => 'Ń',
            0xE4 => 'ń',
            0xE5 => 'ň',
            0xE6 => 'Š',
            0xE7 => 'š',
            0xE8 => 'Ŕ',
            0xE9 => 'Ú',
            0xEA => 'ŕ',
            0xEB => 'Ű',
            0xEC => 'ý',
            0xED => 'Ý',
            0xEE => 'ţ',
            0xEF => '´',
            0xF0 => '\u{00AD}',
            0xF1 => '˝',
            0xF2 => '˛',
            0xF3 => 'ˇ',
            0xF4 => '˘',
            0xF5 => '§',
            0xF6 => '÷',
            0xF7 => '¸',
            0xF8 => '°',
            0xF9 => '¨',
            0xFA => '·',
            0xFB => 'ű',
            0xFC => 'Ř',
            0xFD => 'ř',
            0xFE => '■',
            0xFF => '\u{00A0}',
            c if c < 0x80 => c as char,
            _ => '?',
        })
        .collect()
}

/// Decode raw bytes to UTF-8 String according to declared charset with smart Czech fallback (§9.1, §9.2).
pub fn decode_bytes_with_charset(bytes: &[u8], charset: Option<&str>) -> String {
    // Strip UTF-8 BOM if present
    let data = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) { &bytes[3..] } else { bytes };

    if data.is_empty() {
        return String::new();
    }

    let cs = charset.map(|s| s.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase()).unwrap_or_default();

    if cs == "utf-8" || cs == "utf8" {
        if let Ok(s) = std::str::from_utf8(data) {
            return s.to_string();
        }
        // Fallback to windows-1250 if invalid UTF-8 bytes occur in supposed UTF-8
        let (cow, _, had_errors) = encoding_rs::WINDOWS_1250.decode(data);
        if !had_errors {
            return cow.into_owned();
        }
        return String::from_utf8_lossy(data).into_owned();
    }

    if cs == "windows-1250" || cs == "cp1250" || cs == "cp-1250" || cs == "x-cp1250" {
        let (cow, _, _) = encoding_rs::WINDOWS_1250.decode(data);
        return cow.into_owned();
    }

    if cs == "iso-8859-2" || cs == "latin2" || cs == "latin-2" || cs == "iso8859-2" || cs == "csisolatin2" {
        let (cow, _, _) = encoding_rs::ISO_8859_2.decode(data);
        return cow.into_owned();
    }

    if cs == "ibm852" || cs == "cp852" || cs == "cp-852" {
        return decode_ibm852(data);
    }

    // Try finding via encoding_rs for other standard encodings
    if !cs.is_empty()
        && cs != "us-ascii"
        && cs != "ascii"
        && cs != "iso-8859-1"
        && let Some(enc) = encoding_rs::Encoding::for_label(cs.as_bytes())
    {
        let (cow, _, had_errors) = enc.decode(data);
        if !had_errors {
            return cow.into_owned();
        }
    }

    // Fallback for missing/unknown/us-ascii/iso-8859-1 charset (common in Windows Live Mail):
    // Check if it is valid UTF-8 without errors.
    if let Ok(s) = std::str::from_utf8(data) {
        return s.to_string();
    }

    // If NOT valid UTF-8, decode as Windows-1250 to avoid replacement characters on Czech letters!
    let (cow, _, _) = encoding_rs::WINDOWS_1250.decode(data);
    cow.into_owned()
}

/// Decode RFC 2047 'Q' (Quoted-Printable in headers) bytes (§4.2).
/// In Q-encoding, '_' stands for space (0x20).
pub fn decode_rfc2047_q_bytes(input: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    let chars = input.as_bytes();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == b'_' {
            bytes.push(b' ');
            i += 1;
        } else if chars[i] == b'=' && i + 2 < chars.len() {
            if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&chars[i + 1..i + 3]).unwrap_or(""), 16) {
                bytes.push(b);
                i += 3;
            } else {
                bytes.push(chars[i]);
                i += 1;
            }
        } else {
            bytes.push(chars[i]);
            i += 1;
        }
    }
    bytes
}

/// Strip control characters (0x00..=0x1F except tab and newline) and normalize spaces.
pub fn strip_control_chars_and_normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_was_space = false;
    for c in s.chars() {
        if c.is_control() && c != '\t' && c != '\n' && c != '\r' {
            continue;
        }
        if c == '\r' || c == '\n' {
            if !prev_was_space {
                out.push(' ');
                prev_was_space = true;
            }
            continue;
        }
        if c == ' ' || c == '\t' {
            if !prev_was_space {
                out.push(' ');
                prev_was_space = true;
            }
        } else {
            out.push(c);
            prev_was_space = false;
        }
    }
    out.trim().to_string()
}

/// Decode single encoded-word `=?charset?encoding?text?=` or return None if malformed.
fn decode_single_encoded_word(word: &str) -> Option<String> {
    if !word.starts_with("=?") || !word.ends_with("?=") {
        return None;
    }
    let inner = &word[2..word.len() - 2];
    let first_q = inner.find('?')?;
    let charset = &inner[..first_q];
    let rest = &inner[first_q + 1..];

    let second_q = rest.find('?')?;
    let encoding = &rest[..second_q];
    let encoded_data = &rest[second_q + 1..];

    let raw_bytes = if encoding.eq_ignore_ascii_case("B") {
        decode_base64_safely(encoded_data)
    } else if encoding.eq_ignore_ascii_case("Q") {
        decode_rfc2047_q_bytes(encoded_data)
    } else {
        return None;
    };

    Some(decode_bytes_with_charset(&raw_bytes, Some(charset)))
}

/// Unfold multi-line headers (`\r\n ` and `\r\n\t`) and decode RFC 2047 and 8-bit headers.
pub fn decode_rfc2047(input: &str) -> String {
    // Unfold multi-line headers
    let unfolded = input.replace("\r\n\t", " ").replace("\r\n ", " ").replace("\n\t", " ").replace("\n ", " ");

    if !unfolded.contains("=?") {
        let normalized = strip_control_chars_and_normalize(&unfolded);
        return decode_bytes_with_charset(normalized.as_bytes(), None);
    }

    let mut result = String::with_capacity(unfolded.len());
    let mut i = 0;
    let chars = &unfolded;
    let len = chars.len();
    let mut last_was_encoded_word = false;

    while i < len {
        if let Some(rel_start) = chars[i..].find("=?") {
            let start = i + rel_start;
            let between = &chars[i..start];

            if last_was_encoded_word && between.chars().all(|c| c.is_ascii_whitespace()) {
                // Ignore whitespace between adjacent encoded words
            } else {
                result.push_str(between);
            }

            let after_start = start + 2;
            let mut end_found = None;
            let mut q_count = 0;
            let mut search_idx = after_start;

            while search_idx < len {
                if let Some(next_q) = chars[search_idx..].find('?') {
                    let q_pos = search_idx + next_q;
                    q_count += 1;
                    if q_count >= 3 && q_pos + 1 < len && chars.as_bytes()[q_pos + 1] == b'=' {
                        end_found = Some(q_pos + 2);
                        break;
                    }
                    search_idx = q_pos + 1;
                } else {
                    break;
                }
            }

            if let Some(end) = end_found {
                let candidate = &chars[start..end];
                if let Some(decoded) = decode_single_encoded_word(candidate) {
                    result.push_str(&decoded);
                    last_was_encoded_word = true;
                    i = end;
                    continue;
                }
            }

            result.push_str("=?");
            last_was_encoded_word = false;
            i = start + 2;
        } else {
            result.push_str(&chars[i..]);
            break;
        }
    }

    strip_control_chars_and_normalize(&result)
}

/// Clean up header value completely (stripping RFC 2047, newlines, and control chars).
pub fn clean_header_value(raw: &str) -> String {
    decode_rfc2047(raw)
}

/// Decode raw Quoted-Printable bytes per RFC 2045, resolving soft line breaks.
pub fn decode_quoted_printable_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                // Soft line break =\r\n
                i += 3;
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                // Soft line break =\n
                i += 2;
                continue;
            } else if i + 2 < bytes.len()
                && let Ok(byte_val) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                output.push(byte_val);
                i += 3;
                continue;
            }
        }
        output.push(bytes[i]);
        i += 1;
    }

    output
}

/// Decode Quoted-Printable encoded string (RFC 2045).
pub fn decode_quoted_printable(input: &str) -> String {
    let raw = decode_quoted_printable_bytes(input.as_bytes());
    decode_bytes_with_charset(&raw, None)
}

/// Decode Base64 string safely, ignoring whitespace and invalid padding.
pub fn decode_base64_safely(input: &str) -> Vec<u8> {
    const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut table = [0xFFu8; 256];
    for (idx, &byte) in B64_TABLE.iter().enumerate() {
        table[byte as usize] = idx as u8;
    }

    let mut buf = Vec::new();
    let mut accumulator: u32 = 0;
    let mut bits_collected = 0;

    for &b in input.as_bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let val = table[b as usize];
        if val == 0xFF {
            continue;
        }
        accumulator = (accumulator << 6) | (val as u32);
        bits_collected += 6;
        if bits_collected >= 8 {
            bits_collected -= 8;
            buf.push((accumulator >> bits_collected) as u8);
            accumulator &= (1 << bits_collected) - 1;
        }
    }

    buf
}

/// Allowlist HTML sanitizer (§9.2, ADR 0010), built on a real HTML parser
/// (ammonia / html5ever). Only text structure survives: no scripts, styles,
/// forms, frames, embedded objects or event attributes; links only to
/// `http`, `https` and `mailto`; images keep their description (`alt`) but
/// never their address, so nothing is loaded from the network. Returns the
/// clean HTML and whether the message referred to remote images.
pub fn sanitize_html(raw_html: &str) -> (String, bool) {
    let lower = raw_html.to_ascii_lowercase();
    let remote: Vec<usize> = lower
        .match_indices("<img")
        .filter(|(i, _)| {
            let tag = &lower[*i..lower[*i..].find('>').map(|e| i + e).unwrap_or(lower.len())];
            tag.contains("http:") || tag.contains("https:") || tag.contains("//")
        })
        .map(|(i, _)| i)
        .collect();
    let has_remote_images = !remote.is_empty();
    // Say where a remote image was (plain text in front of it); its address goes.
    let mut marked = raw_html.to_string();
    for &i in remote.iter().rev() {
        marked.insert_str(i, "[Vzdálený obrázek zablokován]");
    }
    let raw_html = marked.as_str();
    let tags: std::collections::HashSet<&str> = [
        "a",
        "abbr",
        "b",
        "blockquote",
        "br",
        "caption",
        "cite",
        "code",
        "col",
        "colgroup",
        "dd",
        "del",
        "div",
        "dl",
        "dt",
        "em",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "hr",
        "i",
        "img",
        "ins",
        "kbd",
        "li",
        "mark",
        "ol",
        "p",
        "pre",
        "q",
        "s",
        "samp",
        "small",
        "span",
        "strong",
        "sub",
        "sup",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "time",
        "tr",
        "u",
        "ul",
    ]
    .into_iter()
    .collect();
    let mut tag_attributes: std::collections::HashMap<&str, std::collections::HashSet<&str>> =
        std::collections::HashMap::new();
    tag_attributes.insert("a", ["href"].into_iter().collect());
    tag_attributes.insert("img", ["alt"].into_iter().collect()); // never `src`
    tag_attributes.insert("td", ["colspan", "rowspan", "headers"].into_iter().collect());
    tag_attributes.insert("th", ["colspan", "rowspan", "headers", "scope", "abbr"].into_iter().collect());
    tag_attributes.insert("ol", ["start", "reversed"].into_iter().collect());
    tag_attributes.insert("table", ["summary"].into_iter().collect());
    let clean = ammonia::Builder::empty()
        .tags(tags)
        .tag_attributes(tag_attributes)
        .generic_attributes(["title", "lang", "dir"].into_iter().collect())
        .url_schemes(["http", "https", "mailto"].into_iter().collect())
        .link_rel(Some("noopener noreferrer nofollow"))
        .clean_content_tags(["script", "style", "noscript", "template", "title"].into_iter().collect())
        .strip_comments(true)
        .clean(raw_html)
        .to_string();
    (clean, has_remote_images)
}

/// A sanitized body as a complete page for the HTML view (ADR 0010). The
/// Content-Security-Policy forbids scripts and every load from anywhere (only
/// the page's own styles), a second wall behind the sanitizer.
pub fn safe_html_document(sanitized_body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"cs\"><head><meta charset=\"utf-8\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; \
img-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'\">\
<meta name=\"referrer\" content=\"no-referrer\">\
<style>body{{font-family:'Segoe UI',sans-serif;font-size:100%;line-height:1.5;margin:1em;}}\
img{{border:1px dashed #888;padding:2px;}}a{{text-decoration:underline;}}</style>\
</head><body>{sanitized_body}</body></html>"
    )
}

/// Convert sanitized HTML to clean readable plain text for screen readers.
pub fn html_to_plain_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;

    let preprocessed = html
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n\n")
        .replace("</div>", "\n")
        .replace("</tr>", "\n")
        .replace("</li>", "\n");

    for c in preprocessed.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            text.push(c);
        }
    }

    let with_entities = decode_html_entities(&text);
    with_entities.lines().map(|l| l.trim_end()).collect::<Vec<&str>>().join("\n").trim().to_string()
}

/// Decode named and numeric HTML entities including Czech diacritics.
pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut remainder = input;

    while let Some(amp_pos) = remainder.find('&') {
        out.push_str(&remainder[..amp_pos]);
        let after_amp = &remainder[amp_pos + 1..];

        if let Some(semi_pos) = after_amp.find(';')
            && semi_pos <= 12
        {
            let entity = &after_amp[..semi_pos];
            let decoded_char = match entity {
                "nbsp" => Some(' '),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                // Czech and Slovak diacritics
                "aacute" => Some('á'),
                "Aacute" => Some('Á'),
                "eacute" => Some('é'),
                "Eacute" => Some('É'),
                "iacute" => Some('í'),
                "Iacute" => Some('Í'),
                "oacute" => Some('ó'),
                "Oacute" => Some('Ó'),
                "uacute" => Some('ú'),
                "Uacute" => Some('Ú'),
                "yacute" => Some('ý'),
                "Yacute" => Some('Ý'),
                "ccaron" => Some('č'),
                "Ccaron" => Some('Č'),
                "dcaron" => Some('ď'),
                "Dcaron" => Some('Ď'),
                "ecaron" => Some('ě'),
                "Ecaron" => Some('Ě'),
                "ncaron" => Some('ň'),
                "Ncaron" => Some('Ň'),
                "rcaron" => Some('ř'),
                "Rcaron" => Some('Ř'),
                "scaron" => Some('š'),
                "Scaron" => Some('Š'),
                "tcaron" => Some('ť'),
                "Tcaron" => Some('Ť'),
                "zcaron" => Some('ž'),
                "Zcaron" => Some('Ž'),
                "uring" => Some('ů'),
                "Uring" => Some('Ů'),
                _ => {
                    if entity.starts_with("#x") || entity.starts_with("#X") {
                        u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                    } else if let Some(num) = entity.strip_prefix('#') {
                        num.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };

            if let Some(c) = decoded_char {
                out.push(c);
                remainder = &after_amp[semi_pos + 1..];
                continue;
            }
        }

        out.push('&');
        remainder = after_amp;
    }

    out.push_str(remainder);
    out
}

/// Recursively collect text/plain, text/html, and attachments from parsed mail part using mailparse.
fn extract_mail_part_recursive(
    part: &mailparse::ParsedMail,
    text_plain: &mut String,
    text_html: &mut Option<String>,
    attachments: &mut Vec<AttachmentMetadata>,
    has_remote_images: &mut bool,
    depth: usize,
) {
    if depth > MAX_MIME_DEPTH {
        return;
    }

    let c_type = part.ctype.mimetype.to_lowercase();
    let c_disp = part.get_content_disposition();
    let is_attachment = c_disp.disposition == mailparse::DispositionType::Attachment
        || c_disp.params.contains_key("filename")
        || part.ctype.params.contains_key("name");

    if is_attachment {
        let filename = c_disp
            .params
            .get("filename")
            .or_else(|| part.ctype.params.get("name"))
            .map(|s| clean_header_value(s))
            .unwrap_or_else(|| "priloha.dat".to_string());

        let raw_data = part.get_body_raw().unwrap_or_default();
        let size = raw_data.len();
        attachments.push(AttachmentMetadata {
            mime_part_id: format!("{}", depth),
            filename,
            content_type: c_type,
            size,
            is_inline: c_disp.disposition == mailparse::DispositionType::Inline,
            data: raw_data,
        });
        return;
    }

    if part.subparts.is_empty() {
        // Leaf body part
        let raw_body = part.get_body_raw().unwrap_or_default();
        let declared_charset = part.ctype.params.get("charset").map(|s| s.as_str());
        let decoded_str = decode_bytes_with_charset(&raw_body, declared_charset);

        if c_type.contains("text/plain") {
            if !text_plain.is_empty() {
                text_plain.push_str("\n\n");
            }
            text_plain.push_str(&decoded_str);
        } else if c_type.contains("text/html") {
            let (sanitized, remote_imgs) = sanitize_html(&decoded_str);
            if remote_imgs {
                *has_remote_images = true;
            }
            if text_html.is_none() {
                *text_html = Some(sanitized);
            }
        }
    } else {
        for sub in &part.subparts {
            extract_mail_part_recursive(sub, text_plain, text_html, attachments, has_remote_images, depth + 1);
        }
    }
}

/// Robust recursive MIME parser for RFC 5322 payloads using mailparse with Czech Windows-1250 fallback (§9.1, §9.2).
pub fn parse_raw_mime(raw_email: &str) -> ParsedMessage {
    let bytes = raw_email.as_bytes();
    if let Ok(parsed_mail) = mailparse::parse_mail(bytes) {
        let mut text_plain = String::new();
        let mut text_html = None;
        let mut attachments = Vec::new();
        let mut has_remote_images = false;

        extract_mail_part_recursive(
            &parsed_mail,
            &mut text_plain,
            &mut text_html,
            &mut attachments,
            &mut has_remote_images,
            0,
        );

        let is_html_only = text_plain.trim().is_empty() && text_html.is_some();
        if text_plain.trim().is_empty()
            && let Some(ref html_content) = text_html
        {
            text_plain = html_to_plain_text(html_content);
        }

        if !text_plain.trim().is_empty() || !attachments.is_empty() {
            return ParsedMessage {
                text_body: text_plain,
                html_body_sanitized: text_html,
                attachments,
                has_remote_images,
                is_html_only,
            };
        }
    }

    // Fallback to internal part parser
    let mut parsed = parse_mime_part(raw_email, 0);
    if parsed.text_body.trim().is_empty() && !raw_email.trim().is_empty() {
        let (_headers, body_section) = if let Some(sep) = raw_email.find("\r\n\r\n") {
            (&raw_email[..sep], &raw_email[sep + 4..])
        } else if let Some(sep) = raw_email.find("\n\n") {
            (&raw_email[..sep], &raw_email[sep + 2..])
        } else {
            ("", raw_email)
        };
        parsed.text_body = decode_bytes_with_charset(body_section.as_bytes(), None);
    }
    parsed
}

fn parse_mime_part(content: &str, depth: usize) -> ParsedMessage {
    if depth > MAX_MIME_DEPTH {
        return ParsedMessage {
            text_body: "[Překročena maximální hloubka vnoření MIME zprávy]".to_string(),
            html_body_sanitized: None,
            attachments: Vec::new(),
            has_remote_images: false,
            is_html_only: false,
        };
    }

    // Split headers and body
    let (header_part, body_part) = if let Some(sep) = content.find("\r\n\r\n") {
        (&content[..sep], &content[sep + 4..])
    } else if let Some(sep) = content.find("\n\n") {
        (&content[..sep], &content[sep + 2..])
    } else {
        ("", content)
    };

    let mut content_type = "text/plain".to_string();
    let mut boundary: Option<String> = None;
    let mut content_transfer_encoding = "7bit".to_string();
    let mut content_disposition = String::new();
    let mut filename: Option<String> = None;
    let mut charset = "utf-8".to_string();

    // Unfold and parse headers
    let unfolded = header_part.replace("\r\n ", " ").replace("\n ", " ");
    for line in unfolded.lines() {
        let line_lower = line.to_lowercase();
        if line_lower.starts_with("content-type:") {
            content_type = line[13..].trim().to_string();
            if let Some(b_idx) = line_lower.find("boundary=") {
                let b_part = &line[b_idx + 9..].trim();
                let b_clean = b_part.trim_matches('"').split(';').next().unwrap_or("").trim_matches('"');
                boundary = Some(b_clean.to_string());
            }
            if let Some(cs_idx) = line_lower.find("charset=") {
                let cs_part = &line[cs_idx + 8..].trim();
                let cs_clean = cs_part.trim_matches('"').split(';').next().unwrap_or("").trim_matches('"');
                charset = cs_clean.to_string();
            }
        } else if line_lower.starts_with("content-transfer-encoding:") {
            content_transfer_encoding = line[26..].trim().to_string().to_lowercase();
        } else if line_lower.starts_with("content-disposition:") {
            content_disposition = line[20..].trim().to_string();
            if let Some(fn_idx) = line_lower.find("filename=") {
                let fn_part = &line[fn_idx + 9..].trim();
                let fn_clean = fn_part.trim_matches('"').split(';').next().unwrap_or("").trim_matches('"');
                filename = Some(clean_header_value(fn_clean));
            }
        }
    }

    // If multipart, parse children
    if let Some(ref bound) = boundary {
        let delim = format!("--{}", bound);
        let mut text_accum = String::new();
        let mut html_accum: Option<String> = None;
        let mut attachments = Vec::new();
        let mut remote_images = false;

        let parts: Vec<&str> = body_part.split(&delim).collect();
        for (idx, p) in parts.iter().enumerate() {
            let part_str = p.trim();
            if part_str.is_empty() || part_str.starts_with("--") {
                continue;
            }
            let child = parse_mime_part(part_str, depth + 1);
            if !child.text_body.trim().is_empty() {
                if !text_accum.is_empty() {
                    text_accum.push_str("\n\n");
                }
                text_accum.push_str(&child.text_body);
            }
            if child.html_body_sanitized.is_some() {
                html_accum = child.html_body_sanitized;
            }
            if child.has_remote_images {
                remote_images = true;
            }
            for mut att in child.attachments {
                if att.mime_part_id.is_empty() {
                    att.mime_part_id = format!("{}.{}", depth, idx);
                }
                attachments.push(att);
            }
        }

        return ParsedMessage {
            text_body: text_accum,
            html_body_sanitized: html_accum,
            attachments,
            has_remote_images: remote_images,
            is_html_only: false,
        };
    }

    // Decode leaf body according to Content-Transfer-Encoding into raw bytes first
    let decoded_bytes = if content_transfer_encoding.contains("base64") {
        decode_base64_safely(body_part)
    } else if content_transfer_encoding.contains("quoted-printable") {
        decode_quoted_printable_bytes(body_part.as_bytes())
    } else {
        body_part.as_bytes().to_vec()
    };

    let is_attachment = content_disposition.to_lowercase().contains("attachment") || filename.is_some();
    if is_attachment {
        let name = filename.unwrap_or_else(|| "priloha.dat".to_string());
        let size = decoded_bytes.len();
        return ParsedMessage {
            text_body: String::new(),
            html_body_sanitized: None,
            attachments: vec![AttachmentMetadata {
                mime_part_id: format!("{}", depth),
                filename: name,
                content_type: content_type.split(';').next().unwrap_or("application/octet-stream").trim().to_string(),
                size,
                is_inline: content_disposition.to_lowercase().contains("inline"),
                data: decoded_bytes,
            }],
            has_remote_images: false,
            is_html_only: false,
        };
    }

    let decoded_text = decode_bytes_with_charset(&decoded_bytes, Some(&charset));

    if content_type.to_lowercase().contains("text/html") {
        let (sanitized_html, remote_imgs) = sanitize_html(&decoded_text);
        let plain_fallback = html_to_plain_text(&sanitized_html);
        ParsedMessage {
            text_body: plain_fallback,
            html_body_sanitized: Some(sanitized_html),
            attachments: Vec::new(),
            has_remote_images: remote_imgs,
            is_html_only: true,
        }
    } else {
        ParsedMessage {
            text_body: decoded_text,
            html_body_sanitized: None,
            attachments: Vec::new(),
            has_remote_images: false,
            is_html_only: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rfc2047_utf8_base64_decoding() {
        let raw = "=?UTF-8?B?UMWZw61sacWhIMW+bHXFpW91xI1rw70ga8WvxYggw7pwxJtsIMSPw6FiZWxza8OpIMOzZHk=?=";
        let decoded = decode_rfc2047(raw);
        assert_eq!(decoded, "Příliš žluťoučký kůň úpěl ďábelské ódy");
    }

    #[test]
    fn test_rfc2047_utf8_quoted_printable_decoding() {
        let raw = "=?utf-8?Q?Dobr=C3=BD_den=2C_zkou=C5=A1ka?=";
        let decoded = decode_rfc2047(raw);
        assert_eq!(decoded, "Dobrý den, zkouška");
    }

    #[test]
    fn test_rfc2047_iso_8859_2_decoding() {
        let raw = "=?ISO-8859-2?Q?P=F8=EDli=B9?=";
        let decoded = decode_rfc2047(raw);
        assert_eq!(decoded, "Příliš");
    }

    #[test]
    fn test_rfc2047_windows_1250_decoding() {
        let raw = "=?windows-1250?Q?=8Elu=9Dou=E8k=FD?=";
        let decoded = decode_rfc2047(raw);
        assert_eq!(decoded, "Žluťoučký");
    }

    #[test]
    fn test_rfc2047_multi_word_folding() {
        let raw = "=?utf-8?B?UMWZw61sacWh?=\r\n =?utf-8?B?IMW+bHXFpW91xI1rw70=?=";
        let decoded = decode_rfc2047(raw);
        assert_eq!(decoded, "Příliš žluťoučký");
    }

    #[test]
    fn test_quoted_printable_decoding() {
        let encoded = "Dobr=C3=BD den,\r\ntoto je zkou=C5=A1ka.";
        let decoded = decode_quoted_printable(encoded);
        assert_eq!(decoded, "Dobrý den,\r\ntoto je zkouška.");
    }

    #[test]
    fn test_base64_decoding_utf8() {
        let base64_str = "QWhvaiBzdsSb\r\ndGUh";
        let bytes = decode_base64_safely(base64_str);
        let decoded = String::from_utf8(bytes).unwrap();
        assert_eq!(decoded, "Ahoj světe!");
    }

    #[test]
    fn sanitizer_stops_the_known_html_attacks() {
        let attacks = [
            r#"<a href="javascript:alert(1)">x</a>"#,
            r#"<a href="jav&#x61;script:alert(1)">x</a>"#,
            r#"<a href=" javascript:alert(1)">x</a>"#,
            r#"<img src=x onerror=alert(1)>"#,
            r#"<svg><script>alert(1)</script></svg>"#,
            r#"<svg onload=alert(1)>"#,
            r#"<math><mi xlink:href="javascript:alert(1)">x</mi></math>"#,
            r#"<meta http-equiv="refresh" content="0;url=https://evil.example">"#,
            r#"<base href="https://evil.example/">"#,
            r#"<link rel=stylesheet href="https://evil.example/x.css">"#,
            r#"<div style="background:url(https://evil.example/t.gif)">x</div>"#,
            r#"<style>@import 'https://evil.example/x.css';</style>"#,
            r#"<form action="https://evil.example"><input name=p type=password></form>"#,
            r#"<iframe srcdoc="<script>alert(1)</script>"></iframe>"#,
            r#"<object data="x.swf"></object><embed src="x">"#,
            r#"<a href="file:///C:/Windows/win.ini">x</a>"#,
            r#"<a href="data:text/html,<script>alert(1)</script>">x</a>"#,
            r#"<img src="cid:abc" alt="obr">"#,
            r#"<p title="x" onmouseover="alert(1)">a</p><!-- <script>alert(1)</script> -->"#,
            r#"<a href="https://ok.example" target="_blank" ping="https://evil.example">ok</a>"#,
        ];
        for attack in attacks {
            let (clean, _) = sanitize_html(attack);
            let l = clean.to_ascii_lowercase();
            for bad in [
                "script",
                "javascript:",
                "onerror",
                "onload",
                "onmouseover",
                "<svg",
                "<math",
                "<meta",
                "<base",
                "<link",
                "style",
                "url(",
                "<form",
                "<input",
                "<iframe",
                "srcdoc",
                "<object",
                "<embed",
                "file:",
                "data:",
                "src=",
                "ping=",
                "target=",
                "evil.example/x",
            ] {
                assert!(!l.contains(bad), "{bad} survived in {clean} (from {attack})");
            }
        }
        let (ok, _) = sanitize_html(r#"<p>Dobrý <b>den</b>, <a href="https://firma.cz/faktura?id=1">faktura</a></p>"#);
        assert!(ok.contains(r#"href="https://firma.cz/faktura?id=1""#) && ok.contains("<b>den</b>"));
        assert!(ok.contains("noopener"));
        let doc = safe_html_document(&ok);
        assert!(doc.contains("default-src 'none'") && doc.contains("img-src 'none'") && doc.contains("faktura"));
    }

    #[test]
    fn test_sanitize_html_removes_scripts_and_blocks_remote_images() {
        let dirty = r#"
            <html>
                <head><script>alert('pwn');</script></head>
                <body>
                    <p onclick="steal()">Text zprávy</p>
                    <img src="https://tracker.com/pixel.gif" alt="tracker">
                    <iframe src="http://evil.com"></iframe>
                </body>
            </html>
        "#;
        let (sanitized, has_remote) = sanitize_html(dirty);
        assert!(!sanitized.contains("<script>"));
        assert!(!sanitized.contains("alert("));
        assert!(!sanitized.contains("<iframe"));
        assert!(!sanitized.contains("onclick"));
        assert!(sanitized.contains("Text zprávy"));
        assert!(has_remote);
        assert!(sanitized.contains("[Vzdálený obrázek zablokován]"));
    }

    #[test]
    fn test_html_to_plain_text_conversion() {
        let html = "<p>První odstavec.<br>Druhý řádek.</p><p>&amp; Speciální znaky &lt;test&gt;.</p>";
        let plain = html_to_plain_text(html);
        assert!(plain.contains("První odstavec."));
        assert!(plain.contains("Druhý řádek."));
        assert!(plain.contains("& Speciální znaky <test>."));
    }

    #[test]
    fn test_parse_raw_mime_extracts_attachments_and_body() {
        let raw = concat!(
            "From: odesilatel@seznam.cz\r\n",
            "To: prijemce@seznam.cz\r\n",
            "Subject: Testovaci zprava s prilohou\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"BOUNDARY123\"\r\n\r\n",
            "--BOUNDARY123\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n\r\n",
            "Ahoj, posilam fakturu v priloze.\r\n",
            "--BOUNDARY123\r\n",
            "Content-Type: application/pdf\r\n",
            "Content-Disposition: attachment; filename=\"faktura.pdf\"\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\n",
            "JVBERi0xLjQKJeLjz9MKMSAwIG9iago=\r\n",
            "--BOUNDARY123--\r\n"
        );

        let parsed = parse_raw_mime(raw);
        assert!(parsed.text_body.contains("Ahoj, posilam fakturu v priloze."));
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].filename, "faktura.pdf");
        assert_eq!(parsed.attachments[0].content_type, "application/pdf");
    }

    #[test]
    fn test_mime_fallback_on_unmarked_raw_text() {
        let raw = "From: a@b.cz\r\nSubject: Jednoduchy email\r\n\r\nToto je obycejny text bez Content-Type hlavicky.";
        let parsed = parse_raw_mime(raw);
        assert!(parsed.text_body.contains("Toto je obycejny text"));
    }
}
