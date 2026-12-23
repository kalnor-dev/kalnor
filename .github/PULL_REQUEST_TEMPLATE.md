## Summary

<!-- Briefly describe what changed and why. -->

## Related Issue

<!-- Closes #123 / Refs #123. Non-trivial features, refactors, new dependencies, and breaking changes require an approved issue first. -->

## AI-Assisted Contribution Disclosure

- [ ] No AI tools were used for this PR.
- [ ] AI tools were used (please note which tool/scope in a sentence below).
- [ ] **Required:** I reviewed, understand, and locally verified every line of this change.

## Verification

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] If touching `desktop-shell/`: `cd desktop-shell && npm ci && npm audit --omit=dev && node --test appearance.test.js tray.test.js` and `node --test scripts/package.test.mjs`
- [ ] If changing user-facing UI text: both English (default) and German (`en` + `de`) translations are updated together.

## Checklist

- [ ] No secrets, tokens, `.env` files, personal paths, or real user data included (synthetic test fixtures only).
- [ ] New code, identifiers, comments, error messages, and commit titles are in English (ASCII).
- [ ] PR is focused and minimal (no unrelated changes).
- [ ] I agree that this contribution is licensed under `AGPL-3.0-or-later`.
