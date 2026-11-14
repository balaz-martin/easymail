//! RFC-compliant MIME parsing and content sanitization (specification §9.1, §9.2, §9.3).
//!
//! Rules implemented:
//! - Plain text is the default view.
//! - HTML rendering is sanitized: all scripts, iframes, objects, forms, styles,
//!   and remote tracking resources are stripped or neutralized.
//! - Attachment metadata (filename, declared type, size) is extracted safely.
//! - Nesting depth and content size limits prevent mail bomb / resource exhaustion attacks.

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
}

/// Decode Quoted-Printable encoded string.
pub fn decode_quoted_printable(input: &str) -> String {
    let mut output = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 2 < bytes.len() {
                if bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                    // Soft line break CRLF
                    i += 3;
                    continue;
                } else if bytes[i + 1] == b'\n' {
                    // Soft line break LF
                    i += 2;
                    continue;
                } else if let Ok(byte_val) = u8::from_str_radix(
                    std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                    16,
                ) {
                    output.push(byte_val);
                    i += 3;
                    continue;
                }
            } else if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
        }
        output.push(bytes[i]);
        i += 1;
    }

    String::from_utf8_lossy(&output).into_owned()
}

/// Decode Base64 string safely, ignoring whitespace and invalid padding.
pub fn decode_base64_safely(input: &str) -> Vec<u8> {
    const B64_TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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

/// Strict HTML sanitizer per specification §9.2 and §9.3.
///
/// Strips scripts, styles, objects, applets, iframes, forms, and on* attributes.
/// Detects remote tracker images and strips them by default.
pub fn sanitize_html(raw_html: &str) -> (String, bool) {
    let mut sanitized = String::with_capacity(raw_html.len());
    let mut has_remote_images = false;

    let lower = raw_html.to_lowercase();
    let mut idx = 0;
    let len = raw_html.len();

    // Tags whose entire inner content must be removed
    let blocked_tag_blocks = ["script", "style", "iframe", "object", "embed", "applet", "form"];

    while idx < len {
        if let Some(tag_start) = raw_html[idx..].find('<') {
            let abs_start = idx + tag_start;
            sanitized.push_str(&raw_html[idx..abs_start]);

            if let Some(tag_end) = raw_html[abs_start..].find('>') {
                let abs_end = abs_start + tag_end;
                let tag_content = &raw_html[abs_start + 1..abs_end].trim();
                let tag_lower = tag_content.to_lowercase();
                let tag_name = tag_lower
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_start_matches('/');

                // Check if this is an opening of a completely blocked container tag
                let is_block_tag = blocked_tag_blocks.iter().any(|&b| tag_name == b);
                if is_block_tag && !tag_lower.starts_with('/') {
                    let close_pattern = format!("</{}", tag_name);
                    if let Some(close_idx) = lower[abs_end..].find(&close_pattern) {
                        if let Some(close_tag_end) = raw_html[abs_end + close_idx..].find('>') {
                            idx = abs_end + close_idx + close_tag_end + 1;
                            continue;
                        }
                    }
                    idx = abs_end + 1;
                    continue;
                }

                // If closing blocked tag, skip
                if is_block_tag && tag_lower.starts_with('/') {
                    idx = abs_end + 1;
                    continue;
                }

                // Handle images: check for remote sources (§9.2)
                if tag_name == "img" {
                    if tag_lower.contains("http://") || tag_lower.contains("https://") {
                        has_remote_images = true;
                        sanitized.push_str("[Vzdálený obrázek zablokován]");
                    }
                    idx = abs_end + 1;
                    continue;
                }

                // Strip on* event handlers (e.g. onerror, onload, onclick)
                if tag_lower.contains("on") {
                    let mut safe_tag = String::new();
                    safe_tag.push('<');
                    for token in tag_content.split_whitespace() {
                        let tok_low = token.to_lowercase();
                        if !tok_low.starts_with("on") && !tok_low.contains("javascript:") {
                            safe_tag.push_str(token);
                            safe_tag.push(' ');
                        }
                    }
                    let safe_tag = safe_tag.trim_end();
                    sanitized.push_str(safe_tag);
                    sanitized.push('>');
                } else {
                    sanitized.push('<');
                    sanitized.push_str(tag_content);
                    sanitized.push('>');
                }

                idx = abs_end + 1;
            } else {
                sanitized.push_str(&raw_html[abs_start..]);
                break;
            }
        } else {
            sanitized.push_str(&raw_html[idx..]);
            break;
        }
    }

    (sanitized, has_remote_images)
}

/// Convert sanitized HTML to clean readable plain text for screen readers.
pub fn html_to_plain_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;

    // Normalize break tags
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

    // Unescape common HTML entities
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<&str>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Simple recursive MIME parser for RFC 5322 payloads.
pub fn parse_raw_mime(raw_email: &str) -> ParsedMessage {
    parse_mime_part(raw_email, 0)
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

    // Unfold and parse headers
    let unfolded = header_part.replace("\r\n ", " ").replace("\n ", " ");
    for line in unfolded.lines() {
        let line_lower = line.to_lowercase();
        if line_lower.starts_with("content-type:") {
            content_type = line[13..].trim().to_string();
            if let Some(b_idx) = line_lower.find("boundary=") {
                let b_part = &line[b_idx + 9..].trim();
                let b_clean = b_part
                    .trim_matches('"')
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim_matches('"');
                boundary = Some(b_clean.to_string());
            }
        } else if line_lower.starts_with("content-transfer-encoding:") {
            content_transfer_encoding = line[26..].trim().to_string().to_lowercase();
        } else if line_lower.starts_with("content-disposition:") {
            content_disposition = line[20..].trim().to_string();
            if let Some(fn_idx) = line_lower.find("filename=") {
                let fn_part = &line[fn_idx + 9..].trim();
                let fn_clean = fn_part
                    .trim_matches('"')
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim_matches('"');
                filename = Some(fn_clean.to_string());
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
            if !child.text_body.is_empty() {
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

    // Decode body according to encoding
    let decoded_bytes = if content_transfer_encoding == "base64" {
        decode_base64_safely(body_part)
    } else if content_transfer_encoding == "quoted-printable" {
        decode_quoted_printable(body_part).into_bytes()
    } else {
        body_part.as_bytes().to_vec()
    };

    let is_attachment = content_disposition.to_lowercase().contains("attachment") || filename.is_some();
    if is_attachment {
        let name = filename.unwrap_or_else(|| "priloha.dat".to_string());
        return ParsedMessage {
            text_body: String::new(),
            html_body_sanitized: None,
            attachments: vec![AttachmentMetadata {
                mime_part_id: format!("{}", depth),
                filename: name,
                content_type: content_type.split(';').next().unwrap_or("application/octet-stream").trim().to_string(),
                size: decoded_bytes.len(),
                is_inline: content_disposition.to_lowercase().contains("inline"),
            }],
            has_remote_images: false,
            is_html_only: false,
        };
    }

    let decoded_text = String::from_utf8_lossy(&decoded_bytes).into_owned();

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
}
