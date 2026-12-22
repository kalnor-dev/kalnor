# Contributing to Kalnor

Thank you for your interest in contributing to Kalnor!

## Prerequisites & Local Checks

Before opening a pull request, please ensure the following checks pass from the repository root:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

For changes touching `desktop-shell/`:

```sh
node --test desktop-shell/*.test.js
```

## Architecture & Code Rules

Please read [docs/architektur.md](docs/architektur.md) and [AGENTS.md](AGENTS.md) before modifying core crates:

- **Strict crate layering:** Follow the dependency order in `Cargo.toml` (no cycles, no upward dependencies).
- **Synchronous core:** `axum` is restricted to `crates/kalnor/src/web/`; `tokio` is restricted to the web layer and the async desktop/D-Bus boundaries.
- **No `unwrap()` or `expect()`** outside `#[cfg(test)]`.
- **No `unsafe`** outside explicitly documented and tested FFI boundaries.
- **No floating-point numbers** in protocol or ledger numeric fields (use integer micro-USD, tokens, permille, milliseconds, or `"unknown"`).
- **Strict Web CSP:** No inline scripts, no inline styles, no `setAttribute` style injections; DOM text must use `textContent`.
- **Schema conformance:** Keep `schemas/` (JSON Schema 2020-12) and Rust types synchronized via `testdaten/` conformance tests.

## Language Convention

- Public CLI commands, flags, HTTP routes, JSON fields, and user-facing documentation should be in English (with German translations where applicable, e.g., `crates/kalnor/src/web/i18n/`).
- Existing internal Rust identifiers and specification files are historically German; keep changes consistent with their surrounding module.

## Privacy & Secrets

- Never commit `.env` files, API keys, tokens, personal paths, or real user data.
- Use synthetic test fixtures (`example.com`, `example.invalid`, `127.0.0.1`) in tests and documentation.

## Licensing

Kalnor is licensed under `AGPL-3.0-or-later`. By submitting a contribution, you agree that your contribution will be licensed under the same `AGPL-3.0-or-later` license.
