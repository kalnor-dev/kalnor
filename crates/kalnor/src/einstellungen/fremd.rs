//! Schmale Parser und Bereinigung fuer Fremdausgaben des Einstellungs-Assistenten (Grundform,
//! Paket P2): Versionszeilen der Abo-CLIs, bereinigte Anzeigetexte und kopierbare Befehle.
//!
//! Fremdtext (Versionszeile, Modell-ID eines lokalen Servers, Anzeigename eines eigenen
//! Anbieters) wird beim Einlesen bereinigt und gekuerzt, nie durchgereicht. Ein kopierbarer
//! Befehl ist eine eigene Vertrauensgrenze (der Anwender fuegt ihn in eine Shell ein): jeder
//! Bezeichner wird streng geprueft, jedes Argument POSIX- und Fish-kompatibel quotiert.

use crate::terminal::terminal_sicher_zeile;

/// Hoechstlaenge einer Zeichenkette aus Fremdquellen in Zeichen.
pub const TEXT_MAX: usize = 200;
/// Hoechstlaenge einer Versionsnummer in Zeichen.
const VERSION_MAX: usize = 64;

/// Bereinigt Fremdtext fuer die Anzeige: Steuer- und Bidi-Zeichen weg, einzeilig, Geheimnisse
/// (Werte der Schluesselvariablen, Schluesselmuster) geschwaerzt, hoechstens [`TEXT_MAX`]
/// Zeichen. Nichts Ungefiltertes aus Fremdquellen erreicht die Anzeige.
#[must_use]
pub fn bereinigen(text: &str) -> String {
    let sicher = terminal_sicher_zeile(text);
    kalnor_security::filtern(&sicher)
        .chars()
        .take(TEXT_MAX)
        .collect()
}

/// Nur der Dateiname einer Modell-ID: ein Server kann einen Pfad als ID melden, der nie
/// angezeigt wird (K1).
#[must_use]
pub fn modellname_anzeige(id: &str) -> String {
    let name = id.rsplit(['/', '\\']).next().unwrap_or_default();
    bereinigen(name)
}

/// Ob `wort` wie eine Versionsnummer aussieht: Ziffern mit mindestens einem Punkt, danach
/// ein optionaler Zusatz aus `[A-Za-z0-9.+-]`.
fn ist_version(wort: &str) -> bool {
    let wort = wort.trim_start_matches('v');
    let Some(erstes) = wort.chars().next() else {
        return false;
    };
    erstes.is_ascii_digit()
        && wort.contains('.')
        && wort.len() <= VERSION_MAX
        && wort
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
        && wort
            .split('.')
            .next()
            .is_some_and(|major| !major.is_empty() && major.chars().all(|c| c.is_ascii_digit()))
}

/// Zieht die Versionsnummer aus der Ausgabe von `<programm> --version`: nur die erste Zeile,
/// bereinigt, das erste Wort in Versionsform (`2.4.1`, `0.61.0-beta.1`). Eine Ausgabe ohne
/// solches Wort ergibt `None` (Programm gefunden, Version nicht lesbar), nie freier Text.
#[must_use]
pub fn version_aus_ausgabe(ausgabe: &str) -> Option<String> {
    let zeile = ausgabe.lines().next()?;
    let zeile: String = terminal_sicher_zeile(zeile)
        .chars()
        .take(VERSION_MAX)
        .collect();
    zeile
        .split_whitespace()
        .find(|w| ist_version(w))
        .map(|w| w.trim_start_matches('v').to_owned())
}

/// Quotiert ein Argument POSIX- und Fish-kompatibel: einfache Anfuehrungszeichen, wobei `'` als
/// `'\''` und `\` als `'\\'` ausserhalb der einfachen Anfuehrungszeichen maskiert werden (wirkt
/// identisch in `sh`, `bash`, `zsh` und `fish`).
#[must_use]
pub fn fish_quote(arg: &str) -> String {
    let mut aus = String::with_capacity(arg.len() + 2);
    aus.push('\'');
    for zeichen in arg.chars() {
        match zeichen {
            '\'' => aus.push_str("'\\''"),
            '\\' => aus.push_str("'\\\\'"),
            _ => aus.push(zeichen),
        }
    }
    aus.push('\'');
    aus
}

/// Ob `name` ein zulaessiger Servername fuer `kalnor local add` ist (wie `Server::pruefen`,
/// zusaetzlich nie mit `-` am Anfang, damit er keine Option wird).
fn servername_gueltig(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Kopierbarer Befehl `kalnor local add NAME --kind ART --url URL` fuer einen erkannten
/// Server. Name, Art und Adresse werden vorher streng geprueft; bei einem Verstoss gibt es
/// keinen Befehl.
#[must_use]
pub fn kopierbefehl_local_add(name: &str, kind: &str, url: &str) -> Option<String> {
    let url_ok = url.starts_with("http://127.0.0.1:")
        && url["http://127.0.0.1:".len()..]
            .chars()
            .all(|c| c.is_ascii_digit());
    if !servername_gueltig(name) || !crate::lokal::ARTEN.contains(&kind) || !url_ok {
        return None;
    }
    Some(format!(
        "kalnor local add {} --kind {} --url {}",
        fish_quote(name),
        fish_quote(kind),
        fish_quote(url)
    ))
}

/// Ob `name` eine zulaessige Schluesselvariable ist (`GROSSBUCHSTABEN_API_KEY`), bevor sie in
/// einen kopierbaren Befehl kommt.
#[must_use]
pub fn schluesselvariable_gueltig(name: &str) -> bool {
    name.len() <= 64
        && name.ends_with("_API_KEY")
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && name.starts_with(|c: char| c.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_aus_der_ersten_zeile() {
        assert_eq!(
            version_aus_ausgabe("2.4.1 (Claude Code)\nzweite Zeile 9.9.9"),
            Some("2.4.1".to_owned())
        );
        assert_eq!(
            version_aus_ausgabe("codex-cli 0.61.0\n"),
            Some("0.61.0".to_owned())
        );
        assert_eq!(
            version_aus_ausgabe("tool v1.2.3-beta.1"),
            Some("1.2.3-beta.1".to_owned())
        );
    }

    #[test]
    fn version_ohne_versionswort_ist_none_und_nie_freier_text() {
        assert_eq!(version_aus_ausgabe(""), None);
        assert_eq!(version_aus_ausgabe("Hallo Welt"), None);
        assert_eq!(version_aus_ausgabe("42"), None);
        assert_eq!(version_aus_ausgabe("\n1.2.3"), None);
    }

    #[test]
    fn version_bereinigt_steuerzeichen_und_kappt() {
        let boese = "\x1b]52;c;ZXZpbA==\x07 1.2.3\u{202e}";
        let v = version_aus_ausgabe(boese).unwrap();
        assert_eq!(v, "1.2.3");
        let lang = format!("{} 1.0.0", "x".repeat(10_000));
        assert_eq!(version_aus_ausgabe(&lang), None);
        // Ein Versionswort aus Fremdzeichen wird nicht angenommen.
        assert_eq!(version_aus_ausgabe("1.2.3;rm -rf /"), None);
    }

    #[test]
    fn bereinigen_entfernt_steuerfolgen_und_kuerzt() {
        let t = bereinigen("m\x1b[2J\x1b]52;c;ZXZpbA==\x07x\u{202e}\n y");
        assert!(!t.chars().any(char::is_control), "{t:?}");
        assert!(!t.contains('\u{202e}'));
        assert_eq!(bereinigen(&"a".repeat(10_000)).chars().count(), TEXT_MAX);
    }

    #[test]
    fn bereinigen_schwaerzt_schluesselmuster() {
        let openai_probe = format!(
            "Modell mit Bearer {}{} im Namen",
            "sk-", "abcdefghijklmnopqrstuvwxyz0123456789ABCD"
        );
        let t = bereinigen(&openai_probe);
        assert!(!t.contains("abcdefghijklmnopqrstuvwxyz0123456789"), "{t}");
        let gh_probe = format!(
            "api_key={}{} x",
            "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"
        );
        let t = bereinigen(&gh_probe);
        assert!(!t.contains("abcdefghijklmnopqrstuvwxyz0123456789"), "{t}");
    }

    #[test]
    fn modellname_zeigt_nie_einen_pfad() {
        assert_eq!(modellname_anzeige("/home/x/models/q.gguf"), "q.gguf");
        assert_eq!(modellname_anzeige("C:\\m\\q.gguf"), "q.gguf");
        assert_eq!(modellname_anzeige("qwen3:8b"), "qwen3:8b");
    }

    #[test]
    fn kopierbefehl_nur_fuer_gueltige_bezeichner() {
        assert_eq!(
            kopierbefehl_local_add("lmstudio", "lmstudio", "http://127.0.0.1:1234").unwrap(),
            "kalnor local add 'lmstudio' --kind 'lmstudio' --url 'http://127.0.0.1:1234'"
        );
        for name in ["a;b", "a`b`", "a$(x)", "a b", "a\nb", "-x", "", "Gross"] {
            assert!(
                kopierbefehl_local_add(name, "ollama", "http://127.0.0.1:1").is_none(),
                "{name:?}"
            );
        }
        assert!(kopierbefehl_local_add("x", "evil", "http://127.0.0.1:1").is_none());
        assert!(kopierbefehl_local_add("x", "ollama", "http://example.com:1").is_none());
        assert!(kopierbefehl_local_add("x", "ollama", "http://127.0.0.1:1;x").is_none());
    }

    #[test]
    fn fish_quote_maskiert_posix_und_fish_kompatibel() {
        assert_eq!(fish_quote("a'b"), "'a'\\''b'");
        assert_eq!(fish_quote("a'b\\c"), "'a'\\''b'\\\\'c'");
        assert_eq!(fish_quote("$(x) `y`"), "'$(x) `y`'");

        for shell in ["sh", "bash", "zsh", "fish"] {
            let Ok(status) = std::process::Command::new(shell)
                .args(["-c", "true"])
                .status()
            else {
                continue;
            };
            if !status.success() {
                continue;
            }
            for probe in [
                "einfach",
                "a'b",
                "a'b\\c",
                "trailing\\",
                "doppelt\\\\bs",
                "$(x) `y`",
            ] {
                let quotiert = fish_quote(probe);
                let aus = std::process::Command::new(shell)
                    .args(["-c", &format!("printf '%s' {quotiert}")])
                    .output()
                    .unwrap();
                assert!(aus.status.success(), "{shell} failed for {probe:?}");
                assert_eq!(
                    String::from_utf8(aus.stdout).unwrap(),
                    probe,
                    "{shell} mismatch for {probe:?} ({quotiert})"
                );
            }
        }
    }

    #[test]
    fn schluesselvariable_nur_nach_muster() {
        assert!(schluesselvariable_gueltig("DEEPSEEK_API_KEY"));
        assert!(!schluesselvariable_gueltig("deepseek_api_key"));
        assert!(!schluesselvariable_gueltig("X; rm_API_KEY"));
        assert!(!schluesselvariable_gueltig("TOKEN"));
    }
}
