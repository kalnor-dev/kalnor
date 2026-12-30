# Contributing to Kalnor

Thank you for your interest in contributing to Kalnor!

## Before Writing Code (Issue-First Policy)

- **Non-trivial changes** (new features, architectural changes, new dependencies, or breaking changes) require an issue first so scope and design are aligned before implementation.
- **Small fixes** (isolated bug fixes, typos, documentation updates) can go directly to a pull request.
- Keep pull requests small, focused, and easy to review.

## AI-Assisted Contributions

AI coding tools are allowed, but contributions must remain human-owned:

- Disclose AI tool usage in the pull request template.
- You are fully responsible for every line submitted: review, understand, and locally verify all changes before opening a PR.
- Unreviewed or unverified drive-by AI pull requests will be closed.

## Prerequisites & Local Checks

Before opening a pull request, please ensure the following checks pass from the repository root:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

For changes touching `desktop-shell/` or packaging scripts:

```sh
(cd desktop-shell && npm ci && npm audit --omit=dev && node --test appearance.test.js tray.test.js i18n.test.js)
node --test scripts/package.test.mjs
python3 scripts/icons-check.py
```

## Architecture & Code Rules

Please read [docs/architektur.md](docs/architektur.md) and [AGENTS.md](AGENTS.md) before modifying core crates:

- **Strict crate layering:** Follow the dependency order in `Cargo.toml` (no cycles, no upward dependencies).
- **Synchronous core:** `axum` is restricted to `crates/kalnor/src/web/`; `tokio` is restricted to the web layer and the async desktop/D-Bus boundaries.
- **No `unwrap()` or `expect()`** outside `#[cfg(test)]`.
- **No `unsafe`** outside explicitly documented and tested FFI boundaries.
- **No floating-point numbers** in protocol or ledger numeric fields (use integer micro-USD, tokens, permille, milliseconds, or `"unknown"`).
- **Strict Web CSP:** No inline scripts, no inline styles, no `setAttribute` style injections; DOM text must use `textContent`.
- **Schema conformance:** Keep `schemas/` (JSON Schema 2020-12) and Rust types synchronized via `testdata/` conformance tests.

## Language & Localization Convention

- All **new** code, identifiers, comments, error messages, CLI output, HTTP routes, JSON fields, and Conventional Commit titles (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`) must be in **English** (ASCII for code, identifiers, and commits).
- All **user-facing UI texts** (Web workspace and Desktop shell) must ship with **complete English (default) and German (`en` + `de`)** translations in the same pull request.
- Existing legacy German internal Rust identifiers are being migrated incrementally; do not introduce new German code identifiers.

### English Migration Status & Frozen Compatibility Names

- **English-documented crates and tooling:** `kalnor-security`, `kalnor-protocol`, `kalnor-sandbox`, `kalnor-mcp`, `kalnor-lifecycle`, `scripts/`, `AGENTS.md`, and `CONTRIBUTING.md`.
- **Migrated incrementally on touch (Boy-Scout rule):** `kalnor-workcopy`, `kalnor-desktop`, `kalnor-ledger`, `kalnor-runner`, `kalnor-provider`, and `kalnor`.
- **Frozen compatibility identifiers** (do NOT rename without dual-read migration):
  - Redaction marker: `[geschwärzt:...]`
  - On-disk data/workspace directories: `roh/`, `roh-text/`, `oben/`, `arbeit/`, `sperre`, `$HOME/Kalnor/Allgemein`
  - Environment variables: `KALNOR_CGROUP_PFLICHT`, `KALNOR_BWRAP_PFLICHT`
  - Serialized policy/UI values & icon IDs: `"erlaubt"`, `"gesperrt"`, `"preiswert"`, `"i-zone-arbeit"`
  - Legacy German CSS custom properties (33 tokens, e.g. `--flaeche-2`)

## Privacy, Security & Licensing

- Never commit `.env` files, API keys, tokens, personal paths, or real user data.
- Use synthetic test fixtures (`example.com`, `example.invalid`, `127.0.0.1`) in tests and documentation.
- Do not open public issues for security vulnerabilities — follow [SECURITY.md](SECURITY.md) instead.
- Kalnor is licensed under `AGPL-3.0-or-later`. By submitting a contribution, you agree that your contribution will be licensed under the same `AGPL-3.0-or-later` license.
