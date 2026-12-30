# AGENTS.md - kalnor

Rust core of the Kalnor harness (CLI, web workspace, runners, providers,
sandbox, broker, task chains, router, ledger, knowledge base, and hooks).

## Mandatory Architecture & Code Rules

- Authoritative architecture and layering rules live in `docs/architektur.md`.
  Strictly follow the layer order and `[workspace.dependencies]` in `Cargo.toml`
  (no cycles, no upward dependencies; enforced by
  `cargo test -p kalnor --test architektur`).
- Synchronous core. `axum` is allowed only in `crates/kalnor/src/web/`.
  `tokio` is allowed there and only at the two platform boundaries (desktop MCP
  and D-Bus secret proxy) per `docs/architektur.md` and
  `crates/kalnor/tests/architektur.rs`.
- No `unwrap()` or `expect()` outside `#[cfg(test)]`.
- No `unsafe` without a documented, tested exception in `docs/architektur.md`.
- No floating-point numbers in protocol or ledger numeric fields (store
  micro-USD, tokens, permille, and milliseconds as integers; represent unknown
  values as `Wert::Unbekannt` / `"unknown"`, never `0` or `null`).
- Keep contract schemas under `schemas/` (JSON Schema Draft 2020-12) and Rust
  types synchronized via conformance tests under `testdata/`.
- Code-only repository: personal knowledge, dailies, and notes belong in the
  configured knowledge repo; secrets belong in `~/.config/kalnor/secrets/` (`0600`).

## Language & Localization Convention

- Follow `CONTRIBUTING.md`: all **new** code, identifiers, comments, docstrings,
  error messages, CLI output, HTTP routes, JSON fields, and Conventional Commit
  titles must be in **English** (ASCII for code, identifiers, and commits).
- All user-facing UI texts (Web workspace and Desktop shell) must ship with
  both English (default) and German (`en` + `de`) translations in the same PR.
- Do not introduce new German code identifiers or non-ASCII umlauts in `.rs`
  comments/code; existing legacy German internal names are migrated incrementally.

## Required Checks Before Merge

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --workspace --lib --bins -- -D warnings -D missing_docs -D clippy::missing_errors_doc -D clippy::too_many_lines -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic
python3 scripts/lint_ratchet.py
python3 scripts/icons-check.py
cargo test
```

Web workspace (`crates/kalnor/src/web/`): strict CSP, no inline styles or
inline scripts, DOM text via `textContent` only (`cargo test --test web`).
