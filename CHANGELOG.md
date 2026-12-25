# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - Unreleased

### Added
- **Local-first AI harness (`kalnor`):** Unified CLI and local web workspace orchestrating CLI and API backends (Claude, Codex, Antigravity, DeepSeek, Kimi, and local llama.cpp servers).
- **Isolation & sandboxing:** Linux `bubblewrap` (`bwrap`), `seccomp`, and `cgroup v2` isolation with isolated Git worktrees, read-only Git hooks/config protection, and portable library core (Phase 0) for Windows (AppContainer policy) and macOS (Seatbelt SBPL policy).
- **MCP broker & approval gateway:** Read/write tool scoping, secret redaction, contextual taint tracking, target-bound session grants, and image attachment validation (PNG/JPEG/WebP, 5 MiB limit, 20 images/run).
- **Task chains & ledger:** SQLite-backed run/cost/token ledger with integer accounting, automated multi-step chain routing (`fast` and full profiles), and JSON Schema Draft 2020-12 conformance tests.
- **Web workspace & i18n:** Full English (default) and German UI localization, strict CSP without inline scripts/styles, knowledge base review workflow, context cache doctor, side chats, PTT voice input, and mobile PWA support.
- **Electron desktop shell:** Hardened desktop client with `@electron/fuses` security flags (`RunAsNode`, `NODE_OPTIONS`, and `--inspect` disabled; ASAR integrity and `OnlyLoadAppFromAsar` enabled).
- **CI & security hardening:** SHA-pinned GitHub Actions, `cargo-deny` + RustSec audit, CodeQL scanning, strict workspace clippy (`unwrap_used`/`expect_used`/`panic`/doc/length ratchet at `0/0/0`), `npm audit`, Electron security tests under `xvfb-run`, and draft tag-triggered release workflow with SHA-256 checksums and build provenance attestations.
