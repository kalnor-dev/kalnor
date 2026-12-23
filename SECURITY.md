# Security Policy

## Supported Versions

Security fixes are applied to the latest release and the `main` branch.

## Scope

Security-critical areas of Kalnor include:

- Linux sandboxing (`bubblewrap`, `seccomp`, egress proxy allowlists) in `crates/sandbox/`
- Secret redaction and `0600` secret storage in `crates/geheimnis/` and `crates/kalnor/src/web/konfig_ui.rs`
- Web workspace authentication, CSRF protection, and strict Content Security Policy (CSP) in `crates/kalnor/src/web/`
- Desktop automation guardrails and blocklists in `crates/desktop/`

## Reporting a Vulnerability

Please **do not** open a public issue for security vulnerabilities.

Instead, report vulnerabilities privately via the repository's **Private Vulnerability Reporting / Security Advisories** feature (or contact the maintainers privately through the repository hosting platform).

When reporting, please include:

- A clear description of the issue and affected component
- Steps to reproduce or a minimal proof of concept
- Potential impact (e.g., sandbox escape, secret disclosure, CSRF/XSS, privilege escalation)

We will acknowledge receipt and work on a fix before public disclosure.

## Known Limitations (Tracked for v0.1.0)

- **Egress proxy allowlist is not yet namespace-enforced:** CLI agent shells currently run with `--share-net` and rely on `HTTP(S)_PROXY` / `ALL_PROXY` environment variables. Processes that ignore proxy variables can bypass the allowlist and reach host loopback services. Enforced `--unshare-net` proxy forwarding is planned before `v0.1.0`.
- **Desktop automation defaults to blocklist mode:** Permitted editor or file-manager windows may host embedded terminals with the same application ID. Switching to allowlist-by-default and detecting terminal roles via accessibility trees is planned before `v0.1.0`.
- **Packaged desktop installers:** Electron fuses (`RunAsNode`, `--inspect`, ASAR integrity validation) and code signing/notarization are not yet enabled for binary installers and will be completed before public binary releases.
