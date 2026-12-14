# ADR 0017 — Gmail with a Google app password, next to OAuth

**Status:** Accepted
**Date:** 2026-12-14
**Decided by:** project owner (Martin Baláž), explicit decision
**Spec references:** §1, §8, §27.1, §27.6; deviates from "OAuth2 for Gmail
without password fallback" (CLAUDE.md §2, spec §27.1 table)

## Context

EasyMail's Google OAuth client is not verified by Google and stays in Testing
mode (ADR 0003): at most 100 listed test users, refresh tokens expire after
7 days, and verification of the restricted `https://mail.google.com/` scope
needs a paid annual security assessment that is not funded. Users outside the
test-user list could not use Gmail at all.

## Decision

The add-account wizard offers two Gmail choices:

1. **"Gmail nebo Google Workspace (přihlášení přes Google v prohlížeči)"** —
   OAuth as before; still the address-based suggestion for `gmail.com`.
2. **"Gmail nebo Google Workspace s heslem pro aplikace"** — a Google app
   password (16 letters, requires 2-Step Verification) over IMAP 993 and
   SMTP 465 with TLS, like the Czech presets.

Rules:

* This is a separate, explicit user choice, **not a fallback**: an OAuth
  failure never offers a password, and the OAuth dialog is unchanged.
* The account is stored as `provider: "google"`, `auth_method: "password"`;
  the password lives only in the OS credential store (ADR 0002). The core
  already decides authentication by `auth_method`, so no core path changed.
* Like the newer presets, the account is saved only after a successful
  incoming + outgoing login test. Spaces in the password (Google shows it in
  groups of four) are removed before it is sent to the core.
* A read-only, focusable field in the wizard explains how to create the app
  password (myaccount.google.com/apppasswords), that the normal Google
  password is rejected, that it can be revoked and that Workspace admins may
  forbid app passwords. A rejected login adds the same hint.
* The sign-in method of an existing account cannot be switched in the
  wizard (OAuth ↔ password); the user removes and re-adds the account, so no
  stale credential of the other kind is left in the OS store.
* The account manager shows such accounts as "Gmail (heslo pro aplikace)";
  "Přihlásit znovu" stays OAuth-only.

## Consequences

* Gmail works for any user with 2-Step Verification, without the 100-user
  limit and the weekly re-sign-in.
* Security trade-off accepted by the owner: an app password grants full
  mailbox access until revoked and is not scoped to EasyMail; it is
  protected the same way as other passwords (OS credential store, TLS with
  certificate validation, never logged).
* Google may restrict app passwords in the future; then only the OAuth
  choice remains.
