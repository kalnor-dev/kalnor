# Kalnor Threat Model

This document describes Kalnor's security boundaries, protected assets, attacker
models, implemented controls, and open residual risks tracked for `v0.1.0`.

## Assets

- **Host credentials & secrets**: API keys, MCP tokens, and OS keyring entries stored outside the repository under `~/.config/kalnor/secrets/` (`0700`/`0600`).
- **Source repositories & worktrees**: User git repositories and isolated task worktrees.
- **Local web workspace session**: Authenticated access to the Kalnor loopback HTTP API and configuration UI.
- **Desktop GUI session**: Windows, accessibility trees, and input events belonging to the logged-in user.
- **Audit trail**: Local JSONL audit logs recording security-relevant actions (login failures, desktop actions with hashed content).

## Trust Boundaries & Controls

### 1. Worktree & Linux Sandbox (`crates/sandbox`, `crates/workcopy`)

- **Data flow**: Agent runner spawns CLI tools (and direct API/local provider tool children) inside a `bubblewrap` (`>= 0.9.0`) sandbox mounted on an overlay working copy or task worktree with read-only system binds and hidden `~/.ssh`, `~/.gnupg`, and `secrets/*`.
- **Controls**:
  - Mount/filesystem isolation via `bubblewrap` (`>= 0.9.0`; on Ubuntu 24.04+, AppArmor restricts unprivileged user namespaces by default, requiring an AppArmor `userns` profile for `/usr/bin/bwrap` or `kernel.apparmor_restrict_unprivileged_userns=0`) and syscall filtering via `seccomp` on provider tool children and chain verification steps.
  - Direct API and local provider tool children (`crates/provider`) always execute with network namespace isolation (`--unshare-all`, no network).
  - Opt-in egress proxy allowlist (`EgressProxy`) for CLI agents. On Linux, `kalnor run --egress-proxy` runs with kernel-enforced `--unshare-net` (no `--share-net`), bind-mounting a `0o600` Unix domain socket read-only at `/tmp/kalnor-egress.sock` and the `kalnor` executable at `/tmp/kalnor-bridge`. The in-sandbox bridge (`__kalnor_egress_bridge__`) binds an isolated loopback TCP listener, forwards streams over the Unix socket to the host proxy, and sets `HTTP(S)_PROXY`/`ALL_PROXY` for the target CLI. Processes ignoring proxy environment variables cannot reach host loopback, LAN, or external addresses.
  - Task edits are isolated in overlay working copies (`crates/workcopy`) or dedicated git worktrees (`--worktree`).
- **Known limitation**: CLI agent runs (`claude`, `codex`, `agy`) started *without* `--egress-proxy` still use `--share-net` by default.

### 2. Secrets & Vault (`crates/security`)

- **Data flow**: Secret values are loaded from `0600` files (or OS keyring via D-Bus proxy), passed only where needed, and redacted in ledger events, logs, and web/CLI UI output.
- **Controls**:
  - Canonical symlink-safe atomic writes (`kalnor_security::fs_atomic`) with strict file permissions (`0600`).
  - Secret redaction in ledger events, logs, and web/CLI UI display (user-authored prompts are dispatched to the selected backend without automatic secret stripping, while private-scope notes under `private/` are withheld from external backends).
  - Separation of code repository and local secret storage (`~/.config/kalnor/secrets/`), which is masked inside `bwrap` tool sandboxes.
  - **In-App Terminal boundary**: The optional In-App Terminal (**off by default**, enforced server-side) opens a real unsandboxed user shell with full OS user-account permissions (provider API keys are not injected into its environment, but as the logged-in user it can access user-owned files on disk).

### 3. Web Workspace & Desktop Shell (`crates/kalnor/src/web`, `desktop-shell/`)

- **Data flow**: Browser or Electron shell communicates with the local `kalnor web` HTTP service over loopback (`127.0.0.1`) by default (or over an optional user-selected private LAN / Tailscale bind).
- **Controls**:
  - Loopback-only (`127.0.0.1`) binding by default. Optional `--bind <IP>` (restricted to RFC1918 private LAN or Tailscale CGNAT `100.64.0.0/10`; public IPs are rejected) paired with `--allow-host <HOST>` serves **plain HTTP** (no built-in TLS) and is intended for encrypted overlay networks such as Tailscale or SSH port-forwarding.
  - `Host`, `Origin`, and `X-Kalnor` CSRF verification (`kalnor::web::auth`).
  - Strict Content Security Policy (no inline scripts or inline styles) and DOM text rendering via `textContent` only.
  - `HttpOnly` / `SameSite=Strict` session cookies, `LoginThrottle` (10 failures / 60s -> `429` with `Retry-After`), and optional `KALNOR_WEB_IDLE_TIMEOUT_SECS`.
  - Symlink-safe rotating `0600` audit log (10 MiB, 5 archives).
  - Stable English `"code"` fields alongside localized `"error"` messages on HTTP error responses.
  - Electron shell (`desktop-shell/main.js`) enforces `isTrustedChrome(event)` on all `shell:*` IPC handlers, blocks `<webview>` globally, removes CDP remote-debugging switches, and enforces an exact UTF-8 64 KiB body cap (`readJsonBody`).
  - Standalone `electron-builder` packaging pipeline (`desktop-shell/packaging/after-pack.cjs` and `fuses.cjs`, used for Windows `.exe`, macOS `.dmg`/`.zip`, and `electron-builder` Linux bundles) packs `app.asar` and flips Electron V1 fuses via `@electron/fuses` before macOS ad-hoc signing: disables `RunAsNode`, `EnableNodeOptionsEnvironmentVariable`, `EnableNodeCliInspectArguments`, and `GrantFileProtocolExtraPrivileges`; enables `EnableCookieEncryption`, `EnableEmbeddedAsarIntegrityValidation`, and `OnlyLoadAppFromAsar`.
- **Known limitation**: Linux system packages (`packaging/arch/PKGBUILD.in` using system `electron44`, and `packaging/debian/paket.fish` unpacking the pinned upstream Electron zip with `/usr/share/kalnor/desktop-shell`) do not run `after-pack.cjs` fuse flipping and rely on root-owned `/usr/share/kalnor/desktop-shell` permissions plus `main.js` runtime controls. Code signing and notarization are not yet enabled for packaged binary installers.

### 4. Desktop Automation & MCP (`crates/desktop`, `crates/mcp`)

- **Data flow**: Brokered tool calls inspect windows and accessibility trees (Linux AT-SPI, Windows UI Automation, macOS AXUIElement) and trigger actions on permitted apps.
- **Controls**:
  - Fail-closed fixed blocklist (`FEST_*`) preventing automation of Kalnor itself, terminals, password managers, UAC/polkit/sudo prompts, lock screens, system settings, and desktop shells.
  - Default-blocked sensitive app groups (`VORGABE_*`) including browsers, mail clients, messengers, finance apps, AI apps, and IDEs with integrated terminals (`ide` group). Users may explicitly allow individual apps or prefixes.
  - Accessibility-layer redaction and hard action/traversal blocks for both password fields (`ROLLE_PASSWORT`, `password`/`securetext`, secret field labels) and embedded terminal widgets (`ROLLE_TERMINAL` = 59, role containing `"terminal"`) across Linux, Windows, and macOS backends as well as `Sitzung::a11y_zugriff`.
  - Audit logs store hashes (`sha256`) rather than raw accessibility tree content.
  - **MCP `stdio` trust boundary**: User-configured `stdio` MCP servers (`environment.json` and 1-click connector bundles) execute as **local host processes outside `bwrap`** (with a sanitized base environment plus explicitly configured `secrets/mcp.env` placeholders; `KALNOR_*` and `secrets/keys.env` are not inherited). Only trusted, version-pinned MCP server packages and binaries should be enabled.
- **Known limitation**: Desktop automation still defaults to blocklist mode for unlisted apps (allowlist mode is available via configuration). Switching to allowlist-by-default is tracked for `v0.1.0`.

## Attacker Models

- **Prompt-injected or misbehaving coding agent**: Attempts to read host secrets, escape the worktree, bypass egress restrictions, or drive terminals/password managers via desktop automation.
- **Malicious local browser tab / CSRF**: Attempts cross-origin requests or DNS rebinding against the loopback `kalnor web` endpoint.
- **Compromised renderer / untrusted content in Electron shell**: Attempts to invoke privileged `shell:*` IPC handlers or attach `<webview>` tags.
- **Supply-chain / dependency vulnerabilities**: Mitigated by `RustSec Audit` (`cargo-audit`), `Desktop Shell Audit` (`npm audit`), Dependabot, and pinned lockfiles.

## Residual Risks Tracked for v0.1.0

1. Defaulting CLI agent runs *without* `--egress-proxy` away from `--share-net`.
2. Optional/default allowlist-by-default mode for desktop automation.
3. Code signing and notarization for packaged binary releases (Electron fuses are now flipped in `after-pack.cjs`).
