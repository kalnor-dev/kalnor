# Kalnor

[Website](https://kalnor.dev) · [License: AGPL-3.0-or-later](LICENSE) · [User Guide](docs/user-guide.md) · [Benutzerhandbuch](docs/benutzerhandbuch.md)

**One local workspace, one sandbox, and one audit & cost ledger across all your AI backends.**

Kalnor is a provider-agnostic Rust AI harness for **Linux (`x86_64`)** with a local web workspace and a cross-platform Desktop Client (Linux, Windows, macOS). Instead of juggling separate permissions, logs, and safety rules for local models, API providers, and CLI agents, Kalnor runs them all on the Linux host behind the same filesystem isolation layer, isolated working copies with explicit diff review, scoped knowledge management, and an append-only SQLite event ledger with exact integer cost accounting. Windows and macOS installers ship the Desktop Client that connects to a Linux Kalnor host over SSH port-forwarding (see [desktop-shell/README.md](desktop-shell/README.md)).

> **Host write boundaries & non-invasiveness:** Kalnor **never** modifies `~/.ssh/config`, `~/.gitconfig`, `~/.claude/`, `~/.codex/`, or any other host tool configuration. Its own state lives in `KALNOR_CONFIG` (`~/.config/kalnor`), `KALNOR_DATA` (`~/.local/state/kalnor`), and standard XDG runtime/cache folders (`$XDG_RUNTIME_DIR/kalnor`, `$XDG_CACHE_HOME/kalnor`), plus `~/Kalnor/Allgemein` only when starting a project-free conversation with default settings. Explicit Git-worktree runs (`--worktree`, task chains, or Git-Branch mode) create standard `.git/worktrees/*` metadata and `kalnor/*` branches in the chosen project repository, whereas Working Copy (Overlay) mode keeps pending edits inside `KALNOR_DATA/worktrees/` until you explicitly apply them.
>
> **Deutsch:** Das vollständige deutschsprachige Handbuch findest du unter [docs/benutzerhandbuch.md](docs/benutzerhandbuch.md).

![Kalnor 3-pane web workspace showing a code review conversation, syntax-highlighted diff, tool activity, and the Context & Cache Doctor](docs/images/workspace-chat.png)

## Key Features

- **Unified Event Ledger & Cost Tracking:** Append-only SQLite + hash-chained event store with exact integer accounting (micro-USD, tokens, milliseconds) and optional multi-machine usage sync.
- **One Sandbox for Every Backend (Linux):** Local models (`llama.cpp`, Ollama, LM Studio) and direct API providers have no built-in sandbox, and CLI agents differ widely in their defaults. On Linux (`bubblewrap >= 0.9.0`), Kalnor enables Bubblewrap (`bwrap`) filesystem isolation by default—with overlay working copies, hidden `~/.ssh`, `~/.gnupg`, and `secrets/*`, read-only extra reference folders (`--read-dir` / `--read-dir-recursive`), `seccomp` filtering on provider tool children and chain checks, and secret redaction across ledger events, logs, and web/CLI UI output (prompts are sent as authored to your chosen backend, while `private/` knowledge notes are withheld from external backends). Direct API/local provider tool children always run without network, while strict outbound network filtering (`--egress-proxy` with `--unshare-net` allowlists) is opt-in on `kalnor run` for CLI agents (which otherwise share host network by default). When `--access exec` is used with Claude CLI, Claude's own command sandbox is enabled as an additional layer.
- **Multi-Backend & Local Models:** Supports local OpenAI-compatible servers (`llama.cpp`, Ollama, LM Studio), direct API providers (Anthropic API, DeepSeek, Kimi, OpenRouter, custom endpoints — no CLI binary or subscription required), and optional local CLI backends (`claude`, `codex`, `agy`).
- **Task Chains & Routing:** Structured `plan → implement → review` chains with isolated Git worktrees, partial apply/discard, and configurable routing policies.
- **Web Workspace & Desktop Shell:** Strict-CSP web UI (English & German, customizable themes, optional seasonal composer overlay), conversation deep links, terminal chat (`kalnor chat`), local voice dictation / Push-to-Talk (Whisper or Web Speech API), LAN/Tailscale mobile PWA mode, and an Electron desktop shell with tray support.
- **Connectors, Side Modes & Context Tooling:** 1-click plugin & connector bundles (MCP servers, skills, rules, secret/OAuth templates), mid-tool-call MCP elicitation dialogs, diff line click-to-quote, parallel `/btw` side chat, drag & drop conversation context references, `/rubber-duck` second-model review, `/grill-me` design interview mode, and the Context & Cache Doctor.

## Interface Overview

### Knowledge Base

Organize Markdown notes across `public`, `work`, and `private` protection scopes, attach them directly in prompts with `@`, and review incoming drafts before promotion.

![Kalnor Knowledge Base listing scoped notes across public, work, and private folders](docs/images/knowledge-base.png)

### Costs & Usage Ledger

Track runs, token consumption, and per-backend/per-machine breakdowns directly from the append-only event ledger — with exact integer accounting and no floating-point drift.

![Kalnor Costs & Usage dashboard showing Claude, Codex, and Local run breakdowns](docs/images/costs-ledger.png)

### Backends & Configuration

Manage CLI agents, API providers, and local inference servers from a single settings view, with guided setup checks for each backend.

![Kalnor Settings Backends view displaying detected CLI agents, API key status, and local server health](docs/images/settings-backends.png)

## Quick Start

### Try Without Installing or Touching Your Regular Setup

You can evaluate Kalnor completely isolated under `~/.cache/kalnor-try` without installing anything system-wide:

```sh
git clone https://github.com/kalnor-dev/kalnor.git
cd kalnor
mkdir -p -m 0700 ~/.cache/kalnor-try/config ~/.cache/kalnor-try/data
KALNOR_CONFIG=~/.cache/kalnor-try/config KALNOR_DATA=~/.cache/kalnor-try/data \
  cargo run --release -p kalnor --bin kalnor -- web serve --port 8760
# Open the printed one-time login URL in your browser.
# Remove everything cleanly afterwards:
rm -rf ~/.cache/kalnor-try
```

Or try Kalnor in a disposable **Docker / Podman** container:

```sh
docker build -t kalnor-try . && docker run --rm -it -p 127.0.0.1:8760:8760 kalnor-try
# Or with Podman:
# podman build -t kalnor-try . && podman run --rm -it -p 127.0.0.1:8760:8760 kalnor-try
```

### Install on Arch / CachyOS

```fish
git clone https://github.com/kalnor-dev/kalnor.git
cd kalnor
fish scripts/install.fish
```

### Install from Source (Other Linux Distros)

Requires Linux (`x86_64`), `git`, and `bubblewrap >= 0.9.0` (on Ubuntu 24.04+, AppArmor restricts unprivileged user namespaces by default, so `/usr/bin/bwrap` requires an AppArmor profile granting `userns` or `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`):

```sh
cargo install --path crates/kalnor --bin kalnor --locked
```

### Common CLI Examples

```sh
# Run a read-only code review with an extra reference folder (top-level files only)
kalnor run --backend claude --access read --cwd ~/projects/acme-api \
  --read-dir ~/docs/api-spec -- "Review src/rate_limit.rs against openapi.yaml"

# Include subfolders of the extra read-only folder
kalnor run --backend codex --access read --cwd ~/projects/acme-api \
  --read-dir-recursive ~/docs/api-spec -- "Summarize all API guidelines"

# Start an interactive terminal chat or the local web workspace
kalnor chat
kalnor web
```

### Build Packages from Source

Requires Rust (`>= 1.95`), Node.js, and target tooling (`makepkg` + `fish` for Arch; Docker for Debian; Wine for Windows installers on Linux):

| Target | Role | Command | Output |
|---|---|---|---|
| Arch / CachyOS x86_64 | Full Linux harness + desktop launcher (`electron44`) | `node scripts/package.mjs arch` | `target/arch/*.pkg.tar.zst` |
| Debian 13 amd64 | Full Linux harness + bundled Electron runtime | `node scripts/package.mjs debian` | `target/debian/*.deb` |
| Windows x64 | Desktop Client (connects to a Linux Kalnor host over SSH; see [desktop-shell/README.md](desktop-shell/README.md)) | `node scripts/package.mjs windows` | `target/desktop-installers/*.exe` |
| macOS | Desktop Client (connects to a Linux Kalnor host over SSH; see [desktop-shell/README.md](desktop-shell/README.md)) | `node scripts/package.mjs macos` | DMG / ZIP in `target/desktop-installers/` |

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
- **Architecture & Contracts:** [docs/architektur.md](docs/architektur.md) · `schemas/` (JSON Schema 2020-12) · `testdata/`
- **Desktop Client:** [desktop-shell/README.md](desktop-shell/README.md)
- **Licensing & Compliance:** [docs/lizenzen.md](docs/lizenzen.md)
- **Community & Rules:** [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)

### Language Note

Public CLI commands, options, HTTP routes, JSON schemas, and the web UI support English (and German in the UI/manuals). Internal Rust module/symbol names and technical specification documents are historically written in German.

## License

Copyright (c) 2026 Andreas Hafner and Kalnor Contributors.

Kalnor is licensed under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)** — see [LICENSE](LICENSE), [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES), and [docs/lizenzen.md](docs/lizenzen.md).
