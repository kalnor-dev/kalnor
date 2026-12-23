# AGENTS.md - kalnor

Rust-Kern des Kalnor-Harness (CLI, Web-Arbeitsflaeche, Runner, Provider,
Sandbox, Broker, Auftragsketten, Router, Ledger, Wissen und Hooks).

## Verbindliche Architektur- und Code-Regeln

- Massgebliche Architektur- und Schichtregeln stehen in `docs/architektur.md`.
  Die Schichttabelle dort und `[workspace.dependencies]` in `Cargo.toml`
  sind strikt einzuhalten (keine Zyklen, kein Zugriff auf hoehere Schichten;
  geprueft durch `cargo test -p kalnor --test architektur`).
- Synchroner Kern. `axum` nur in `crates/kalnor/src/web`. `tokio` dort und
  nur an den zwei Plattformraendern Desktop-MCP und D-Bus-Secret-Proxy
  gemaess `docs/architektur.md` und `crates/kalnor/tests/architektur.rs`.
- Kein `unwrap()` oder `expect()` ausserhalb von `#[cfg(test)]`.
- Kein `unsafe` ohne dokumentierte, getestete Ausnahme in `docs/architektur.md`.
- Keine Gleitkommazahlen in eigenen Protokoll- und Ledger-Zahlenfeldern
  (Mikro-USD, Tokens, Promille und Millisekunden als Ganzzahlen; Unbekanntes
  als `Wert::Unbekannt` / `"unknown"`, nie `0` oder `null`).
- Vertragsdateien unter `schemas/` (JSON Schema Draft 2020-12) und Rust-Typen
  bleiben ueber die Conformance-Tests unter `testdaten/` synchron.
- Dies ist ein reines Code-Repository: persoenliches Wissen, Dailys und
  Notizen gehoeren ausschliesslich nach das konfigurierte Wissens-Repo, Geheimnisse nach
  `~/.config/kalnor/secrets/` (`0600`).

## Pflichtpruefungen vor Merge

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --workspace --lib --bins -- -D warnings -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic
cargo test
```

Web-Oberflaeche (`crates/kalnor/src/web/`): strikte CSP, keine Inline-Stile
oder Inline-Skripte, DOM-Texte nur ueber `textContent` (`cargo test --test web`).
