//! Sender authentication results (SPF, DKIM, DMARC) for the reading view
//! (specification §9.3, §28).
//!
//! EasyMail does not query DNS itself: the receiving mail server of the
//! user's own provider has already checked the message and recorded the result
//! in an `Authentication-Results` header (RFC 8601). Anybody can put such a
//! header into a message they send, so only a header whose authentication
//! service id belongs to the account's provider is used (and only the topmost
//! of those, the one added last). Without one, the result is "unknown", never
//! "failed".
//!
//! The results are domain-authentication signals: a pass says that the domain
//! in the sender address (DMARC) or a signing domain (DKIM) vouched for the
//! message, not that the message is safe or who wrote it. The texts say so.

use serde::Serialize;

/// One method's result, e.g. `spf=pass smtp.mailfrom=firma.cz`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MethodResult {
    pub result: String,
    /// The domain the result is about (SPF: envelope sender, DKIM: signing
    /// domain `header.d`, DMARC: `header.from`).
    pub domain: String,
}

/// What the reading view shows about the sender's authentication.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AuthSummary {
    /// `pass`, `fail`, `none` (nothing verified) or `unknown` (the provider
    /// recorded no result).
    pub verdict: String,
    pub authserv_id: String,
    pub from_domain: String,
    pub spf: Option<MethodResult>,
    pub dkim: Vec<MethodResult>,
    pub dmarc: Option<MethodResult>,
    /// Short Czech text for the preview header ("Odesílatel ověřen", ...).
    pub short_cs: String,
    /// Full Czech explanation for the reading window.
    pub text_cs: String,
}

/// Authentication service ids of the account's provider: the domain of the
/// IMAP server and of the address, plus the provider's own mail domains.
pub fn trusted_authserv_domains(imap_host: &str, email: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |d: &str| {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        if d.contains('.') && !out.contains(&d) {
            out.push(d);
        }
    };
    let base = |host: &str| {
        let labels: Vec<&str> = host.trim().trim_end_matches('.').split('.').filter(|l| !l.is_empty()).collect();
        if labels.len() >= 2 { labels[labels.len() - 2..].join(".") } else { String::new() }
    };
    let host_base = base(imap_host);
    let mail_domain = email.rsplit_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
    push(&host_base);
    push(&mail_domain);
    for d in [host_base.as_str(), mail_domain.to_ascii_lowercase().as_str()] {
        match d {
            "gmail.com" | "googlemail.com" | "google.com" => push("google.com"),
            "office365.com" | "outlook.com" | "hotmail.com" | "live.com" | "microsoft.com" => {
                push("outlook.com");
                push("office365.com");
                push("microsoft.com");
            }
            _ => {}
        }
    }
    out
}

fn domain_matches(id: &str, trusted: &[String]) -> bool {
    let id = id.trim().trim_end_matches('.').to_ascii_lowercase();
    trusted.iter().any(|d| id == *d || id.ends_with(&format!(".{d}")))
}

/// Text without RFC 5322 comments `( ... )`, which may contain anything.
fn strip_comments(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut depth = 0usize;
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            escaped = false;
            if depth == 0 {
                out.push(c);
            }
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn domain_of(value: &str) -> String {
    let v = value.trim().trim_matches('"').trim_matches(|c| c == '<' || c == '>');
    v.rsplit_once('@').map(|(_, d)| d).unwrap_or(v).trim_end_matches('>').trim().to_ascii_lowercase()
}

/// Domain of the `From:` address (`Jan <jan@firma.cz>` → `firma.cz`).
pub fn from_domain(from: &str) -> String {
    let addr = match (from.rfind('<'), from.rfind('>')) {
        (Some(a), Some(b)) if a < b => &from[a + 1..b],
        _ => from,
    };
    if addr.contains('@') { domain_of(addr) } else { String::new() }
}

/// `example.cz` is aligned with `mail.example.cz` and the other way round
/// (relaxed alignment, as DMARC uses by default).
fn aligned(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a == b || a.ends_with(&format!(".{b}")) || b.ends_with(&format!(".{a}")))
}

/// Parse one `Authentication-Results` value: authserv-id and the results.
fn parse_value(value: &str) -> (String, Option<MethodResult>, Vec<MethodResult>, Option<MethodResult>) {
    let clean = strip_comments(value);
    let mut parts = clean.split(';');
    let authserv_id = parts.next().unwrap_or("").split_whitespace().next().unwrap_or("").to_string();
    let (mut spf, mut dkim, mut dmarc) = (None, Vec::new(), None);
    for part in parts {
        let mut tokens = part.split_whitespace();
        let Some((method, result)) = tokens.next().and_then(|t| t.split_once('=')) else { continue };
        let method = method.trim().to_ascii_lowercase();
        let result = result.trim().to_ascii_lowercase();
        let props: Vec<(String, String)> = tokens
            .filter_map(|t| t.split_once('='))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let prop = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| props.iter().find(|(pk, _)| pk == k).map(|(_, v)| domain_of(v)))
                .unwrap_or_default()
        };
        match method.as_str() {
            "spf" if spf.is_none() => {
                spf = Some(MethodResult { result, domain: prop(&["smtp.mailfrom", "smtp.helo"]) });
            }
            "dkim" => dkim.push(MethodResult { result, domain: prop(&["header.d", "header.i"]) }),
            "dmarc" if dmarc.is_none() => dmarc = Some(MethodResult { result, domain: prop(&["header.from"]) }),
            _ => {}
        }
    }
    (authserv_id, spf, dkim, dmarc)
}

/// The sender authentication of a message, from its raw header block.
pub fn summarize(raw: &[u8], trusted: &[String]) -> AuthSummary {
    let headers = mailparse::parse_headers(raw).map(|(h, _)| h).unwrap_or_default();
    let from =
        headers.iter().find(|h| h.get_key().eq_ignore_ascii_case("From")).map(|h| h.get_value()).unwrap_or_default();
    let mut summary = AuthSummary { from_domain: from_domain(&from), ..Default::default() };
    // Topmost first: the provider's receiving server adds its header on top.
    let found = headers
        .iter()
        .filter(|h| h.get_key().eq_ignore_ascii_case("Authentication-Results"))
        .map(|h| parse_value(&h.get_value()))
        .find(|(id, ..)| domain_matches(id, trusted));
    let Some((authserv_id, spf, dkim, dmarc)) = found else {
        summary.verdict = "unknown".into();
        summary.short_cs = String::new();
        summary.text_cs = "Ověření odesílatele: server vašeho poskytovatele u této zprávy výsledek neuvedl.".into();
        return summary;
    };
    summary.authserv_id = authserv_id;
    summary.spf = spf;
    summary.dkim = dkim;
    summary.dmarc = dmarc;
    explain(&mut summary);
    summary
}

const NOT_SAFETY: &str = " Ověření potvrzuje jen doménu odesílatele, ne to, že je zpráva bezpečná, ani kdo ji napsal.";

fn explain(s: &mut AuthSummary) {
    let from = if s.from_domain.is_empty() { "odesílatele".to_string() } else { s.from_domain.clone() };
    let dkim_pass: Vec<&MethodResult> = s.dkim.iter().filter(|d| d.result == "pass").collect();
    let dkim_aligned = dkim_pass.iter().any(|d| aligned(&d.domain, &s.from_domain));
    let spf_aligned = s.spf.as_ref().is_some_and(|r| r.result == "pass" && aligned(&r.domain, &s.from_domain));
    let failed = |r: &str| matches!(r, "fail" | "softfail" | "permerror");
    let details = details_text(s);

    let (verdict, short, text) = match s.dmarc.as_ref().map(|d| d.result.as_str()) {
        Some("pass") => (
            "pass",
            "Odesílatel ověřen".to_string(),
            format!("Odesílatel ověřen: doména {from} potvrdila, že zprávu odeslala (DMARC).{NOT_SAFETY}"),
        ),
        Some(r) if failed(r) => (
            "fail",
            "POZOR: odesílatel neověřen".to_string(),
            format!(
                "Pozor: doména v adrese odesílatele ({from}) tuto zprávu nepotvrdila (DMARC selhal). \
                 Adresa odesílatele může být podvržená; neotvírejte odkazy ani přílohy, pokud zprávu nečekáte."
            ),
        ),
        _ if dkim_aligned || spf_aligned => (
            "pass",
            "Odesílatel ověřen".to_string(),
            format!(
                "Odesílatel ověřen: doména {from} zprávu {}.{NOT_SAFETY}",
                if dkim_aligned { "podepsala (DKIM)" } else { "odeslala ze svého serveru (SPF)" }
            ),
        ),
        _ if s.spf.as_ref().is_some_and(|r| failed(&r.result)) || s.dkim.iter().any(|d| failed(&d.result)) => (
            "fail",
            "POZOR: ověření odesílatele selhalo".to_string(),
            format!(
                "Pozor: ověření odesílatele se nezdařilo. Zpráva nemusí pocházet od domény {from}; \
                 buďte opatrní s odkazy a přílohami."
            ),
        ),
        _ => (
            "none",
            "Odesílatel neověřen".to_string(),
            match dkim_pass.first() {
                Some(d) => format!(
                    "Odesílatel neověřen: zprávu podepsala jiná doména ({}), ne doména odesílatele {from}. \
                     To je běžné u hromadných rozesílek; samo o sobě to neznamená podvrh.",
                    d.domain
                ),
                None => format!("Odesílatel neověřen: doména {from} ověření nepoužívá, nebo nemělo výsledek."),
            },
        ),
    };
    s.verdict = verdict.into();
    s.short_cs = short;
    s.text_cs = format!("{text} {details}").trim_end().to_string();
}

fn result_cs(r: &str) -> &'static str {
    match r {
        "pass" => "prošlo",
        "fail" => "selhalo",
        "softfail" => "slabé selhání",
        "neutral" => "bez výsledku",
        "none" => "nepoužito",
        "temperror" => "dočasná chyba",
        "permerror" => "chybné nastavení domény",
        "policy" => "odmítnuto pravidly",
        _ => "neznámý výsledek",
    }
}

/// `Podrobnosti: SPF prošlo (firma.cz), DKIM prošlo (firma.cz), DMARC prošlo.`
fn details_text(s: &AuthSummary) -> String {
    let mut parts = Vec::new();
    let with_domain = |name: &str, r: &MethodResult| {
        if r.domain.is_empty() {
            format!("{name} {}", result_cs(&r.result))
        } else {
            format!("{name} {} ({})", result_cs(&r.result), r.domain)
        }
    };
    if let Some(r) = &s.spf {
        parts.push(with_domain("SPF", r));
    }
    for r in &s.dkim {
        parts.push(with_domain("DKIM", r));
    }
    if let Some(r) = &s.dmarc {
        parts.push(with_domain("DMARC", r));
    }
    if parts.is_empty() { String::new() } else { format!("Podrobnosti: {}.", parts.join(", ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(headers: &str) -> Vec<u8> {
        format!("{headers}\r\nFrom: Eva <eva@firma.cz>\r\nSubject: x\r\n\r\nText\r\n").into_bytes()
    }

    fn gmail() -> Vec<String> {
        trusted_authserv_domains("imap.gmail.com", "jan@gmail.com")
    }

    #[test]
    fn trusted_ids_cover_the_provider() {
        assert_eq!(gmail(), vec!["gmail.com", "google.com"]);
        assert_eq!(trusted_authserv_domains("imap.seznam.cz", "jan@seznam.cz"), vec!["seznam.cz"]);
        let ms = trusted_authserv_domains("outlook.office365.com", "jan@firma.cz");
        assert!(ms.contains(&"office365.com".to_string()) && ms.contains(&"outlook.com".to_string()));
        assert!(ms.contains(&"firma.cz".to_string()));
    }

    #[test]
    fn dmarc_pass_from_the_provider_is_shown_with_the_caveat() {
        let raw = msg("Authentication-Results: mx.google.com;\r\n dkim=pass header.i=@firma.cz header.s=s1;\r\n \
                       spf=pass (google.com: domain of eva@firma.cz designates 1.2.3.4) smtp.mailfrom=eva@firma.cz;\r\n \
                       dmarc=pass (p=REJECT) header.from=firma.cz");
        let s = summarize(&raw, &gmail());
        assert_eq!(s.verdict, "pass");
        assert_eq!(s.authserv_id, "mx.google.com");
        assert_eq!(s.dmarc, Some(MethodResult { result: "pass".into(), domain: "firma.cz".into() }));
        assert_eq!(s.spf.as_ref().unwrap().domain, "firma.cz");
        assert_eq!(s.dkim[0].domain, "firma.cz");
        assert!(s.text_cs.contains("doména firma.cz potvrdila") && s.text_cs.contains("ne to, že je zpráva bezpečná"));
        assert!(s.text_cs.contains("SPF prošlo (firma.cz), DKIM prošlo (firma.cz), DMARC prošlo (firma.cz)"));
    }

    #[test]
    fn a_forged_header_from_the_sender_is_ignored() {
        // The attacker's own "pass" below; the provider's real result on top says fail.
        let raw = msg("Authentication-Results: mx.google.com; dmarc=fail header.from=firma.cz; spf=fail \
                       smtp.mailfrom=x@evil.example\r\nAuthentication-Results: evil.example; dmarc=pass");
        let s = summarize(&raw, &gmail());
        assert_eq!(s.verdict, "fail");
        assert!(s.short_cs.starts_with("POZOR") && s.text_cs.contains("může být podvržená"));
        // Only a header from someone else: unknown, never "verified".
        let only_forged = msg("Authentication-Results: mx.google.com.evil.example; dmarc=pass header.from=firma.cz");
        let s = summarize(&only_forged, &gmail());
        assert_eq!(s.verdict, "unknown");
        assert!(s.short_cs.is_empty() && s.text_cs.contains("neuvedl"));
    }

    #[test]
    fn without_dmarc_alignment_decides() {
        let aligned_dkim = msg("Authentication-Results: mx.seznam.cz; dkim=pass header.d=mail.firma.cz; spf=none");
        let s = summarize(&aligned_dkim, &trusted_authserv_domains("imap.seznam.cz", "jan@seznam.cz"));
        assert_eq!(s.verdict, "pass");
        assert!(s.text_cs.contains("podepsala (DKIM)"));

        let other = msg("Authentication-Results: mx.google.com; dkim=pass header.d=mailchimp.com; spf=neutral");
        let s = summarize(&other, &gmail());
        assert_eq!(s.verdict, "none");
        assert!(s.text_cs.contains("jiná doména (mailchimp.com)") && s.text_cs.contains("neznamená podvrh"));

        let failed = msg("Authentication-Results: mx.google.com; spf=softfail smtp.mailfrom=firma.cz");
        assert_eq!(summarize(&failed, &gmail()).verdict, "fail");
    }

    #[test]
    fn comments_and_odd_input_never_break_parsing() {
        let raw = msg(
            "Authentication-Results: mx.google.com (a; dmarc=pass) ;\r\n dmarc=fail (x (nested) y) header.from=firma.cz",
        );
        assert_eq!(summarize(&raw, &gmail()).dmarc.unwrap().result, "fail");
        assert_eq!(summarize(b"\xff\xfe garbage", &gmail()).verdict, "unknown");
        assert_eq!(from_domain("\"Eva\" <EVA@Firma.CZ>"), "firma.cz");
        assert_eq!(from_domain("bez adresy"), "");
    }
}
