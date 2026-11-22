# 0006 — Rust edition 2024 and PyO3 0.29

* Status: accepted (project owner, 2026-11-21)
* Specification: §2 (Rust 2024, PyO3/Maturin)

## Context

The specification requires Rust 2024; the workspace used edition 2021 with a
note to migrate later. PyO3 0.22 generates code that edition 2024 warns about
(`unsafe_op_in_unsafe_fn`), and `cargo fix --edition` cannot rewrite macro output.

## Decision

* `edition = "2024"` for the whole workspace (Rust 1.85 or newer).
* PyO3 upgraded from 0.22 to 0.29.3 instead of silencing the lint. The facade
  uses little of its API; the changes were `allow_threads` → `detach`,
  `with_gil` → `attach`, `value_bound` → `value`, and an explicit
  `#[pyclass(skip_from_py_object)]` on the event DTO (it is never extracted from Python).
* Tests no longer change environment variables (`std::env::set_var` is
  `unsafe` in edition 2024 because other test threads may read the
  environment): they pass an in-memory database path and secret store instead.
  This also stops `CoreConfig::default()` in tests from creating the real data
  directory.

## Consequences

* All Rust, integration and Python tests pass unchanged in behaviour.
* Drop-order changes of edition 2024 (temporaries in tail expressions) were
  reviewed where the migration flagged them; none changes behaviour.
* Python 3.12 stays the tested version; newer Python versions need their own test run.
