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
