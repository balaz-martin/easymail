# ADR 0003 — OAuth2 for Gmail / Google Workspace and Outlook.com / Microsoft 365

**Status:** Accepted for Stage 4; requires the owner's client registrations before release
**Date:** 2026-11-17
**Spec references:** §1, §8, §11.3, §16, §27.1, §27.2, §27.6

## Decision

* `easymail-core::oauth` implements Authorization Code + PKCE (S256) with `state`
  and OIDC `nonce`. Sign-in happens in the system browser (Python `webbrowser`
  opens the URL produced by the core); the core listens on a one-shot loopback
  redirect `http://127.0.0.1:<random port>/oauth2/callback`. Requests on other
  paths or with a non-matching `state` are answered with 404/400 and ignored, so
  another local process cannot abort the attempt.
* Only one attempt runs at a time (`already_in_progress`); cancellation and the
  timeout (300 s) are distinct states. Every failure maps to a distinct state
  (`denied`, `admin_required`, `consent_required`, `interaction_required`,
  `invalid_callback`, `configuration_error`, `token_exchange_failed`,
  `invalid_identity`, `reauth_required`, `network_error`, `token_storage_error`,
  `not_configured`). No state ever leads to password authentication.
* Identity: the ID token is received directly from the token endpoint over
  TLS-validated HTTPS (`ureq` + `native-tls`, `https://` enforced, no redirects),
  so per OIDC Core §3.1.3.7 (6) TLS server validation stands in for the JWT
  signature check. `iss`, `aud`, `exp`, `nonce` and (Google) `email_verified`
  are always validated. A different authorized address requires explicit
  confirmation (`oauth.identity_mismatch` → `oauth.confirm_identity`); the
  account is then identified by the authorized address.
* Tokens: the refresh token (with provider and address) is stored only in the
  OS credential store under `easymail:account:<id>:oauth`, verified by read-back.
  Access tokens live in memory until expiry; rotated refresh tokens are stored
  back. Account removal deletes local tokens (remote consent is not revoked).
* Re-authentication ("Přihlásit znovu" in the account manager) calls
  `oauth.start` with `account_id`. If a different mailbox signs in, the attempt
  fails with `wrong_account` and the existing grant is left untouched; another
  account's tokens can never be attached to an existing account. A failed
  refresh or a token rejected by IMAP emits `account.reauth_required` (instead
  of silently skipping the account during sync); the UI marks the account
  "Vyžaduje nové přihlášení".
* IMAP `AUTHENTICATE XOAUTH2` and SMTP `AUTH XOAUTH2` via `MailAuth::XOAuth2`.
  An OAuth account has no code path to `LOGIN`/`AUTH LOGIN`; a rejected token
  yields `TOKEN_EXPIRED` / `oauth.reauth_required`.

## Scopes (minimum that IMAP/SMTP allow)

| Provider | Scopes | Note |
|-|-|-|
| Google | `openid email https://mail.google.com/` | Google offers no narrower scope for IMAP/SMTP; it covers the mailbox (read, send, delete), not Drive/Contacts. It is a *restricted* scope: public release needs Google verification. |
| Microsoft | `openid email offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send` | Tenant `common` by default (personal + work/school). |

The Czech permission texts shown in the dialog are in `ProviderProfile::permissions_description_cs`.

## Google verification: testing mode for up to 100 users (2026-12-14)

The restricted `https://mail.google.com/` scope needs Google's verification
(including a security assessment) before the app may serve more than 100
users. Until then the Google client runs in **Testing** publishing status:

* Only test users listed in Google Cloud Console → *Google Auth Platform* →
  *Audience* → *Test users* can sign in (max 100). Anyone else gets
  "Access blocked / Error 403: access_denied" on Google's page, which never
  redirects back; the attempt ends by timeout, whose message then names this
  cause.
* Google shows "Google hasn't verified this app" before consent. The sign-in
  dialog explains this screen and the consent checkbox in advance (read-only
  field "Upozornění před přihlášením") and asks once per dialog whether to
  continue (Ano/Ne). Declining starts nothing.
* Google expires refresh tokens of Testing apps after 7 days; the existing
  `reauth_required` path ("Přihlásit znovu") handles it, and the notice says so.
* Google's granular consent lets the user leave the Gmail checkbox unticked
  and still returns a code. The core compares the token response `scope`
  with the requested mail scopes and fails with `scope_not_granted` before
  anything is stored (Google only; Microsoft has no per-scope consent).

The build setting `EASYMAIL_OAUTH_GOOGLE_PUBLISHING_STATUS` (`testing` —
default, also for unknown values —, `unverified`, `verified`) is compiled in
like the client ID and reported by `oauth.providers` as `publishing_status`.
After Google verification, set it to `verified` and the notice disappears.

### Managing test users (owner procedure)

* Only principals of the Google Cloud project (Owner/Editor) can change the
  test-user list. A mailbox owner cannot add themselves, and Google offers no
  "request access" button: an unlisted account only sees "Access blocked".
  Do not make users project Editors so they can add themselves — that would
  also let them change the client registration.
* Users ask for access through the publisher's public contact (GitHub issues,
  stated in the in-app help, section Účty). The address in such a request is
  public.
* To add: Google Cloud Console → *Google Auth Platform* → *Audience* →
  *Test users* → *Add users*. Effective immediately; no rebuild or new
  release is needed.
* To remove: delete the address from the same list. The account can no longer
  sign in, and EasyMail reports `reauth_required` once its grant expires.
* Owner decision 2026-12-14: Google stays in **Testing** for now; the paid
  security assessment (CASA) needed for verification of the restricted
  scope is not funded yet. Users outside the test-user list can choose Gmail
  with a Google app password instead (ADR 0017) — a separate wizard choice,
  never a fallback after an OAuth failure.

## Client registration (owner action required)

Client IDs are part of the build/release configuration (§27.6) and are read at
compile time from:

* `EASYMAIL_OAUTH_GOOGLE_CLIENT_ID`, optional `EASYMAIL_OAUTH_GOOGLE_CLIENT_SECRET`
  (Google "Desktop app" clients; the secret is not confidential by design),
* `EASYMAIL_OAUTH_MICROSOFT_CLIENT_ID`, optional `EASYMAIL_OAUTH_MICROSOFT_TENANT`
  (public client, redirect `http://127.0.0.1` / loopback, no secret).

Debug builds also read them at runtime for development. Without a registration
the dialog states that OAuth is not available in this build; no password is
offered. **No registrations exist yet** — the flow is verified end-to-end only
against a local fake authorization server and token endpoint.
