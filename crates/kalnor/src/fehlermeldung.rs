//! Verstaendliche deutsche Meldungen zu `run_finished.failure` (contract 0.20.0) fuer
//! Terminal, Chat, Kettenende und Web. Reine Funktionen; enthalten nie Freitext des Anbieters.

use kalnor_protokoll::{FehlerKlasse, LaufFehler, Wert};
use time::OffsetDateTime;

/// Zeitpunkt (Unix-Sekunden) als `JJJJ-MM-TT HH:MM UTC`.
fn utc_text(unix: u64) -> Option<String> {
    let zeit = OffsetDateTime::from_unix_timestamp(i64::try_from(unix).ok()?).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        zeit.year(),
        u8::from(zeit.month()),
        zeit.day(),
        zeit.hour(),
        zeit.minute()
    ))
}

/// Dauer grob und deutsch (`2 min`, `1 h 20 min`, `45 s`).
#[must_use]
pub fn dauer_text(sekunden: u64) -> String {
    if sekunden < 60 {
        return format!("{sekunden} s");
    }
    let minuten = sekunden.div_ceil(60);
    if minuten < 60 {
        return format!("{minuten} min");
    }
    let (h, m) = (minuten / 60, minuten % 60);
    if m == 0 {
        format!("{h} h")
    } else {
        format!("{h} h {m} min")
    }
}

fn hinweis(f: &LaufFehler, jetzt_unix: Option<u64>) -> String {
    match f.class {
        FehlerKlasse::Overloaded => "Später erneut versuchen.".to_owned(),
        FehlerKlasse::RateLimited => match f.retry_after_ms {
            Wert::Bekannt(ms) => format!(
                "Der Anbieter nennt eine Wartezeit von {}; danach erneut versuchen.",
                dauer_text(ms.div_ceil(1000))
            ),
            Wert::Unbekannt => "Kurz warten und erneut versuchen.".to_owned(),
        },
        FehlerKlasse::QuotaWindow => match f.resets_at {
            Wert::Bekannt(reset) => {
                let ab = utc_text(reset).unwrap_or_else(|| reset.to_string());
                match jetzt_unix {
                    None => format!("Zurückgesetzt um {ab}."),
                    Some(jetzt) if reset > jetzt => {
                        format!("Zurückgesetzt um {ab} (in {}).", dauer_text(reset - jetzt))
                    }
                    Some(_) => format!("Zurückgesetzt seit {ab}; erneut versuchen."),
                }
            }
            Wert::Unbekannt => "Reset-Zeit unbekannt.".to_owned(),
        },
        FehlerKlasse::Billing => "Guthaben oder Zahlungsart beim Anbieter prüfen.".to_owned(),
        FehlerKlasse::Auth => {
            "Schlüssel und Berechtigung prüfen; Kalnor wiederholt nicht.".to_owned()
        }
        FehlerKlasse::ContextLength => {
            "Eingabe kürzen oder ein Modell mit größerem Kontext wählen.".to_owned()
        }
        FehlerKlasse::Policy => "Auftrag anders formulieren; Kalnor wiederholt nicht.".to_owned(),
        FehlerKlasse::InvalidRequest => "Modellname oder Optionen prüfen.".to_owned(),
        FehlerKlasse::Other => {
            "Technische Details unten prüfen; bei wiederholtem Fehler ein neues Gespräch oder anderes Modell starten."
                .to_owned()
        }
    }
}

/// Meldung zu einer Fehlerursache, z. B. `Anbieter überlastet oder nicht erreichbar
/// (deepseek, deepseek-flash, HTTP 503). Später erneut versuchen.`
#[must_use]
pub fn meldung(f: &LaufFehler, jetzt_unix: u64) -> String {
    meldung_mit(f, Some(jetzt_unix))
}

/// Zeitlose Meldung fuer gespeicherte Texte (Ledger): nur absolute UTC-Zeit, keine relative
/// Restdauer, die beim Lesen veraltet waere.
#[must_use]
pub fn meldung_absolut(f: &LaufFehler) -> String {
    meldung_mit(f, None)
}

fn meldung_mit(f: &LaufFehler, jetzt_unix: Option<u64>) -> String {
    let mut teile = vec![f.provider.clone()];
    if let Wert::Bekannt(modell) = &f.model {
        teile.push(modell.clone());
    }
    if let Wert::Bekannt(status) = f.http_status {
        teile.push(format!("HTTP {status}"));
    }
    if let Wert::Bekannt(code) = &f.code {
        teile.push(code.clone());
    }
    let kopf = format!("{} ({})", f.class.beschreibung(), teile.join(", "));
    let rest = hinweis(f, jetzt_unix);
    if rest.is_empty() {
        format!("{kopf}.")
    } else {
        format!("{kopf}. {rest}")
    }
}

/// Wie `meldung` mit der aktuellen Zeit.
#[must_use]
pub fn meldung_jetzt(f: &LaufFehler) -> String {
    meldung(f, crate::befehle::jetzt_unix())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fehler(klasse: FehlerKlasse) -> LaufFehler {
        LaufFehler::neu(klasse, "deepseek")
    }

    #[test]
    fn jede_klasse_hat_eine_meldung_mit_anbieter() {
        for klasse in FehlerKlasse::ALLE {
            let text = meldung(&fehler(klasse), 0);
            assert!(text.contains(klasse.beschreibung()), "{text}");
            assert!(text.contains("deepseek"), "{text}");
            assert!(text.ends_with('.'), "{text}");
        }
    }

    #[test]
    fn fenster_nennt_reset_zeit_und_restdauer() {
        let mut f = LaufFehler::neu(FehlerKlasse::QuotaWindow, "claude");
        f.resets_at = Wert::Bekannt(1_794_099_000);
        let text = meldung(&f, 1_794_099_000 - 4_800);
        assert!(text.contains("2026-11-"), "{text}");
        assert!(text.contains("UTC"), "{text}");
        assert!(text.contains("in 1 h 20 min"), "{text}");
        assert!(meldung(&f, 1_794_099_001).contains("Zurückgesetzt seit"));
        let absolut = meldung_absolut(&f);
        assert!(
            absolut.contains("Zurückgesetzt um") && !absolut.contains("(in "),
            "{absolut}"
        );
        f.resets_at = Wert::Unbekannt;
        assert!(meldung(&f, 0).contains("Reset-Zeit unbekannt"));
    }

    #[test]
    fn rate_limit_nennt_wartezeit_und_status() {
        let mut f = fehler(FehlerKlasse::RateLimited);
        f.http_status = Wert::Bekannt(429);
        f.retry_after_ms = Wert::Bekannt(120_000);
        let text = meldung(&f, 0);
        assert!(
            text.contains("HTTP 429") && text.contains("2 min"),
            "{text}"
        );
    }

    #[test]
    fn dauer_text_rundet_auf() {
        assert_eq!(dauer_text(45), "45 s");
        assert_eq!(dauer_text(61), "2 min");
        assert_eq!(dauer_text(3600), "1 h");
        assert_eq!(dauer_text(4800), "1 h 20 min");
    }
}
