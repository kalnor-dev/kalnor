# Security Policy

## Supported Versions

Security fixes are applied to the latest release and the `main` branch.

## Scope

Security-critical areas of Kalnor include:

- Linux sandboxing (`bubblewrap >= 0.9.0`, `seccomp`, egress proxy allowlists) in `crates/sandbox/`
- Secret redaction (ledger events, logs, and web/CLI UI output) and `0600` secret storage in `crates/security/` and `crates/kalnor/src/web/konfig_ui/`
- Web workspace authentication, CSRF protection, and strict Content Security Policy (CSP) in `crates/kalnor/src/web/`
- Desktop automation guardrails and blocklists in `crates/desktop/` and MCP broker boundaries in `crates/mcp/`

See [docs/threat-model.md](docs/threat-model.md) for trust boundaries, attacker models, and implemented controls.

## Reporting a Vulnerability

Please **do not** open a public issue for security vulnerabilities.

Instead, report vulnerabilities privately via the repository's **Private Vulnerability Reporting / Security Advisories** feature (or contact the maintainers privately through the repository hosting platform).

When reporting, please include:

- A clear description of the issue and affected component
- Steps to reproduce or a minimal proof of concept
- Potential impact (e.g., sandbox escape, secret disclosure, CSRF/XSS, privilege escalation)

We will acknowledge receipt and work on a fix before public disclosure.

## Known Limitations (Tracked for v0.1.0)

- **Egress proxy allowlist & user namespaces:** On Linux (`bubblewrap >= 0.9.0`; Ubuntu 24.04+ requires unprivileged user namespaces permitted for `/usr/bin/bwrap` under AppArmor), filesystem isolation is enabled by default. `kalnor run --egress-proxy` runs inside `--unshare-net` (no `--share-net`), forwarding traffic exclusively through a read-only bind-mounted Unix domain socket and in-sandbox loopback bridge (`__kalnor_egress_bridge__`). Processes ignoring proxy environment variables cannot reach host loopback, LAN, or external addresses. Direct API/local provider tool children always run without network, whereas CLI agent runs *without* `--egress-proxy` still use `--share-net` by default.
- **Prompt dispatch, In-App Terminal & `stdio` MCP servers:** Secret redaction scrubs ledger events, logs, and web/CLI UI output, not user-authored prompts prior to model dispatch (while `private/` knowledge notes are withheld from external backends). The opt-in In-App Terminal (**off by default**) runs an unsandboxed user shell with full user-account permissions, and user-configured `stdio` MCP servers run as local host processes outside `bwrap` (only trusted, version-pinned MCP packages should be enabled).
- **Desktop automation defaults to blocklist mode:** Embedded terminal accessibility roles (`ATSPI_ROLE_TERMINAL` / `"terminal"` role names) are now blocked and redacted across Linux, Windows, and macOS backends, and major IDEs with integrated terminals are default-blocked under `VORGABE_*`. Unlisted editors or file managers remain permitted unless allowlist mode is enabled. Switching to allowlist-by-default is tracked for `v0.1.0`.
- **Electron fuse scope & code signing:** Standalone `electron-builder` desktop installers (`Windows .exe`, `macOS .dmg`/`.zip`, and `electron-builder` Linux targets) pack `app.asar` and flip Electron V1 fuses (`RunAsNode`, `NODE_OPTIONS`, `--inspect`, and `GrantFileProtocolExtraPrivileges` disabled; `EnableCookieEncryption`, `EnableEmbeddedAsarIntegrityValidation`, and `OnlyLoadAppFromAsar` enabled) in `desktop-shell/packaging/after-pack.cjs` via `@electron/fuses` before macOS ad-hoc signing. Linux distribution packages launch the root-owned `/usr/share/kalnor/desktop-shell` directory via the system `electron44` package on Arch (`packaging/arch/PKGBUILD.in`) or the pinned upstream Electron runtime under `/usr/lib/kalnor/electron/` on Debian (`packaging/debian/paket.fish`), where `after-pack.cjs` fuse flipping is not run and hardening relies on root-owned `/usr/share/kalnor/desktop-shell` permissions and `desktop-shell/main.js` runtime controls (`contextIsolation`, `sandbox`, `nodeIntegration: false`, CDP switch removal, `<webview>` block, and `isTrustedChrome` IPC verification). Code signing and notarization are not yet enabled for binary installers and will be completed before public binary releases.
