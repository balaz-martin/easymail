# 0011 — POP3 and unencrypted connections for testing (exception to §251)

* Status: accepted by the project owner, 2026-11-25, as a recorded
  **exception** to the specification
* Specification: §251 ("Manual setup provides IMAP and SMTP … Unencrypted
  connections are not allowed"), §202 / §456 ("TLS and certificate/hostname
  validation are mandatory; no silent downgrade"), §35 (accounts are IMAP +
  SMTP; POP3 is not in scope)
* Owner's reasons: testing old mail servers in a local network

## Decision

1. **POP3 / POP3S** as an incoming protocol of a manually set up account
   ("Typ příchozího serveru": IMAP, the default, or POP3). Mode **keep on
   server**: headers of new messages are downloaded into the local Inbox
   (`TOP n 0`), a body when the message is opened (`RETR`). EasyMail never
   sends `DELE`. Deleting or flagging a message changes only the local copy;
   moving between folders and server folder management are refused with
   `pop3.no_server_folders`. No IMAP IDLE (new mail with the periodic sync).
   Gmail / Microsoft 365 (OAuth) accounts stay IMAP only.
2. **No encryption** ("Bez šifrování (nedoporučujeme, jen pro testování)")
   as a third security mode next to SSL/TLS and STARTTLS, for the incoming
   (IMAP or POP3) and the outgoing (SMTP) server, for any host.

## Protection

* Never a default, never chosen by autodiscovery or provider profiles, never
  a fallback: a TLS or STARTTLS account whose handshake fails or whose server
  refuses STARTTLS/STLS stays failed, without sending credentials.
* Only the exact stored value `plaintext` means unencrypted
  (`MailSecurity::Plaintext`); missing, unknown or legacy values such as
  `none` keep meaning an encrypted connection.
* Choosing it asks first, with "Ne" as the default: the dialog says that the
  password and all mail travel readable and can be read or changed by anyone
  on the network, and that EasyMail cannot verify the server. "Ne" restores
  the previous mode. The dialog and the account editor show a lasting warning.
* The core accepts it only together with the confirmation: `account.create`,
  `account.update` (when a server becomes unencrypted) and `account.test`
  refuse `plaintext` without `allow_plaintext: true`
  (`account.plaintext_not_confirmed`, nothing is sent). An account loaded from
  the database carries the confirmation it was stored with. OAuth accounts are
  never unencrypted (`account.plaintext_oauth_refused`).
* When TLS is used, certificate and host-name validation stay mandatory.

## POP3 message identity

The server's `UIDL` identifies a message. Each new UIDL gets the next local
number (`uid`, above every stored one, oldest first), in a local folder with
UIDVALIDITY 1, so every other part of EasyMail treats the message like any
cached message. The UIDL is stored in the message's envelope (`pop3_uidl`)
and handed back to the core on every sync (`known…inbox.uidls`) and with a
body request. A server without UIDL is refused (`pop3.uidl_unsupported`),
because keep-on-server would download everything again on each sync.
A message deleted on the server by another program stays in the local Inbox;
opening its body then reports `pop3.message_gone`.

## Consequences

* Release notes and the user guide say that both features are for testing
  and that unencrypted connections are not recommended.
* Threat model: an unencrypted account is exposed to network attackers by
  the user's explicit choice; the remaining accounts are not affected.
