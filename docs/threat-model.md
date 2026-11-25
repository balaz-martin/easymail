# Threat model

Normative source: specification §17.

## Assets

Account credentials and OAuth tokens · database key · local database and
backups · message bodies and attachments · contacts · outgoing mail · update channel.

## Threats, controls and residual risks

| Threat | Controls in place | Residual risk / open work |
|---|---|---|
| Network attacker (MITM) | TLS with certificate and host-name validation for IMAP, POP3 and SMTP; no downgrade. An unencrypted connection only for a server the user explicitly set to "Bez šifrování" after a warning (ADR 0011, for testing); the core refuses it without that confirmation and never for OAuth accounts. Integration tests prove that an untrusted certificate and a wrong host name are refused | Depends on the OS trust store. The extra test CA can be trusted only in builds with the `integration-tests` feature |
| Phishing links | Link list shows the real destination; checks for text/destination mismatch, IP hosts, Punycode/mixed scripts, suspicious schemes; confirmation before opening suspicious links; copying copies the real destination | Heuristics, not a guarantee; SPF/DKIM/DMARC are not evaluated yet |
| Malicious MIME / attachments | Plain text by default; HTML only in the experimental opt-in view (ADR 0010: allowlist sanitizer, no-load CSP, all navigation vetoed); no remote content; nesting and size limits; attachments never executed; file names sanitised (no path traversal); EML/MBOX/vCard size limits; malformed input never crashes or aborts imports | Archive bombs are irrelevant while archives are never unpacked |
| Stolen device | SQLCipher encryption of all local data and backups; key only in the OS credential store | An unlocked user session gives access, as for any desktop app |
| Malware running as the user | OS credential store; no secrets in files | Can read the credential store like the user; out of scope |
| Log / diagnostics leakage | Structured logs record only event types, states, codes and counts (an allow-list of fields); keys that look like secrets or message metadata are rejected; addresses are shortened; the diagnostic report contains no account names and is shown in full before it is saved; nothing is sent automatically | Host names of the mail servers are part of the report (needed for support) |
| Duplicate or lost mail | Durable outbox; `DELIVERY_UNKNOWN` never retried automatically; server-first message operations; expunge never removes other messages | — |
| Accidental data loss | Confirmations for permanent delete and empty Trash; folders removed only after a complete LIST and reported; renamed folders keep their cache; verified backup before database maintenance | — |
| Compromised dependency | Pinned lockfiles (Python with hashes, releases at least 14 days old); `cargo audit` and `pip-audit` in `scripts/check.ps1 -Audit` | No CI service yet, so the audit runs only when started; unmaintained crates: `chrono`, Linux `zbus`/`zvariant` |
| Compromised update | No auto-update exists; installer and its binaries are signed by the build script when a certificate is configured | No trusted certificate yet: current installers are unsigned pre-releases |

## Rules that must not be weakened

See [SECURITY.md](../SECURITY.md#security-principles-that-must-never-be-weakened).
