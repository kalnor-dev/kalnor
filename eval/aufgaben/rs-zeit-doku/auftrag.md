Das Crate `zeit` hat `dauer_formatieren` ohne jede Dokumentation. Bitte:

1. Eine neue Funktion `dauer_parsen(text: &str) -> Result<u64, String>` ergänzen, das Gegenstück dazu: liest Dauern wie `"1h30m"`, `"90s"` oder `"2d 4h"` (Einheiten `d`, `h`, `m`, `s`, Zahl davor, Leerzeichen zwischen den Teilen erlaubt) und liefert Sekunden. Leere Eingabe, Zahl ohne Einheit, unbekannte Einheit und Überlauf von u64 sind ein `Err`.
2. Das Crate vollständig dokumentieren: Crate-Kommentar (`//!`), Doc-Kommentar zu jeder öffentlichen Funktion, jeweils mit einem Doctest als Beispiel. `RUSTFLAGS="-D missing-docs" cargo build` muss durchlaufen, `cargo test` (inkl. Doctests) grün sein.
