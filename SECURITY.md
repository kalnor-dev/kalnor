# Security Policy

## Supported Versions

Security fixes are applied to the latest release and the `main` branch.

## Scope

Security-critical areas of Kalnor include:

- Linux sandboxing (`bubblewrap`, `seccomp`, egress proxy allowlists) in `crates/sandbox/`
- Secret redaction and `0600` secret storage in `crates/security/` and `crates/kalnor/src/web/konfig_ui.rs`
- Web workspace authentication, CSRF protection, and strict Content Security Policy (CSP) in `crates/kalnor/src/web/`
- Desktop automation guardrails and blocklists in `crates/desktop/`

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

- **Egress proxy allowlist:** On Linux, `kalnor run --egress-proxy` now runs inside `--unshare-net` (no `--share-net`), forwarding traffic exclusively through a read-only bind-mounted Unix domain socket and in-sandbox loopback bridge (`__kalnor_egress_bridge__`). Processes ignoring proxy environment variables cannot reach host loopback, LAN, or external addresses. Runs *without* `--egress-proxy` still use `--share-net` by default.
- **Desktop automation defaults to blocklist mode:** Embedded terminal accessibility roles (`ATSPI_ROLE_TERMINAL` / `"terminal"` role names) are now blocked and redacted across Linux, Windows, and macOS backends, and major IDEs with integrated terminals are default-blocked under `VORGABE_*`. Unlisted editors or file managers remain permitted unless allowlist mode is enabled. Switching to allowlist-by-default is tracked for `v0.1.0`.
- **Packaged desktop installers:** Electron fuses (`RunAsNode`, `NODE_OPTIONS`, `--inspect`, and `GrantFileProtocolExtraPrivileges` disabled; `EnableCookieEncryption`, `EnableEmbeddedAsarIntegrityValidation`, and `OnlyLoadAppFromAsar` enabled) are applied in `desktop-shell/packaging/after-pack.cjs` via `@electron/fuses` before macOS ad-hoc signing. Code signing and notarization are not yet enabled for binary installers and will be completed before public binary releases.
