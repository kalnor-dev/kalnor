# Kalnor

[Website](https://kalnor.dev) · [License: AGPL-3.0-or-later](LICENSE) · [User Guide](docs/user-guide.md) · [Benutzerhandbuch](docs/benutzerhandbuch.md)

A local Rust AI harness with a deterministic event ledger, sandboxed execution, multi-backend routing (local models, API providers, and CLI agents), a web workspace, and a cross-platform desktop client.

> **Deutsch:** Das vollständige deutschsprachige Handbuch findest du unter [docs/benutzerhandbuch.md](docs/benutzerhandbuch.md).

## Key Features

- **Unified Event Ledger & Cost Tracking:** Append-only SQLite + hash-chained event store with exact integer accounting (micro-USD, tokens, milliseconds) and optional multi-machine usage sync.
- **Sandboxed Execution (Linux):** Bubblewrap (`bwrap`) filesystem/network isolation, `seccomp` filtering, egress proxy allowlists, and secret redaction across logs, prompts, and UI.
- **Multi-Backend & Local Models:** Supports local OpenAI-compatible servers (`llama.cpp`, Ollama, LM Studio), API providers (DeepSeek, Kimi, Anthropic, custom endpoints), and CLI backends (`claude`, `codex`, `agy`).
- **Task Chains & Routing:** Structured `plan → implement → review` chains with isolated Git worktrees, partial apply/discard, and configurable routing policies.
- **Web Workspace & Desktop Shell:** Strict-CSP web UI (English & German, customizable themes, optional seasonal composer overlay), terminal chat (`kalnor chat`), local voice dictation / Push-to-Talk (Whisper or Web Speech API), LAN/Tailscale mobile PWA mode, and an Electron desktop shell with tray support.
- **Connectors, Side Modes & Context Tooling:** 1-click plugin & connector bundles (MCP servers, skills, rules, secret/OAuth templates), mid-tool-call MCP elicitation dialogs, diff line click-to-quote, parallel `/btw` side chat, drag & drop conversation context references, `/rubber-duck` second-model review, `/grill-me` design interview mode, and the Context & Cache Doctor.

## Quick Start

### Install on Arch / CachyOS

```fish
git clone https://github.com/kalnor-dev/kalnor.git
cd kalnor
fish scripts/install.fish
```

### Install from Source (Other Linux Distros)

```sh
cargo install --path crates/kalnor --locked
```

### Build Packages from Source

Requires Rust (`>= 1.95`), Node.js, and target tooling (`makepkg` + `fish` for Arch; Docker for Debian; Wine for Windows installers on Linux):

| Target | Command | Output |
|---|---|---|
| Arch / CachyOS x86_64 | `node scripts/package.mjs arch` | `target/arch/*.pkg.tar.zst` |
| Debian 13 amd64 | `node scripts/package.mjs debian` | `target/debian/*.deb` |
| Windows x64 | `node scripts/package.mjs windows` | `target/desktop-installers/*.exe` |
| macOS | `node scripts/package.mjs macos` | DMG / ZIP in `target/desktop-installers/` |

### Check Existing Data & Uninstall Cleanly

```sh
kalnor setup                    # inspect existing data & version compatibility (keep or backup & reset)
kalnor web                      # start local web workspace (127.0.0.1:8741)
kalnor uninstall                # clean up services, caches, and optionally local data/config
```

External knowledge repositories and profile folders (`env_dir`) are never modified or deleted by `kalnor setup --reset` or `kalnor uninstall`.

## Configuration

All user settings can be configured directly in the app under **Settings → Configuration** (*Einstellungen → Konfiguration*), without editing JSON files manually:

- **Knowledge folder & scopes:** Connect an existing knowledge repository or initialize a fresh folder (`public`, `work`, `private`), plus optional `env_dir` and `usage_sync`.
- **Secrets & API keys:** Stored with `0600` permissions in `~/.config/kalnor/secrets/` (`%APPDATA%\kalnor\secrets\` on Windows) and never displayed in plaintext again.
- **MCP servers:** Enable, pause, add, or remove `stdio` / HTTP MCP servers in `environment.json`.

## Documentation & Governance

- **User Guides:** [English User Guide](docs/user-guide.md) · [Deutsches Benutzerhandbuch](docs/benutzerhandbuch.md)
- **Architecture & Contracts:** [docs/architektur.md](docs/architektur.md) · `schemas/` (JSON Schema 2020-12) · `testdaten/`
- **Desktop Client:** [desktop-shell/README.md](desktop-shell/README.md)
- **Licensing & Compliance:** [docs/lizenzen.md](docs/lizenzen.md)
- **Community & Rules:** [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)

### Language Note

Public CLI commands, options, HTTP routes, JSON schemas, and the web UI support English (and German in the UI/manuals). Internal Rust module/symbol names and technical specification documents are historically written in German.

## License

Kalnor is licensed under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)** — see [LICENSE](LICENSE) and [docs/lizenzen.md](docs/lizenzen.md).
