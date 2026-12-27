//! HTTP-Transport, Wiederholungen, Streaming-Anfragen und Abbruch-Warten.

use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use kalnor_protocol::FehlerKlasse;
use kalnor_runner::Abbruch;
use serde_json::{Value, json};

use crate::anzeige::AnzeigeStrom;
use crate::client::{ApiAntwort, ChatTransport, StromAbschluss, StromEreignis};
use crate::fehler::ProviderFehler;
use crate::fehlerklasse;
use crate::profil::{AnbieterProfil, NAME_LOKAL};
use crate::rohstrom::ProviderRohstrom;

use super::{PAUSEN, POLL_INTERVALL, ProviderLaufSpez};

pub(super) fn http_fehler(profil: &AnbieterProfil, antwort: &ApiAntwort) -> ProviderFehler {
    ProviderFehler::Http {
        status: antwort.status,
        code: antwort.fehler_code.clone(),
        detail: antwort.fehler_text.clone(),
        klasse: fehlerklasse::klassifiziere_antwort(profil, antwort).unwrap_or(FehlerKlasse::Other),
        retry_after: antwort.retry_after,
    }
}

/// Erkennt beim lokalen Anbieter ein fehlendes Modell (Ollama 404 bzw.
/// "not found" im Fehlertext).
pub(super) fn modell_fehlt_antwort(profil: &AnbieterProfil, antwort: &ApiAntwort) -> bool {
    profil.name == NAME_LOKAL
        && (antwort.status == 404
            || antwort
                .fehler_text
                .to_ascii_lowercase()
                .contains("not found"))
}

/// Bewertung einer Antwort fuer die Wiederholung.
pub(super) enum Bewertung {
    Erfolg,
    Wiederholen {
        retry_after: Option<u64>,
        letzter: ProviderFehler,
    },
    Ende(ProviderFehler),
}

/// Bewertet eine Antwort nach den Regeln je Fehlerklasse (Entwurf 4.3, Ebene 1):
/// `overloaded` (5xx, Netz) wird mit Pause wiederholt, `rate_limited` nach `Retry-After`,
/// sofern der Wert die Grenze des Profils nicht uebersteigt (sonst Ende mit `retry_after_ms`).
/// Alle anderen Klassen (Guthaben, Auth, Kontext, Inhaltsregel, ungueltige Anfrage, Fenster)
/// werden nie wiederholt.
pub(super) fn bewerte_antwort(
    profil: &AnbieterProfil,
    antwort: &ApiAntwort,
    versuch: usize,
    versuche: usize,
) -> Bewertung {
    match fehlerklasse::klassifiziere_antwort(profil, antwort) {
        None => Bewertung::Erfolg,
        Some(FehlerKlasse::Billing)
            if profil
                .quota_fehler
                .trifft_zu(antwort.status, antwort.fehler_code.as_deref()) =>
        {
            Bewertung::Ende(ProviderFehler::Guthaben)
        }
        Some(klasse @ (FehlerKlasse::Overloaded | FehlerKlasse::RateLimited)) => {
            let zu_lang = klasse == FehlerKlasse::RateLimited
                && antwort.retry_after.is_some_and(|sekunden| {
                    sekunden.saturating_mul(1000) > profil.fehler.max_retry_after_ms
                });
            if versuch + 1 < versuche && !zu_lang {
                Bewertung::Wiederholen {
                    retry_after: antwort.retry_after,
                    letzter: http_fehler(profil, antwort),
                }
            } else {
                Bewertung::Ende(http_fehler(profil, antwort))
            }
        }
        Some(_) => {
            if modell_fehlt_antwort(profil, antwort) {
                Bewertung::Ende(ProviderFehler::ModellFehlt(antwort.fehler_text.clone()))
            } else {
                Bewertung::Ende(http_fehler(profil, antwort))
            }
        }
    }
}

/// Prueft den Lauf unmittelbar vor einer Nebenwirkung. Ohne Zeitlimit beschraenkt
/// nur die Frist des jeweiligen Werkzeugs die Ausfuehrung.
pub(super) fn restzeit(
    abbruch: &Abbruch,
    ende: Option<Instant>,
) -> Result<Duration, ProviderFehler> {
    if abbruch.ist_gesetzt() {
        return Err(ProviderFehler::Abgebrochen);
    }
    let rest = ende.map_or(Duration::MAX, |t| {
        t.saturating_duration_since(Instant::now())
    });
    if rest.is_zero() {
        return Err(ProviderFehler::Zeitueberschritten);
    }
    Ok(rest)
}

/// Eine Wiederholung kann Geld kosten, auch wenn sie in derselben Modellrunde liegt.
pub(super) fn vor_anfrage(
    spez: &ProviderLaufSpez,
    abbruch: &Abbruch,
    ende: Option<Instant>,
) -> Result<(), ProviderFehler> {
    if let Some(gate) = &spez.kosten_gate {
        gate().map_err(ProviderFehler::Budget)?;
    }
    restzeit(abbruch, ende)?;
    Ok(())
}

/// Sendet die Anfrage mit begrenzter Wiederholung je Fehlerklasse (siehe
/// [`bewerte_antwort`]). Jede einzelne Anfrage laeuft in einem Arbeitsfaden; der Aufrufer
/// prueft das Abbruch-Handle alle 50 ms, damit `kalnor kill` nicht auf eine haengende
/// HTTP-Antwort warten muss.
pub(super) fn rufe_mit_wiederholung<T>(
    client: &Arc<T>,
    spez: &ProviderLaufSpez,
    url: &str,
    koerper: &Value,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    fehlversuch: &mut dyn FnMut(&ProviderFehler),
) -> Result<ApiAntwort, ProviderFehler>
where
    T: ChatTransport + Send + Sync + 'static,
{
    wiederhole(
        spez,
        abbruch,
        frist_ende,
        || {
            frage_unterbrechbar(
                client,
                &spez.profil,
                url,
                &spez.schluessel,
                koerper,
                abbruch,
                frist_ende,
            )
        },
        |antwort| antwort,
        fehlversuch,
    )
}

/// Ist ein Fehler ohne Antwort (Transport, Fehlerrahmen vor dem ersten Inhalt) wiederholbar?
pub(super) fn ist_wiederholbar(fehler: &ProviderFehler) -> bool {
    matches!(
        fehlerklasse::klasse_von(fehler),
        Some(FehlerKlasse::Overloaded | FehlerKlasse::RateLimited)
    ) && !matches!(fehler, ProviderFehler::Strom(grund) if grund == "ungueltig" || grund == "zu_gross")
}

/// Wiederholungsschleife fuer beliebige Anfragearten; `antwort_von` liefert die HTTP-Antwort
/// zur Bewertung. Ein Strom, der nach dem ersten Inhalt scheitert, kommt als `Ok` zurueck und
/// wird damit nie wiederholt.
pub(super) fn wiederhole<R>(
    spez: &ProviderLaufSpez,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    mut aufruf: impl FnMut() -> Result<R, ProviderFehler>,
    antwort_von: impl Fn(&R) -> &ApiAntwort,
    fehlversuch: &mut dyn FnMut(&ProviderFehler),
) -> Result<R, ProviderFehler> {
    let profil = &spez.profil;
    let versuche = profil.versuche.max(1);
    let mut retry_after: Option<u64> = None;
    // Letzter wiederholbarer HTTP-Fehler: Ergebnis, wenn die Pause das Zeitlimit sprengt.
    let mut letzter: Option<ProviderFehler> = None;
    for versuch in 0..versuche {
        if versuch > 0 {
            let pause = pause_dauer(versuch - 1, retry_after, profil);
            if let Some(ende) = frist_ende
                && pause >= ende.saturating_duration_since(Instant::now())
            {
                // Die Pause passt nicht mehr in das Zeitlimit des Laufs: sofort enden.
                return Err(letzter.unwrap_or(ProviderFehler::Zeitueberschritten));
            }
            if warte_pause(pause, abbruch) {
                return Err(ProviderFehler::Abgebrochen);
            }
        }
        vor_anfrage(spez, abbruch, frist_ende)?;
        retry_after = None;
        match aufruf() {
            Ok(ergebnis) => {
                match bewerte_antwort(profil, antwort_von(&ergebnis), versuch, versuche) {
                    Bewertung::Erfolg => return Ok(ergebnis),
                    Bewertung::Wiederholen {
                        retry_after: nach,
                        letzter: fehler,
                    } => {
                        retry_after = nach;
                        letzter = Some(fehler);
                    }
                    Bewertung::Ende(fehler) => return Err(fehler),
                }
            }
            Err(ProviderFehler::Abgebrochen) => return Err(ProviderFehler::Abgebrochen),
            Err(fehler) => {
                fehlversuch(&fehler);
                // Nur Ausfaelle wiederholen (Netz, Ueberlast, Rate-Limit): ein Fehlerrahmen
                // mit Guthaben, Auth, Kontext oder Inhaltsregel endet sofort.
                if versuch + 1 < versuche && ist_wiederholbar(&fehler) {
                    if let ProviderFehler::Http {
                        retry_after: nach, ..
                    } = &fehler
                    {
                        retry_after = *nach;
                    }
                    letzter = Some(fehler);
                    continue;
                }
                return Err(fehler);
            }
        }
    }
    Err(ProviderFehler::Netzwerk(
        "Wiederholung erschoepft".to_owned(),
    ))
}

/// Grund fuer `ende` der Live-Datei.
pub(super) fn strom_grund(fehler: &ProviderFehler) -> &'static str {
    match fehler {
        ProviderFehler::Abgebrochen | ProviderFehler::Zeitueberschritten => "abbruch",
        _ => "fehler",
    }
}

/// Antwort 400 oder 422 auf eine Anfrage mit `stream_options`: genau ein Versuch ohne das
/// Feld, unabhaengig vom Meldungstext (nicht jeder Server nennt das Feld; ein echter
/// Anfragefehler kostet so nur einen zweiten, ebenfalls abgelehnten Versuch).
pub(super) fn lehnt_stream_options_ab(antwort: &ApiAntwort) -> bool {
    matches!(antwort.status, 400 | 422)
}

/// Sendet die Anfrage als Strom, mit denselben Wiederholungsregeln wie die fertige Antwort,
/// solange noch kein Inhalt kam. Ein Server, der `stream_options` ablehnt, bekommt genau
/// einen zweiten Versuch ohne das Feld (und fuer den Rest des Laufs keins mehr).
#[allow(clippy::too_many_arguments)]
pub(super) fn rufe_strom<T>(
    transport: &T,
    spez: &ProviderLaufSpez,
    url: &str,
    koerper: &Value,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    anzeige: &mut AnzeigeStrom,
    rohstrom: &mut Option<ProviderRohstrom>,
    ohne_usage_option: &mut bool,
) -> Result<StromAbschluss, ProviderFehler>
where
    T: ChatTransport + ?Sized,
{
    let profil = &spez.profil;
    let schluessel = &spez.schluessel;
    let mut sink = |ereignis: StromEreignis| {
        match ereignis {
            StromEreignis::Text(text) => anzeige.text(&text),
            StromEreignis::Takt => anzeige.takt(),
        }
        // Diagnosezeile (nur gefilterter Text) im Takt von 20 Ereignissen oder 1 s; ein
        // Schreibfehler stoert den Strom nicht (die Antwortzeile meldet ihn am Ende).
        if let Some(rohstrom) = rohstrom.as_mut()
            && let Some((text, ereignisse)) = anzeige.chunk_nehmen(false)
        {
            let _ = rohstrom.zeile(&json!({"direction":"chunk","text": text,"events": ereignisse}));
            let _ = rohstrom.leeren();
        }
    };
    wiederhole(
        spez,
        abbruch,
        frist_ende,
        || {
            let mut anfrage = koerper.clone();
            // Nach einer Ablehnung gilt der Verzicht fuer den Rest des Laufs, auch fuer
            // Wiederholungen dieser Anfrage.
            if *ohne_usage_option && let Some(felder) = anfrage.as_object_mut() {
                felder.remove("stream_options");
            }
            let mut ergebnis = transport.post_stream(
                url, profil, schluessel, &anfrage, &mut sink, abbruch, frist_ende,
            )?;
            if lehnt_stream_options_ab(&ergebnis.antwort)
                && let Some(felder) = anfrage.as_object_mut()
                && felder.remove("stream_options").is_some()
            {
                *ohne_usage_option = true;
                vor_anfrage(spez, abbruch, frist_ende)?;
                ergebnis = transport.post_stream(
                    url, profil, schluessel, &anfrage, &mut sink, abbruch, frist_ende,
                )?;
            }
            Ok(ergebnis)
        },
        |ergebnis| &ergebnis.antwort,
        &mut |_| {},
    )
}

/// Fuehrt eine einzelne Anfrage in einem Arbeitsfaden aus und wartet mit
/// 50-ms-Frist am Kanal. Bei Abbruch bleibt der Faden als Waise zurueck und
/// endet spaetestens mit dem Prozess.
pub(super) fn frage_unterbrechbar<T>(
    client: &Arc<T>,
    profil: &AnbieterProfil,
    url: &str,
    schluessel: &str,
    koerper: &Value,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
) -> Result<ApiAntwort, ProviderFehler>
where
    T: ChatTransport + Send + Sync + 'static,
{
    let (sender, empfaenger) = sync_channel::<Result<ApiAntwort, ProviderFehler>>(1);
    let client = Arc::clone(client);
    let profil = profil.clone();
    let url = url.to_owned();
    let schluessel = schluessel.to_owned();
    let koerper = koerper.clone();
    std::thread::spawn(move || {
        let _ = sender.send(client.post_json(&url, &profil, &schluessel, &koerper));
    });
    loop {
        if abbruch.ist_gesetzt() {
            return Err(ProviderFehler::Abgebrochen);
        }
        // Das Zeitlimit des Laufs gilt auch fuer eine haengende Antwort; der Arbeitsfaden bleibt
        // bis zum Transport-Timeout als Waise zurueck.
        if frist_ende.is_some_and(|ende| Instant::now() >= ende) {
            return Err(ProviderFehler::Zeitueberschritten);
        }
        match empfaenger.recv_timeout(POLL_INTERVALL) {
            Ok(ergebnis) => return ergebnis,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ProviderFehler::Netzwerk(
                    "Transport thread exited without response".to_owned(),
                ));
            }
        }
    }
}

/// Laenge der Pause vor Versuch `index + 2`: Basispause, durch `Retry-After` bis zur Grenze
/// des Profils verlaengert.
pub(super) fn pause_dauer(
    index: usize,
    retry_after: Option<u64>,
    profil: &AnbieterProfil,
) -> Duration {
    let basis = PAUSEN[index.min(PAUSEN.len() - 1)];
    match retry_after {
        Some(sekunden) => basis.max(Duration::from_millis(
            sekunden
                .saturating_mul(1000)
                .min(profil.fehler.max_retry_after_ms),
        )),
        None => basis,
    }
}

/// Wartet eine Pause; liefert `true`, wenn zwischendurch abgebrochen wurde.
pub(super) fn warte_pause(warte: Duration, abbruch: &Abbruch) -> bool {
    let ende = Instant::now() + warte;
    loop {
        if abbruch.ist_gesetzt() {
            return true;
        }
        if Instant::now() >= ende {
            return false;
        }
        let rest = ende.saturating_duration_since(Instant::now());
        std::thread::sleep(rest.min(POLL_INTERVALL));
    }
}
