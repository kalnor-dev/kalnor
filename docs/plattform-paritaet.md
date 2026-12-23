# Plattform-Parität: Linux, Windows und macOS

Dieses Dokument beschreibt den verbindlichen Architekturplan für die vollständige
lokale Gleichwertigkeit von Kalnor auf **Linux**, **macOS** und **Windows**.

## Festgelegte Entscheidungen

1. **Reihenfolge:** Windows und macOS werden **parallel** umgesetzt.
2. **Isolation (fail-closed):** Die vollständige Laufzeit-Isolation ist vor
   einem produktiven Release Pflicht. Es gibt keinen stillen Rückfall auf einen
   Modus ohne Sandbox.
3. **Code-Signing:**
   - **macOS:** Apple-Developer-Konto ist vorhanden — Release-Builds werden für
     Developer-ID-Signatur und Notarisierung vorbereitet.
   - **Windows:** Ein eigenes Code-Signing-Zertifikat ist noch nicht vorhanden.
     Vor der Windows-GA-Freigabe wird die Open-Source-Signierung geprüft (z. B.
     SignPath Foundation oder Azure Trusted Signing).

## Phasenplan

| Phase | Umfang | Status |
|---|---|---|
| **Phase 0** | Gemeinsamer Plattformvertrag (`SandboxPlan`), macOS-Seatbelt-SBPL-Engine (`seatbelt.rs`), Windows-AppContainer-/Job-Policy-Engine (`appcontainer.rs`), `Huelle`-Prüfung für `/usr/bin/sandbox-exec`, 3-OS-CI-Matrix (`ubuntu-latest`, `windows-latest`, `macos-latest`) | Umgesetzt |
| **Phase 1** | Plattformübergreifende Arbeitskopie (`kalnor-arbeitskopie`): APFS-`clonefile`/Staging auf macOS, Copy-on-Stage mit NTFS-ACLs auf Windows, identischer `StandHash` und atomares Übernehmen/Verwerfen | Offen |
| **Phase 2** | Native Prozess-Supervisoren (`kalnor-runner`): macOS Prozessgruppen + `/usr/bin/sandbox-exec`, Windows Job Objects + AppContainer via `win-custody` (`kill_on_close`, kein Breakaway), Waisen-Recovery | Offen |
| **Phase 3** | Geheimnis- und Egress-Isolation: macOS Keychain & Windows DPAPI/Credential Manager, verbindliches Loopback-Proxy-Egress-Routing auf allen drei Plattformen | Offen |
| **Phase 4** | Vollständige Parität in `kalnor`: `run`, `chat`, `chain`, `web`, `local`, `schedule`, `tasks` und `hook pre-tool-use` auf macOS und Windows; `rust-macos`-CI um das `kalnor`-Binary erweitern | Offen |
| **Phase 5** | Paketbau, Apple-Notarisierung, Windows-OSS-Signierung, vollständige 3-OS-Ende-zu-Ende-Isolationsmatrix in der CI | Offen |

> **Stand Windows-CI (2026-12-23):** Alle 10 portablen Bibliotheks-Crates laufen auf `windows-latest` mit striktem Clippy (`-D warnings -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic`) und Unit-/Integrationstests. Das Binary-Crate `kalnor` selbst baut unter Windows aktuell noch nicht (176 Kompilierfehler in nicht gekapselten Unix-Modulen wie `wissen`, `zeitplan`, `env_sync`, die auf `[target.'cfg(not(windows))'.dependencies]` zugreifen) — Schließung ist Teil von Phase 4.

## Technische Zuordnung der Schutzschichten

| Schicht | Linux (Referenz) | macOS (Ziel) | Windows (Ziel) |
|---|---|---|---|
| **Prozess-/Dateisystem-Sandbox** | Bubblewrap (`bwrap`) + `seccomp` | Seatbelt (`/usr/bin/sandbox-exec`, SBPL `deny default`, letzte Regel gewinnt) | AppContainer (ohne Capabilities für `Aus`/`NurLoopbackProxy`, NTFS-ACLs, fail-closed bei UNC/Masken) |
| **Ressourcen & Lebenszyklus** | `cgroup v2` + `pidfd` | Prozessgruppen + harte Limits/Fristschächte | Job Objects (`kill_on_close = true`, `breakaway_erlaubt = false`, Prozess-/Speicherlimits) |
| **Arbeitskopie** | Overlay (`oben`/`arbeit`) | Isolierte Staging-Kopie (APFS `clonefile`) | Isolierte Staging-Kopie mit NTFS-ACLs |
| **Netzwerk / Egress** | Loopback-Egress-Proxy (Host-Allowlist, SSRF-Sperre) | Loopback-Egress-Proxy + SBPL `(deny network*)` + `(allow network-outbound (remote ip "localhost:<port>"))` | Loopback-Egress-Proxy + AppContainer ohne `internetClient` |
| **Geheimnisse** | `keys.env` (`0600`) + D-Bus-Secret-Proxy | macOS Keychain + isolierte Projektion | DPAPI / Credential Manager + isolierte Projektion |
| **Desktop-Steuerung** | AT-SPI / KWin / optional Portal | Accessibility (`AXUIElement`) / `NSWorkspace` | UI Automation |

## Abnahmekriterien je Phase

- Keine `unwrap()`/`expect()` außerhalb von `#[cfg(test)]`, kein neues `unsafe`
  ohne dokumentierte Ausnahme in [architektur.md](architektur.md).
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` und
  alle CI-Jobs (`rust`, `rust-windows`, `rust-macos`, `desktop-shell`) grün.
- Ab Phase 2: Nachweisbare Negativtests auf echten macOS- und Windows-Runnern,
  dass verbotene Dateien, fremdes Home und direkter Netzwerkzugriff blockiert
  werden.
