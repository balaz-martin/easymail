# 0012 — Export and import of account settings

* Status: accepted by the project owner, 2026-11-28
* Specification: §15 (import/export: analyse first, summary, no overwrite
  without confirmation, warn about unencrypted exports, malformed items never
  abort the import), §5.2 / §8 (secrets only in the OS credential store,
  OAuth without password fallback), ADR 0011 (unencrypted connections). The
  specification lists EML, MBOX and VCF; account settings are an addition.
* Owner's reason: moving the accounts to another computer (e.g. from Windows
  to Linux) without setting every server up again

## Decision

1. **Settings only, never secrets.** The file holds, per account: name,
   address, provider, sign-in method (`password` / `oauth2`), incoming
   protocol, incoming and outgoing host, port and transport security, login
   name. It never holds a password, an OAuth token, the database key or any
   message data. After the import the user enters the password (at once or
   later in Správa účtů → Upravit); Gmail / Microsoft 365 accounts sign in
   again in the browser (Přihlásit znovu). Encrypting passwords with a
   passphrase was considered and not taken: it adds cryptography and a
   secret in a file for little gain.
2. **Only EasyMail's own format.** JSON, UTF-8:

   ```json
   {
     "format": "easymail-accounts",
     "version": 1,
     "created_at": "2026-11-28T10:00:00+00:00",
     "application": "EasyMail 1.0.0",
     "note": "…",
     "accounts": [
       { "display_name": "Jan Novák", "email_address": "jan@example.cz",
         "provider": "custom", "auth_method": "password", "incoming_protocol": "imap",
         "imap_host": "imap.example.cz", "imap_port": 993, "imap_tls": "ssl_tls",
         "smtp_host": "smtp.example.cz", "smtp_port": 465, "smtp_tls": "ssl_tls",
         "username": "jan" }
     ]
   }
   ```

   `*_tls` is `ssl_tls`, `starttls` or `plaintext`. Unknown fields are
   ignored (forward compatibility within version 1); a higher `version` is
   refused with "created by a newer EasyMail". Importing from other clients
   (Thunderbird) is not part of this decision.
3. **Import = preview, then the normal account commands.** The Rust core
   (`easymail_core::account_transfer`) parses and validates the file and
   compares it with the existing accounts by address (case-insensitive):

   | Status | Meaning | Importable |
   |---|---|---|
   | new | no account with this address | yes |
   | changed | same address, other settings (for OAuth accounts only the name counts) | yes; overwriting is confirmed once more |
   | unchanged | same settings | not importable |
   | conflict | same address, other sign-in method or provider | not importable; remove the account first |
   | duplicate | the address appears earlier in the file | not importable |
   | invalid | the entry fails validation (reason shown) | not importable |

   The chosen entries are applied with `account.create` / `account.update`,
   so a password entered during the import goes only to the OS credential
   store, and unencrypted servers need the same explicit confirmation as in
   the account wizard (`allow_plaintext`, ADR 0011). An unencrypted entry
   without confirmation is skipped. Stored mail and passwords of a changed
   account stay.

4. **What is chosen is what is used.** In the export list and the import
   preview the ticked rows are used; when no row is ticked, the row under the
   cursor is used. Nothing is ticked in advance, except the account selected
   in Správa účtů when the export starts there. A line under the list and the
   default button's name say which accounts will be exported or imported, and
   the import asks once more with the list. (2026-11-28: before, every account
   was ticked by default and the cursor row was ignored, so moving to an
   account and pressing Enter exported all accounts, the first one in front.)

## Protection

* Limits: at most 1 MiB and 500 accounts per file. Validation per entry:
  e-mail address, host names (RFC 1123 labels or IP literals), ports 1–65535,
  known security values, providers and sign-in methods, no control characters
  in names; OAuth only for Gmail / Microsoft 365, over IMAP, never unencrypted.
* A file that carries a password or token anyway (any field whose name
  contains `password`, `passwd`, `secret`, `token` or `credential`, written by
  another tool or by hand) is accepted, the value is never read or used, and
  the preview says "heslo ze souboru nebylo načteno".
* The export dialog and the Import a export dialog say that the file is not
  encrypted and contains addresses and server names but no passwords.
* Export writes atomically (temporary file, then rename).

## Consequences

* New core module `account_transfer`, PyO3 methods `export_accounts` and
  `analyze_accounts_file`, UI module `ui/account_transfer.py`; entry points in
  Soubor → Import a export and in Správa účtů (Exportovat účty, Importovat účty).
* Signatures, rules, settings and folder choices are not part of the file.
