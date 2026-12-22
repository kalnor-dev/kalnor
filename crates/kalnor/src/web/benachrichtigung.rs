//! Serverseitige Linux-Desktop-Benachrichtigungen ueber `org.freedesktop.Notifications`
//! (D-Bus, via `zbus`).
//!
//! Grundsaetze:
//! - Non-blocking: Versand laeuft in einem eigenen `tokio::spawn`-Task mit kurzer Frist.
//! - Strikt fail-open: ohne Session-Bus, im Headless-Betrieb oder in Tests gibt es nie
//!   einen Fehler und nie einen Abbruch.
//! - Abschaltbar per `KALNOR_NO_NOTIFY=1` (in Tests standardmaessig unterdrueckt).
//! - Datenschutz: nur knapper, geheimnisgefilterter, einzeiliger und Markup-bereinigter
//!   Titel plus Status — nie Prompts, Werkzeug-Argumente, Dateiinhalte oder Geheimnisse.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use kalnor_ledger::StateStore;
use kalnor_protokoll::RunId;

/// Maximale Zeichenzahl des Auftragstitels in der Benachrichtigung.
const MAX_TITEL_ZEICHEN: usize = 80;
/// Maximale Zeichenzahl des Benachrichtigungstexts.
const MAX_BODY_ZEICHEN: usize = 180;
/// Frist fuer den D-Bus-Aufruf, damit ein haengender Daemon nie Aufgaben blockiert.
#[cfg(target_os = "linux")]
const DBUS_FRIST: Duration = Duration::from_secs(3);
/// Prueftakt fuer laufende Kinder (Erkennung von `waiting_input` / `waiting_plan_approval`).
const WAECHTER_TAKT: Duration = Duration::from_millis(500);

/// Wichtige Web-Ereignisse, fuer die eine Desktop-Benachrichtigung gesendet wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EreignisArt {
    LaufFertig,
    LaufFehlgeschlagen,
    FreigabeBenoetigt,
    PlanWartetAufFreigabe,
}

impl EreignisArt {
    #[must_use]
    pub(super) fn kopfzeile(self) -> &'static str {
        match self {
            Self::LaufFertig => "Kalnor — Lauf abgeschlossen",
            Self::LaufFehlgeschlagen => "Kalnor — Lauf fehlgeschlagen",
            Self::FreigabeBenoetigt => "Kalnor — Freigabe benötigt",
            Self::PlanWartetAufFreigabe => "Kalnor — Plan wartet auf Freigabe",
        }
    }

    #[must_use]
    pub(super) fn standard_status(self) -> &'static str {
        match self {
            Self::LaufFertig => "Abgeschlossen",
            Self::LaufFehlgeschlagen => "Fehlgeschlagen",
            Self::FreigabeBenoetigt => "Wartet auf Freigabe",
            Self::PlanWartetAufFreigabe => "Plan wartet auf Freigabe",
        }
    }

    #[must_use]
    fn dringlichkeit(self) -> u8 {
        match self {
            // Normal (1) fuer alle Ereignisse, damit KDE Plasma Benachrichtigungen
            // regulaer in die Historie uebernimmt und nicht dauerhaft blockiert.
            Self::LaufFertig
            | Self::LaufFehlgeschlagen
            | Self::FreigabeBenoetigt
            | Self::PlanWartetAufFreigabe => 1,
        }
    }
}

/// Fertig bereinigte, unverfaengliche Benachrichtigung fuer `org.freedesktop.Notifications`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Meldung {
    pub summary: String,
    pub body: String,
    pub urgency: u8,
}

/// Prueft anhand eines Variablenwerts (`KALNOR_NO_NOTIFY`), ob Benachrichtigungen
/// abgeschaltet sind. Wahr fuer `1`, `true`, `yes`, `on` (Gross-/Kleinschreibung egal).
#[must_use]
pub(super) fn ist_deaktiviert_wert(wert: Option<&str>) -> bool {
    let Some(roh) = wert else {
        return false;
    };
    matches!(
        roh.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Sind Desktop-Benachrichtigungen in dieser Prozessumgebung aktiv?
#[must_use]
pub(super) fn ist_aktiv() -> bool {
    if cfg!(test) {
        return false;
    }
    let wert = std::env::var("KALNOR_NO_NOTIFY").ok();
    !ist_deaktiviert_wert(wert.as_deref())
}

/// Bereinigt beliebigen Text fuer eine Desktop-Benachrichtigung:
/// 1. Geheimnisfilter (`kalnor_geheimnis::filtern`)
/// 2. Entfernt ANSI-Escape-Sequenzen, Steuerzeichen und Unicode-Bidi-Steuerzeichen
/// 3. Zweiter Geheimnisfilter-Durchlauf (falls ein Escape-Code eine Wortgrenze verdeckte)
/// 4. Glaettet Leerraum auf eine Zeile und kuerzt auf `max_zeichen`
/// 5. Maskiert `&`, `<`, `>` gegen Pango-/HTML-Markup-Injection in Benachrichtigungs-Daemons
#[must_use]
pub(super) fn bereinige_text(roh: &str, max_zeichen: usize) -> String {
    let erst = kalnor_geheimnis::filtern(roh);
    // Erst Zeilenumbrueche als Leerraum erhalten, dann ANSI-Sequenzen/Steuerzeichen entfernen.
    let ohne_zeilenbruch: String = erst
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let sicher_zeile = crate::terminal::terminal_sicher_zeile(&ohne_zeilenbruch);
    let gefiltert = kalnor_geheimnis::filtern(&sicher_zeile);
    let einzeilig = gefiltert.split_whitespace().collect::<Vec<_>>().join(" ");
    let gekuerzt = if einzeilig.chars().count() <= max_zeichen {
        einzeilig
    } else {
        let grenze = max_zeichen.saturating_sub(1);
        let kopf: String = einzeilig.chars().take(grenze).collect();
        format!("{kopf}…")
    };
    let mut sicher = String::with_capacity(gekuerzt.len());
    for c in gekuerzt.chars() {
        match c {
            '&' => sicher.push_str("&amp;"),
            '<' => sicher.push_str("&lt;"),
            '>' => sicher.push_str("&gt;"),
            andere => sicher.push(andere),
        }
    }
    sicher
}

/// Formatiert eine sichere, knappe Benachrichtigung ohne sensible Inhalte.
#[must_use]
pub(super) fn formatiere_meldung(
    art: EreignisArt,
    titel: Option<&str>,
    status: Option<&str>,
) -> Meldung {
    let summary = art.kopfzeile().to_owned();
    let status_text = bereinige_text(status.unwrap_or(art.standard_status()), 60);
    let titel_text = titel
        .map(|t| bereinige_text(t, MAX_TITEL_ZEICHEN))
        .filter(|t| !t.is_empty());
    let roh_body = match titel_text {
        Some(t) => format!("{t} · {status_text}"),
        None => status_text,
    };
    let body = if roh_body.chars().count() <= MAX_BODY_ZEICHEN {
        roh_body
    } else {
        let kopf: String = roh_body
            .chars()
            .take(MAX_BODY_ZEICHEN.saturating_sub(1))
            .collect();
        format!("{kopf}…")
    };
    Meldung {
        summary,
        body,
        urgency: art.dringlichkeit(),
    }
}

/// Sendet eine Desktop-Benachrichtigung non-blocking (fire-and-forget, strikt fail-open).
pub(super) fn senden_nonblocking(art: EreignisArt, titel: Option<&str>, status: Option<&str>) {
    if !ist_aktiv() {
        return;
    }
    let meldung = formatiere_meldung(art, titel, status);
    tokio::spawn(async move {
        sende_dbus(meldung).await;
    });
}

/// Liest Zustand und kurzen Auftragstitel eines Laufs aus dem Ledger (synchron).
fn lese_lauf_kurzstand(
    daten: &std::path::Path,
    run_id: &RunId,
) -> Option<(String, Option<String>)> {
    let ledger = super::ledger_lesen(daten).ok()??;
    let zustand = ledger.zustand(run_id).ok()?.zustand;
    let titel = ledger
        .ereignisse_gefiltert(run_id)
        .ok()
        .and_then(|e| super::auftrags_titel(&e));
    Some((zustand, titel))
}

/// Meldet das Ende eines Laufs oder einer Kette anhand des finalen Ledger-Zustands.
/// Abgebrochene Laeufe (`cancelled`) erzeugen keine Benachrichtigung.
pub(super) async fn melde_laufende(daten: PathBuf, run_id_str: String, ist_kette: bool) {
    if !ist_aktiv() {
        return;
    }
    let Ok(run_id) = RunId::parse(&run_id_str) else {
        return;
    };
    let info = tokio::task::spawn_blocking(move || lese_lauf_kurzstand(&daten, &run_id))
        .await
        .ok()
        .flatten();
    let Some((zustand, titel)) = info else {
        return;
    };
    match zustand.as_str() {
        "succeeded" => {
            let status = if ist_kette {
                "Kette bereit"
            } else {
                "Abgeschlossen"
            };
            senden_nonblocking(EreignisArt::LaufFertig, titel.as_deref(), Some(status));
        }
        "failed" | "unknown" => {
            let status = if ist_kette {
                "Kette fehlgeschlagen"
            } else {
                "Fehlgeschlagen"
            };
            senden_nonblocking(
                EreignisArt::LaufFehlgeschlagen,
                titel.as_deref(),
                Some(status),
            );
        }
        _ => {}
    }
}

/// Beobachtet einen laufenden Einzel- oder Kettenlauf im Hintergrund auf Wartezustaende
/// (`waiting_input` bzw. `waiting_plan_approval`) und meldet jeden neuen Uebergang genau einmal.
/// Endet, sobald der Aufrufer den zurueckgegebenen `JoinHandle` abbricht.
pub(super) fn starte_wartezustand_waechter(
    daten: PathBuf,
    run_id_str: String,
    ziel_zustand: &'static str,
    art: EreignisArt,
) -> Option<tokio::task::JoinHandle<()>> {
    if !ist_aktiv() {
        return None;
    }
    let run_id = RunId::parse(&run_id_str).ok()?;
    Some(tokio::spawn(async move {
        let mut gemeldet = false;
        let mut takt = tokio::time::interval(WAECHTER_TAKT);
        takt.tick().await;
        loop {
            takt.tick().await;
            let pfad = daten.clone();
            let rid = run_id.clone();
            let info = tokio::task::spawn_blocking(move || lese_lauf_kurzstand(&pfad, &rid))
                .await
                .ok()
                .flatten();
            let Some((zustand, titel)) = info else {
                continue;
            };
            if zustand == ziel_zustand {
                if !gemeldet {
                    gemeldet = true;
                    senden_nonblocking(art, titel.as_deref(), None);
                }
            } else if crate::befehle::ist_terminal_zustand(&zustand) {
                break;
            } else {
                // Zurueck in `running`: eine spaetere erneute Freigabe darf wieder melden.
                gemeldet = false;
            }
        }
    }))
}

#[cfg(target_os = "linux")]
async fn sende_dbus(meldung: Meldung) {
    let fut = async move {
        let conn = zbus::connection::Builder::session().build().await.ok()?;
        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
        )
        .await
        .ok()?;
        let mut hints: HashMap<&str, zbus::Variant<'_>> = HashMap::new();
        hints.insert("urgency", zbus::Variant::U8(meldung.urgency));
        hints.insert("desktop-entry", zbus::Variant::from("kalnor"));
        let actions: Vec<&str> = Vec::new();
        let _id: u32 = proxy
            .call(
                "Notify",
                &(
                    "Kalnor",
                    0_u32,
                    "kalnor",
                    meldung.summary.as_str(),
                    meldung.body.as_str(),
                    actions,
                    hints,
                    5000_i32,
                ),
            )
            .await
            .ok()?;
        Some(())
    };
    let _ = tokio::time::timeout(DBUS_FRIST, fut).await;
}

#[cfg(not(target_os = "linux"))]
async fn sende_dbus(_meldung: Meldung) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_notify_umgebungswert_wird_korrekt_ausgewertet() {
        assert!(!ist_deaktiviert_wert(None));
        assert!(!ist_deaktiviert_wert(Some("")));
        assert!(!ist_deaktiviert_wert(Some("0")));
        assert!(!ist_deaktiviert_wert(Some("false")));
        assert!(ist_deaktiviert_wert(Some("1")));
        assert!(ist_deaktiviert_wert(Some(" 1 ")));
        assert!(ist_deaktiviert_wert(Some("true")));
        assert!(ist_deaktiviert_wert(Some("TRUE")));
        assert!(ist_deaktiviert_wert(Some("yes")));
        assert!(ist_deaktiviert_wert(Some("on")));
    }

    #[test]
    fn benachrichtigung_schwaerzt_geheimnisse_und_maskiert_markup_und_steuerzeichen() {
        let boese = "Fix <b>Login</b> mit sk-1234567890abcdef1234567890\n\x1b[31mBearer eyJhbGciOiJIUzI1NiJ9.abcdef123456\u{202e}";
        let meldung = formatiere_meldung(EreignisArt::LaufFertig, Some(boese), None);
        assert_eq!(meldung.summary, "Kalnor — Lauf abgeschlossen");
        assert!(!meldung.body.contains("sk-1234567890"), "{}", meldung.body);
        assert!(!meldung.body.contains("eyJhbGci"), "{}", meldung.body);
        assert!(!meldung.body.contains("<b>"), "{}", meldung.body);
        assert!(
            meldung.body.contains("&lt;b&gt;Login&lt;/b&gt;"),
            "{}",
            meldung.body
        );
        assert!(
            !meldung
                .body
                .chars()
                .any(|c| c.is_control() || c == '\u{202e}'),
            "{:?}",
            meldung.body
        );
    }

    #[test]
    fn benachrichtigung_kuerzt_lange_titel_und_handhabt_fehlenden_titel() {
        let lang = "a".repeat(300);
        let meldung = formatiere_meldung(EreignisArt::PlanWartetAufFreigabe, Some(&lang), None);
        assert_eq!(meldung.summary, "Kalnor — Plan wartet auf Freigabe");
        assert!(
            meldung.body.chars().count() <= MAX_BODY_ZEICHEN,
            "Laenge: {}",
            meldung.body.chars().count()
        );
        assert!(meldung.body.contains('…'));
        assert!(meldung.body.contains("Plan wartet auf Freigabe"));

        let ohne_titel = formatiere_meldung(EreignisArt::FreigabeBenoetigt, None, None);
        assert_eq!(ohne_titel.summary, "Kalnor — Freigabe benötigt");
        assert_eq!(ohne_titel.body, "Wartet auf Freigabe");
    }

    #[test]
    fn alle_vier_ereignisarten_haben_klare_deutsche_texte() {
        for (art, erwartet) in [
            (EreignisArt::LaufFertig, "Kalnor — Lauf abgeschlossen"),
            (
                EreignisArt::LaufFehlgeschlagen,
                "Kalnor — Lauf fehlgeschlagen",
            ),
            (EreignisArt::FreigabeBenoetigt, "Kalnor — Freigabe benötigt"),
            (
                EreignisArt::PlanWartetAufFreigabe,
                "Kalnor — Plan wartet auf Freigabe",
            ),
        ] {
            let m = formatiere_meldung(art, Some("Testauftrag"), None);
            assert_eq!(m.summary, erwartet);
            assert!(m.body.starts_with("Testauftrag · "));
            assert_eq!(m.urgency, 1);
        }
    }

    #[tokio::test]
    async fn dbus_versand_ohne_bus_ist_strikt_fail_open() {
        let meldung = formatiere_meldung(EreignisArt::LaufFertig, Some("Fail-Open-Test"), None);
        // Kein Session-Bus oder ungueltiger Bus: darf nie panicken oder blockieren.
        sende_dbus(meldung).await;
    }
}
