\# EasyMail 3.0 — Claude Code Operating Contract \& Project Memory



\## 1. Source of Truth (Hierarchy)

1\. `EasyMail\_Aider\_AI\_Implementation\_Specification.md` (Normative binding specification — READ THIS FIRST).

2\. Explicit, recorded decisions from the project owner (Martin Baláž).

3\. Existing architecture and code (only where it does not conflict with 1–2).



If you find any discrepancy between existing code from previous sessions and `EasyMail\_Aider\_AI\_Implementation\_Specification.md`, STOP and report it. Do not silently reinterpret requirements.



\## 2. Architecture \& Closed Decisions (Non-Negotiable)

\- \*\*Target Platforms:\*\* Windows 11 x64, Linux x86-64 (Ubuntu 24.04 LTS, Fedora).

\- \*\*UI Layer (Python 3.12+ / wxPython Phoenix):\*\* Presentation ONLY. All wx operations MUST run on the GUI thread. Never access SQL, IMAP, SMTP, MIME parsing, or crypto from Python. UI language is Czech (`cs-CZ`).

\- \*\*Core Layer (Rust 2024 / Tokio):\*\* Single long-lived Tokio runtime owned by the backend manager. Owns domain logic, accounts, folders, messages, sync, outbox, search, rules, network, MIME, and storage.

\- \*\*FFI Boundary (PyO3 / Maturin):\*\* Narrow, versioned facade (`EasyMailCore`: `start`, `execute`, `cancel`, `poll\_events`, `query`, `shutdown`). Transfers DTOs only. Never block the GUI thread (> 50 ms limit).

\- \*\*Database:\*\* Mandatory SQLCipher encryption + FTS5 inside the encrypted DB. Random key stored in OS credential store (Windows Credential Manager/DPAPI or Linux Secret Service). Never derive DB keys from email passwords.

\- \*\*Accessibility:\*\* Mandatory 1st-class support for NVDA, JAWS, Narrator, Orca, and refreshable Braille displays. Every control requires proper name, role, value, state, and tab order. Single-letter shortcuts disabled by default.

\- \*\*Protocols \& Security:\*\* TLS validation mandatory (no downgrade). Durable SMTP outbox (`DELIVERY\_UNKNOWN` after DATA timeout must NEVER auto-retry). Plain text body by default; no automatic remote images/content; OAuth2 (PKCE, system browser) for Gmail/M365 without password fallback.



\## 3. Workflow \& Incremental Implementation Policy

\- \*\*Inspect before editing:\*\* Check Git status, directory tree, existing crates, Python packages, and tests.

\- \*\*Small vertical slices:\*\* State intended files, behavior, and acceptance tests BEFORE making changes.

\- \*\*No mocks as features:\*\* Never implement a feature only as a dead menu item or mock. Complete Rust backend, persistence, PyO3 DTOs, wxPython UI, accessibility, error handling, and tests.

\- \*\*Testing:\*\* Run relevant Rust (`cargo test`) and Python (`pytest`) tests after every change. Never claim a test passed without executing it and observing the output.

\- \*\*Git discipline:\*\* Do NOT commit, push, tag, or release unless explicitly instructed by the project owner. Ignore `.aider\*` files.



\## 4. Required Completion Report Format

At the end of every task, provide a structured summary:

1\. \*\*Implemented:\*\* Exact behavior added or changed.

2\. \*\*Files changed:\*\* Paths and purpose.

3\. \*\*Tests run:\*\* Exact commands and observed results.

4\. \*\*Not tested:\*\* Anything that could not be verified and why.

5\. \*\*Security/accessibility impact:\*\* Relevant review and remaining risks.

6\. \*\*Known limitations:\*\* Incomplete work, assumptions, and follow-up tasks.

7\. \*\*Next step:\*\* One small, concrete recommendation.

