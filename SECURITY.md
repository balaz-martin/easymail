# Security policy

## Supported versions

EasyMail 1.0 has not been released yet. There is no supported release yet; security
fixes go to the main branch only. Once 1.0 is released, this table will list the
supported versions.

| Version | Supported |
|---|---|
| 1.0 (not released yet) | Fixes on the main branch only |

## Reporting a vulnerability

Please report suspected vulnerabilities **privately** to the project owner,
Martin Baláž, not in a public issue. Include:

* the affected version or commit,
* what an attacker can do and under which conditions,
* steps or a minimal test case to reproduce it (synthetic data only).

**Never include real passwords, OAuth tokens, database keys or private e-mails**
in a report. If you accidentally exposed a secret, say so: the owner will
recommend rotating it.

A private reporting channel (address or form) will be published here before the
first public release.

## Scope

In scope: the Rust core and storage, the PyO3 facade, the wxPython UI, build and
packaging scripts. The threat model is in [docs/threat-model.md](docs/threat-model.md).

## Security principles that must never be weakened

* TLS certificate and host-name validation are always on; there is no plaintext mode.
* The database is always encrypted (SQLCipher); the key never comes from a mail password.
* Secrets live only in the OS credential store, never in files, logs or diagnostics.
* An OAuth failure never falls back to a password.
* Remote content is never loaded automatically; attachments are never executed.
* An SMTP send whose result is unknown is never retried automatically.
