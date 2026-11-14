# ADR 0001 — Storage crate boundary and migration registry location

**Status:** Accepted (Stage 1 slice A)
**Date:** To be recorded at commit time.
**Spec references:** §3.1, §4.1, §5.6, §20, §30.4

## Context

The specification assigns schema migrations and the repository layer to the
storage layer (`easymail-storage`), not to the application core. The initial
Stage 1 slice placed the migration registry (`schema_migrations` DDL,
`Migration`, `validate_registry`, `plan_migrations`) inside `easymail-core`
because no storage crate existed yet.

## Decision

Create `crates/easymail-storage` and move the migration registry and planning
logic there unchanged, including its eight tests. `easymail-core` no longer
owns any DDL.

The crate intentionally has no external dependencies in slice A. SQLCipher,
FTS5, backup/restore and key-store integration are added only after:

1. the schema contract is approved by the owner (§30.4),
2. dependency versions are selected, verified with prototypes and pinned (§1),
3. the Stage 0 feasibility gates for encryption, backup/restore and
   accessibility pass (§21).

## Consequences

- Positive: responsibility boundaries match §3.1; the repository layer can be
  tested without pulling core runtime dependencies.
- Negative: one more workspace member; consumers must import
  `easymail_storage::migrations`.
- Neutral: no behavior change; the eight existing migration tests move verbatim.

## Open decisions (owner required, §30.4)

- Rust edition 2021 vs. the "Rust 2024" baseline in §1.
- SQLCipher driver and build variant (system vs. bundled) and its pinned version.
- CSPRNG crate for `generate_database_key` (replaces the UUID-based prototype).
- OS credential store backends (Windows Credential Manager/DPAPI, Linux Secret
  Service) and their pins.
- Fail-safe behavior when the OS credential store is unavailable (§5.4):
  proposed fail-closed at startup with `STORAGE_LOCKED`, never a plaintext
  fallback.
- Schema contract approval before any table DDL beyond `schema_migrations`.
