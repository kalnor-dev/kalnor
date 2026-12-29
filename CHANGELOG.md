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
- **Unified CLI TUI & interactive help:** `crossterm`-based TUI with synchronized rendering, `/clear` (new conversation) and `/cls` (screen-only redraw), non-blocking startup, compact full-width live docked Select-Box IntelliSense, and a scrollable interactive `/help` dialog.
- **Fast optimistic GUI submission:** Eliminated submit-to-processing latency with optimistic composer handoff, 30-second local model list caching, instant `agy` model resolution, lightweight knowledge-base auto-search scanning, and `400 ms` startup polling.
- **Orphaned run resolution in Web UI:** Added `POST /api/runs/{id}/resolve` and the 1-click **Close orphaned turn & continue** button (`#folge-aufloesen`) for orphaned `unknown` runs with instant in-place UI refresh (no reload required) and automatic context-bridge continuation (`--prompt-stdin`, no `--resume`).

### Fixed
- **Integrated terminal copy shortcuts:** Added `Ctrl+Shift+C`, smart `Ctrl+C`/`Cmd+C` (copies when text is selected, passes `SIGINT` through when empty), `Ctrl+Insert`, and native `copy` event handling with CSP-safe clipboard fallback.
- **Lazy i18n & overlay/layout polish:** Fixed frozen module-level `tr()` evaluations so German sessions render localized run states and orphaned hints immediately, elevated `.folge-grundzeile` above the seasonal overlay so clicks on `#folge-aufloesen` are never intercepted, and kept the terminal status indicator single-line (`white-space: nowrap`).
- **D-Bus security update (`RUSTSEC-2026-0740`):** Updated `zbus` in `Cargo.lock` to `6.11.0` (`>= 6.10.0`) to mitigate D-Bus message memory amplification and unexpected connection drops.
