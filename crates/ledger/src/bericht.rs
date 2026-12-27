//! Berichte: Summen je Lauf und je Zeitraum. Unbekannte Werte werden nie zu
//! Null, sondern als Anzahl unbekannter Requests je Feld gezaehlt.

use std::collections::BTreeSet;

use kalnor_protocol::ereignis::LaufEndStatus;
use kalnor_protocol::{Ereignis, Payload, Wert};
use serde::Serialize;

use crate::projektion::{Billing, Projektion, Request};

/// Zeitfilter fuer Verbrauchsberichte. Kalendergrenzen werden in UTC bestimmt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Berichtszeitraum {
    /// Aktueller UTC-Kalendertag ab `00:00:00Z`.
    Heute,
    /// Laufende ISO-Woche ab Montag `00:00:00Z`.
    Woche,
    /// Laufender UTC-Kalendermonat ab dem 1. um `00:00:00Z`.
    Monat,
    /// Alle gespeicherten Eintraege ohne Zeitfilter.
    Gesamt,
}

impl Berichtszeitraum {
    /// UTC-Start der Periode; `None` bedeutet ohne Zeitfilter.
    #[must_use]
    pub fn start_utc(self, jetzt: time::OffsetDateTime) -> Option<time::OffsetDateTime> {
        let datum = jetzt.date();
        let start = match self {
            Self::Heute => datum,
            Self::Woche => {
                datum - time::Duration::days(i64::from(datum.weekday().number_days_from_monday()))
            }
            Self::Monat => time::Date::from_calendar_date(datum.year(), datum.month(), 1).ok()?,
            Self::Gesamt => return None,
        };
        Some(start.with_time(time::Time::MIDNIGHT).assume_utc())
    }
}

/// Aggregat je Backend und bedientem Modell (oder `unknown`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModellBericht {
    /// Normalisierter Backend-Name oder `"unknown"`.
    pub backend: String,
    /// Bedienendes Modell oder `"unknown"`.
    pub model: String,
    /// Herkunft der Zeile: `kalnor` (Ledger), `external` (interaktive
    /// Sitzungen ausserhalb von Kalnor) oder `all` (Summenzeilen).
    pub origin: String,
    /// Quelle der Zeile: `ledger`, `claude_code`, `codex_cli`, `archive` oder `all`.
    pub source: String,
    /// Maschine einer Archivzeile (`source` = `archive`); sonst nicht vorhanden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Anzahl eindeutiger Laeufe in dieser Gruppe.
    #[serde(rename = "run_count")]
    pub anzahl_laeufe: u64,
    /// Sitzungen (nur externe Zeilen; Ledger-Zeilen zaehlen Laeufe).
    #[serde(rename = "session_count")]
    pub anzahl_sitzungen: u64,
    /// Anzahl gezaehlter physischer Anfragen nach Deduplizierung.
    #[serde(rename = "request_count")]
    pub anzahl_requests: u64,
    /// Aufsummierte Token-Zaehler je Token-Art.
    pub tokens: TokenSummen,
    /// Aufsummierte Kosten je Spalte in Mikro-USD.
    #[serde(rename = "cost")]
    pub kosten: KostenSummen,
    /// Bekannte Request-Millisekunden; unbekannte Dauern werden separat gezaehlt.
    #[serde(rename = "duration_ms")]
    pub dauer_ms: FeldSumme,
    /// Ganzzahlige Tokens pro Sekunde ueber alle Anfragen mit bekannter Dauer
    /// und bekannter Ausgabe; unbekannt, wenn es keine solche Anfrage gibt.
    #[serde(rename = "tokens_per_s")]
    pub tokens_pro_sekunde: Wert<u64>,
    /// Interne Zuordnung fuer eindeutige Laufzaehler in Rollups.
    #[serde(skip)]
    pub run_ids: Vec<String>,
    /// Interne Dauersumme der Anfragen, die in die Rate eingehen.
    #[serde(skip)]
    pub rate_duration_ms: u64,
    /// Interne Ausgabesumme derselben Anfragen.
    #[serde(skip)]
    pub rate_output_tokens: u64,
}

/// Tokens pro Sekunde aus Ausgabe- und Dauersumme; unbekannt ohne Dauer.
#[must_use]
pub fn rate_aus(output: u64, dauer_ms: u64) -> Wert<u64> {
    if dauer_ms == 0 {
        return Wert::Unbekannt;
    }
    output
        .checked_mul(1000)
        .map_or(Wert::Unbekannt, |wert| Wert::Bekannt(wert / dauer_ms))
}

/// Erzeugt Modell-Aggregate aus Laufereignissen und deren Projektionen.
/// `jetzt` muss ein UTC-Zeitpunkt sein; der Filter gilt je `usage.ts`.
#[must_use]
pub fn bericht_je_backend_modell(
    laeufe: &[(Vec<Ereignis>, Projektion)],
    zeitraum: Berichtszeitraum,
    jetzt: time::OffsetDateTime,
) -> Vec<ModellBericht> {
    bericht_gruppiert(laeufe, zeitraum, jetzt, |_| ())
        .into_iter()
        .map(|(_, zeile)| zeile)
        .collect()
}

/// UTC-Monat (`YYYY-MM`) eines Zeitpunkts.
#[must_use]
pub fn monat_von(zeit: time::OffsetDateTime) -> String {
    let zeit = zeit.to_offset(time::UtcOffset::UTC);
    format!("{:04}-{:02}", zeit.year(), u8::from(zeit.month()))
}

/// Wie `bericht_je_backend_modell`, aber zusaetzlich je UTC-Monat des
/// Usage-Zeitstempels (Entdoppelung und Zeitfilter identisch).
#[must_use]
pub fn bericht_je_monat_backend_modell(
    laeufe: &[(Vec<Ereignis>, Projektion)],
    zeitraum: Berichtszeitraum,
    jetzt: time::OffsetDateTime,
) -> Vec<(String, ModellBericht)> {
    bericht_gruppiert(laeufe, zeitraum, jetzt, monat_von)
}

/// Frueheste und spaeteste UTC-Tage (`YYYY-MM-DD`) aller Usage-Zeitstempel,
/// ohne Zeitfilter; `None` ohne Usage.
#[must_use]
pub fn usage_tage(laeufe: &[Vec<Ereignis>]) -> Option<(String, String)> {
    let mut tage = laeufe
        .iter()
        .flatten()
        .filter(|ereignis| matches!(ereignis.payload, Payload::Usage(_)))
        .filter_map(|ereignis| {
            time::OffsetDateTime::parse(
                &ereignis.ts,
                &time::format_description::well_known::Rfc3339,
            )
            .ok()
        })
        .map(|zeit| zeit.to_offset(time::UtcOffset::UTC).date().to_string());
    let erster = tage.next()?;
    Some(tage.fold((erster.clone(), erster), |(von, bis), tag| {
        (von.min(tag.clone()), bis.max(tag))
    }))
}

#[derive(Default)]
struct GruppenAkkumulator {
    tokens: TokenSummen,
    kosten: KostenSummen,
    dauer_ms: FeldSumme,
    requests: u64,
    lauf_ids: BTreeSet<String>,
    rate_output: u64,
    rate_dauer_ms: u64,
}

fn akkumuliere_request(
    akku: &mut GruppenAkkumulator,
    request: &Request,
    projektion: &Projektion,
    nutzung: &kalnor_protocol::ereignis::Nutzung,
) {
    akku.lauf_ids.insert(request.run_id.clone());
    akku.requests = akku.requests.saturating_add(1);
    akku.tokens = akku.tokens.plus(&TokenSummen::aus_request(request));
    if let Some(billing) = projektion
        .billings
        .iter()
        .find(|billing| billing.request_id == request.request_id)
    {
        akku.kosten = akku.kosten.plus(&KostenSummen::aus_billing(billing));
    }
    if let Some(Wert::Bekannt(ms)) = &nutzung.duration_ms {
        akku.dauer_ms.bekannt = akku.dauer_ms.bekannt.saturating_add(*ms);
        // Nur Anfragen mit bekannter Dauer UND bekannter Ausgabe
        // gehen in die Rate ein; aeltere Anfragen ohne Dauer machen
        // sie nicht unbekannt.
        if let Some(ausgabe) = request.tokens_output.bekannt() {
            akku.rate_dauer_ms = akku.rate_dauer_ms.saturating_add(*ms);
            akku.rate_output = akku.rate_output.saturating_add(*ausgabe);
        }
    } else {
        akku.dauer_ms.unbekannt = akku.dauer_ms.unbekannt.saturating_add(1);
    }
}

fn waehle_nutzungsmodell(
    nutzung: &kalnor_protocol::ereignis::Nutzung,
    fallback_modell: Option<&String>,
) -> String {
    let gemeldete_modelle: Vec<_> = nutzung
        .models
        .iter()
        .filter(|modell| modell.as_str() != "unknown")
        .collect();
    match gemeldete_modelle.as_slice() {
        [modell] => (*modell).clone(),
        [] => fallback_modell
            .cloned()
            .unwrap_or_else(|| "unknown".to_owned()),
        _ => "unknown".to_owned(),
    }
}

fn bericht_gruppiert<K: Ord + Clone>(
    laeufe: &[(Vec<Ereignis>, Projektion)],
    zeitraum: Berichtszeitraum,
    jetzt: time::OffsetDateTime,
    schluessel: impl Fn(time::OffsetDateTime) -> K,
) -> Vec<(K, ModellBericht)> {
    use std::collections::BTreeMap;

    let grenze = zeitraum.start_utc(jetzt);
    let mut gruppen: BTreeMap<(K, String, String), GruppenAkkumulator> = BTreeMap::new();
    let mut globale_dedupe_keys = BTreeSet::new();
    let mut geordnet: Vec<_> = laeufe.iter().collect();
    geordnet.sort_by_key(|(_, projektion)| {
        quelle_rang(
            projektion
                .requests
                .first()
                .map(|request| request.source.as_str())
                .unwrap_or("unknown"),
        )
    });
    for (ereignisse, projektion) in geordnet {
        let gestartet = ereignisse
            .iter()
            .find_map(|ereignis| match &ereignis.payload {
                Payload::RunStarted(lauf) => Some(lauf),
                _ => None,
            });
        // Aeltere Laeufe stehen im Ledger noch als "lokal".
        let backend = gestartet.map_or_else(
            || "unknown".to_owned(),
            |lauf| match lauf.backend.as_str() {
                "lokal" => "local".to_owned(),
                anderer => anderer.to_owned(),
            },
        );
        let fallback_modell =
            gestartet.and_then(|lauf| lauf.model.bekannt().filter(|m| m.as_str() != "unknown"));
        let usage: Vec<_> = ereignisse
            .iter()
            .filter_map(|ereignis| match &ereignis.payload {
                Payload::Usage(nutzung) => Some((ereignis.ts.as_str(), nutzung)),
                _ => None,
            })
            .collect();
        for (index, request) in projektion.requests.iter().enumerate() {
            let Some((request_ts, nutzung)) = usage.get(index) else {
                continue;
            };
            let Ok(request_zeit) = time::OffsetDateTime::parse(
                request_ts,
                &time::format_description::well_known::Rfc3339,
            ) else {
                continue;
            };
            if grenze.is_some_and(|grenze| request_zeit < grenze)
                || !globale_dedupe_keys.insert(request.dedupe_key.clone())
            {
                continue;
            }
            let model = waehle_nutzungsmodell(nutzung, fallback_modell);
            let akku = gruppen
                .entry((schluessel(request_zeit), backend.clone(), model))
                .or_default();
            akkumuliere_request(akku, request, projektion, nutzung);
        }
    }
    gruppen
        .into_iter()
        .map(|((gruppe, backend, model), akku)| {
            let tokens_pro_sekunde = rate_aus(akku.rate_output, akku.rate_dauer_ms);
            (
                gruppe,
                ModellBericht {
                    backend,
                    model,
                    origin: "kalnor".to_owned(),
                    source: "ledger".to_owned(),
                    machine: None,
                    anzahl_sitzungen: 0,
                    anzahl_laeufe: akku.lauf_ids.len() as u64,
                    anzahl_requests: akku.requests,
                    tokens: akku.tokens,
                    kosten: akku.kosten,
                    dauer_ms: akku.dauer_ms,
                    tokens_pro_sekunde,
                    run_ids: akku.lauf_ids.into_iter().collect(),
                    rate_duration_ms: akku.rate_dauer_ms,
                    rate_output_tokens: akku.rate_output,
                },
            )
        })
        .collect()
}

/// Summe eines Zahlenfeldes: bekannte Werte aufsummiert, unbekannte gezaehlt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FeldSumme {
    /// Summe aller bekannten Werte.
    #[serde(rename = "known")]
    pub bekannt: u64,
    /// Anzahl der Eintraege mit unbekanntem Wert.
    #[serde(rename = "unknown")]
    pub unbekannt: u64,
}

impl FeldSumme {
    fn addiere(&mut self, wert: &Wert<u64>) {
        match wert {
            Wert::Bekannt(zahl) => self.bekannt = self.bekannt.saturating_add(*zahl),
            Wert::Unbekannt => self.unbekannt = self.unbekannt.saturating_add(1),
        }
    }

    fn plus(&self, anderer: &FeldSumme) -> FeldSumme {
        FeldSumme {
            bekannt: self.bekannt.saturating_add(anderer.bekannt),
            unbekannt: self.unbekannt.saturating_add(anderer.unbekannt),
        }
    }
}

/// Token-Summen je Art.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TokenSummen {
    /// Summe der ungecachten Eingabe-Tokens.
    pub input_uncached: FeldSumme,
    /// Summe der aus dem Cache gelesenen Tokens.
    pub cache_read: FeldSumme,
    /// Summe der in den Cache geschriebenen Tokens.
    pub cache_write: FeldSumme,
    /// Summe der Ausgabe-Tokens.
    pub output: FeldSumme,
    /// Summe der Reasoning-Tokens.
    pub reasoning: FeldSumme,
}

impl TokenSummen {
    /// "Neu": Eingabe ungecacht, Cache geschrieben und Ausgabe; ohne Cache-Lesen.
    #[must_use]
    pub fn neu(&self) -> FeldSumme {
        FeldSumme {
            bekannt: self
                .input_uncached
                .bekannt
                .saturating_add(self.cache_write.bekannt)
                .saturating_add(self.output.bekannt),
            unbekannt: self
                .input_uncached
                .unbekannt
                .saturating_add(self.cache_write.unbekannt)
                .saturating_add(self.output.unbekannt),
        }
    }

    fn aus_request(request: &Request) -> TokenSummen {
        let mut summen = TokenSummen::default();
        summen
            .input_uncached
            .addiere(&request.tokens_input_uncached);
        summen.cache_read.addiere(&request.tokens_cache_read);
        summen.cache_write.addiere(&request.tokens_cache_write);
        summen.output.addiere(&request.tokens_output);
        summen.reasoning.addiere(&request.tokens_reasoning);
        summen
    }

    fn plus(&self, anderer: &TokenSummen) -> TokenSummen {
        TokenSummen {
            input_uncached: self.input_uncached.plus(&anderer.input_uncached),
            cache_read: self.cache_read.plus(&anderer.cache_read),
            cache_write: self.cache_write.plus(&anderer.cache_write),
            output: self.output.plus(&anderer.output),
            reasoning: self.reasoning.plus(&anderer.reasoning),
        }
    }
}

/// Kosten-Summen je Spalte.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct KostenSummen {
    /// Gemeldete Kosten in Mikro-USD.
    pub reported: FeldSumme,
    /// Aus Preistabellen berechnete Kosten in Mikro-USD.
    pub computed: FeldSumme,
    /// Durch Rechnungen belegte Kosten in Mikro-USD.
    pub billed: FeldSumme,
}

impl KostenSummen {
    fn aus_billing(billing: &Billing) -> KostenSummen {
        let mut summen = KostenSummen::default();
        summen.reported.addiere(&billing.cost_reported_micro_usd);
        summen.computed.addiere(&billing.cost_computed_micro_usd);
        summen.billed.addiere(&billing.cost_billed_micro_usd);
        summen
    }

    fn plus(&self, anderer: &KostenSummen) -> KostenSummen {
        KostenSummen {
            reported: self.reported.plus(&anderer.reported),
            computed: self.computed.plus(&anderer.computed),
            billed: self.billed.plus(&anderer.billed),
        }
    }
}

/// Bericht fuer einen einzelnen Lauf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaufBericht {
    /// Kennung des Laufs.
    pub run_id: String,
    /// Anzahl gezaehlter physischer Anfragen.
    pub anzahl_requests: u64,
    /// Anzahl verworfener Duplikate anhand von `dedupe_key`.
    pub verworfen_duplikate: u64,
    /// Token-Summen des Laufs.
    pub tokens: TokenSummen,
    /// Kosten-Summen des Laufs.
    pub kosten: KostenSummen,
}

/// Bericht fuer einen Zeitraum ueber mehrere Laeufe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZeitraumBericht {
    /// Anzahl beruecksichtigter Laeufe.
    pub anzahl_laeufe: u64,
    /// Anzahl gezaehlter physischer Anfragen.
    pub anzahl_requests: u64,
    /// Anzahl verworfener Duplikate anhand von `dedupe_key`.
    pub verworfen_duplikate: u64,
    /// Token-Summen ueber den Zeitraum.
    pub tokens: TokenSummen,
    /// Kosten-Summen ueber den Zeitraum.
    pub kosten: KostenSummen,
    /// Cache-Hit-Anteil in Promille (`0..=1000`), ganzzahlig gerundet; unbekannt ohne
    /// bekannte Eingabe-/Cache-Read-Tokens.
    pub cache_hit_permille: Wert<u64>,
    /// Durchschnittliche Tokens je abgeschlossenem Lauf als Ganzzahl; unbekannt ohne
    /// abgeschlossene Laeufe mit bekannten Tokens.
    pub tokens_per_run: Wert<u64>,
    /// Anzahl abgeschlossener Laeufe (`LaufEndStatus::Completed`).
    pub completed_runs: u64,
    /// Anzahl fehlgeschlagener oder abgebrochener Laeufe.
    pub failed_runs: u64,
}

fn cache_hit_permille_u128(input_uncached: u128, cache_read: u128) -> Wert<u64> {
    let Some(nenner) = input_uncached.checked_add(cache_read) else {
        return Wert::Unbekannt;
    };
    if nenner == 0 {
        return Wert::Unbekannt;
    }
    let Some(zaehler) = cache_read.checked_mul(1_000) else {
        return Wert::Unbekannt;
    };
    let Some(gerundet) = zaehler.checked_add(nenner / 2).map(|v| v / nenner) else {
        return Wert::Unbekannt;
    };
    u64::try_from(gerundet).map_or(Wert::Unbekannt, Wert::Bekannt)
}

/// Cache-Hit-Anteil in Promille (`0..=1000`), ganzzahlig kaufmaennisch gerundet:
/// `round(cache_read * 1000 / (input_uncached + cache_read))`.
/// Liefert [`Wert::Unbekannt`], wenn der Nenner `0` ist (nie `0` bei Unbekannt).
#[must_use]
pub fn cache_hit_permille_aus(input_uncached: u64, cache_read: u64) -> Wert<u64> {
    cache_hit_permille_u128(u128::from(input_uncached), u128::from(cache_read))
}

/// Durchschnittliche Tokens je abgeschlossenem Lauf als Ganzzahl (kaufmaennisch gerundet).
/// Liefert [`Wert::Unbekannt`], wenn `abgeschlossene_laeufe == 0` ist oder das Ergebnis
/// nicht in `u64` passt.
#[must_use]
pub fn tokens_pro_lauf_aus(gesamt_tokens: u128, abgeschlossene_laeufe: u64) -> Wert<u64> {
    if abgeschlossene_laeufe == 0 {
        return Wert::Unbekannt;
    }
    let nenner = u128::from(abgeschlossene_laeufe);
    let Some(gerundet) = gesamt_tokens.checked_add(nenner / 2).map(|v| v / nenner) else {
        return Wert::Unbekannt;
    };
    u64::try_from(gerundet).map_or(Wert::Unbekannt, Wert::Bekannt)
}

/// Aggregiert einen Lauf aus Requests und Billings.
pub fn bericht_je_lauf(requests: &[Request], billings: &[Billing]) -> LaufBericht {
    let mut tokens = TokenSummen::default();
    let mut kosten = KostenSummen::default();
    let mut gesehen = BTreeSet::new();
    let mut anzahl_requests = 0_u64;
    let mut verworfen_duplikate = 0_u64;
    for (index, request) in requests.iter().enumerate() {
        if gesehen.insert(request.dedupe_key.clone()) {
            tokens = tokens.plus(&TokenSummen::aus_request(request));
            anzahl_requests = anzahl_requests.saturating_add(1);
            if let Some(billing) = billings.get(index) {
                kosten = kosten.plus(&KostenSummen::aus_billing(billing));
            }
        } else {
            verworfen_duplikate = verworfen_duplikate.saturating_add(1);
        }
    }
    let run_id = requests
        .first()
        .map(|request| request.run_id.clone())
        .or_else(|| billings.first().map(|billing| billing.run_id.clone()))
        .unwrap_or_default();
    LaufBericht {
        run_id,
        anzahl_requests,
        verworfen_duplikate,
        tokens,
        kosten,
    }
}

impl Projektion {
    /// Bericht fuer diese Projektion.
    #[must_use]
    pub fn bericht(&self) -> LaufBericht {
        bericht_je_lauf(&self.requests, &self.billings)
    }
}

/// Aggregiert mehrere Laeufe zu einem Zeitraum-Bericht.
pub fn bericht_zeitraum(laeufe: &[Projektion]) -> ZeitraumBericht {
    let mut tokens = TokenSummen::default();
    let mut kosten = KostenSummen::default();
    let mut anzahl_requests = 0_u64;
    let mut verworfen_duplikate = 0_u64;
    let mut completed_runs = 0_u64;
    let mut failed_runs = 0_u64;
    let mut cache_input_sum = 0_u128;
    let mut cache_read_sum = 0_u128;
    let mut completed_tokens_sum = 0_u128;
    let mut completed_tokens_bekannt = false;
    let mut gesehen = BTreeSet::new();
    let mut geordnete: Vec<&Projektion> = laeufe.iter().collect();
    geordnete.sort_by_key(|lauf| {
        quelle_rang(
            lauf.requests
                .first()
                .map(|request| request.source.as_str())
                .unwrap_or("unknown"),
        )
    });
    for lauf in geordnete {
        let abgeschlossen = match lauf.end_status {
            Some(LaufEndStatus::Completed) => {
                completed_runs = completed_runs.saturating_add(1);
                true
            }
            Some(
                LaufEndStatus::Error
                | LaufEndStatus::RateLimited
                | LaufEndStatus::Killed
                | LaufEndStatus::Timeout
                | LaufEndStatus::Orphaned
                | LaufEndStatus::Crashed,
            ) => {
                failed_runs = failed_runs.saturating_add(1);
                false
            }
            Some(LaufEndStatus::Unknown) | None => false,
        };
        for (index, request) in lauf.requests.iter().enumerate() {
            if gesehen.insert(request.dedupe_key.clone()) {
                tokens = tokens.plus(&TokenSummen::aus_request(request));
                anzahl_requests = anzahl_requests.saturating_add(1);
                if let Some(billing) = lauf.billings.get(index) {
                    kosten = kosten.plus(&KostenSummen::aus_billing(billing));
                }
                if let (Wert::Bekannt(inp), Wert::Bekannt(cr)) =
                    (&request.tokens_input_uncached, &request.tokens_cache_read)
                {
                    cache_input_sum = cache_input_sum.saturating_add(u128::from(*inp));
                    cache_read_sum = cache_read_sum.saturating_add(u128::from(*cr));
                }
                if abgeschlossen {
                    for feld in [
                        &request.tokens_input_uncached,
                        &request.tokens_cache_read,
                        &request.tokens_cache_write,
                        &request.tokens_output,
                    ] {
                        if let Wert::Bekannt(n) = feld {
                            completed_tokens_sum =
                                completed_tokens_sum.saturating_add(u128::from(*n));
                            completed_tokens_bekannt = true;
                        }
                    }
                }
            } else {
                verworfen_duplikate = verworfen_duplikate.saturating_add(1);
            }
        }
    }
    let cache_hit_permille = cache_hit_permille_u128(cache_input_sum, cache_read_sum);
    let tokens_per_run = if completed_tokens_bekannt {
        tokens_pro_lauf_aus(completed_tokens_sum, completed_runs)
    } else {
        Wert::Unbekannt
    };
    ZeitraumBericht {
        anzahl_laeufe: laeufe.len() as u64,
        anzahl_requests,
        verworfen_duplikate,
        tokens,
        kosten,
        cache_hit_permille,
        tokens_per_run,
        completed_runs,
        failed_runs,
    }
}

fn quelle_rang(quelle: &str) -> u8 {
    match quelle {
        "live" => 0,
        "import" => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus, LaufGestartet, Nutzung};
    use kalnor_protocol::{Ereignis, Payload, Wert};

    use super::{
        Berichtszeitraum, bericht_je_backend_modell, bericht_je_monat_backend_modell,
        cache_hit_permille_aus, tokens_pro_lauf_aus, usage_tage,
    };
    use crate::bericht::{FeldSumme, bericht_zeitraum};
    use crate::preise::PreisTabelle;
    use crate::projektion::{BillingEingaben, BillingModus, Quelle, projiziere};

    const RUN: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn perioden_starten_an_utc_kalendergrenzen() {
        let jetzt = time::OffsetDateTime::parse(
            "2026-11-12T12:30:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let datum = |text: &str| {
            time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
                .unwrap()
        };
        assert_eq!(
            Berichtszeitraum::Heute.start_utc(jetzt),
            Some(datum("2026-11-12T00:00:00Z"))
        );
        assert_eq!(
            Berichtszeitraum::Woche.start_utc(jetzt),
            Some(datum("2026-11-09T00:00:00Z"))
        );
        assert_eq!(
            Berichtszeitraum::Monat.start_utc(jetzt),
            Some(datum("2026-11-01T00:00:00Z"))
        );
        assert_eq!(Berichtszeitraum::Gesamt.start_utc(jetzt), None);
    }

    fn ereignis(run_id: &str, input: Wert<u64>) -> Vec<Ereignis> {
        vec![
            Ereignis {
                schema_version: 0,
                run_id: run_id.to_owned(),
                seq: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    workcopy_id: None,
                    reasoning: None,
                    backend: "claude".to_owned(),
                    session_id: Wert::Bekannt("sess".to_owned()),
                    model: Wert::Bekannt("claude-sonnet-5-5".to_owned()),
                    cwd: Wert::Bekannt("/".to_owned()),
                    effort: None,
                }),
                prev_hash: "0".repeat(64),
            },
            Ereignis {
                schema_version: 0,
                run_id: run_id.to_owned(),
                seq: 1,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::Usage(Nutzung {
                    input_tokens: input,
                    output_tokens: Wert::Unbekannt,
                    cache_read_tokens: Wert::Bekannt(5),
                    cache_write_tokens: Wert::Unbekannt,
                    reasoning_tokens: Wert::Unbekannt,
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec!["claude-sonnet-5-5".to_owned()],
                    provider: "anthropic".to_owned(),
                    provider_request_id: Wert::Unbekannt,
                    raw: serde_json::json!({"input_tokens": 0}),
                    duration_ms: None,
                }),
                prev_hash: "0".repeat(64),
            },
        ]
    }

    #[test]
    fn unbekannte_werte_werden_gezaehlt_nicht_zu_null() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let projektion = projiziere(
            &ereignis(RUN, Wert::Unbekannt),
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        let bericht = projektion.bericht();
        assert_eq!(bericht.anzahl_requests, 1);
        assert_eq!(
            bericht.tokens.input_uncached,
            FeldSumme {
                bekannt: 0,
                unbekannt: 1
            }
        );
        assert_eq!(
            bericht.tokens.cache_read,
            FeldSumme {
                bekannt: 5,
                unbekannt: 0
            }
        );
        assert_eq!(
            bericht.tokens.cache_write,
            FeldSumme {
                bekannt: 0,
                unbekannt: 1
            }
        );
        assert_eq!(bericht.kosten.reported.unbekannt, 1);
    }

    #[test]
    fn zeitraum_summiert_laeufe_und_zaehlt_unbekannte() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let a = projiziere(
            &ereignis(RUN, Wert::Bekannt(3)),
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        let b = projiziere(
            &ereignis("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", Wert::Unbekannt),
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        let zeitraum = bericht_zeitraum(&[a, b]);
        assert_eq!(zeitraum.anzahl_laeufe, 2);
        assert_eq!(zeitraum.anzahl_requests, 2);
        assert_eq!(
            zeitraum.tokens.input_uncached,
            FeldSumme {
                bekannt: 3,
                unbekannt: 1
            }
        );
    }

    #[test]
    fn live_und_import_derselben_anfrage_werden_einmal_gezaehlt() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let live = projiziere(
            &ereignis_mit_id(RUN, "msg_1", Wert::Bekannt(100)),
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );
        let import = projiziere(
            &ereignis_mit_id(
                "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "msg_1",
                Wert::Bekannt(100),
            ),
            Quelle::Import,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );
        let zeitraum = bericht_zeitraum(&[import, live]);
        assert_eq!(zeitraum.anzahl_requests, 1);
        assert_eq!(zeitraum.verworfen_duplikate, 1);
        assert_eq!(
            zeitraum.tokens.input_uncached,
            FeldSumme {
                bekannt: 100,
                unbekannt: 0
            }
        );
    }

    #[test]
    fn zwei_echte_anfragen_in_zwei_laeufen_werden_zweimal_gezaehlt() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let a = projiziere(
            &ereignis_mit_id(RUN, "msg_1", Wert::Bekannt(100)),
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );
        let b = projiziere(
            &ereignis_mit_id(
                "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "msg_2",
                Wert::Bekannt(100),
            ),
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );
        let zeitraum = bericht_zeitraum(&[a, b]);
        assert_eq!(zeitraum.anzahl_requests, 2);
        assert_eq!(zeitraum.verworfen_duplikate, 0);
        assert_eq!(
            zeitraum.tokens.input_uncached,
            FeldSumme {
                bekannt: 200,
                unbekannt: 0
            }
        );
    }

    #[test]
    fn gleiche_session_und_zaehler_trennen_laeufe_aber_nicht_deren_reimport() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let lauf = |id, quelle| {
            let e = ereignis(id, Wert::Bekannt(100));
            let p = projiziere(
                &e,
                quelle,
                BillingModus::ApiMetered,
                tabelle,
                &BillingEingaben::default(),
            );
            (e, p)
        };
        let laeufe = [
            lauf(RUN, Quelle::Import),
            lauf(RUN, Quelle::Live),
            lauf("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", Quelle::Live),
        ];
        let zeitraum = bericht_zeitraum(&laeufe.each_ref().map(|(_, p)| p.clone()));
        assert_eq!(zeitraum.anzahl_requests, 2);
        assert_eq!(zeitraum.verworfen_duplikate, 1);
        assert_eq!(zeitraum.tokens.input_uncached.bekannt, 200);
        assert_eq!(zeitraum.kosten.reported.unbekannt, 2);
        let gruppen = bericht_je_backend_modell(
            &laeufe,
            Berichtszeitraum::Gesamt,
            time::OffsetDateTime::UNIX_EPOCH,
        );
        assert_eq!(gruppen.len(), 1);
        assert_eq!(gruppen[0].anzahl_requests, 2);
        assert_eq!(gruppen[0].anzahl_laeufe, 2);
        assert_eq!(gruppen[0].tokens.input_uncached.bekannt, 200);
    }

    #[test]
    fn fallback_ohne_request_id_trennt_anfragen_ueber_zaehler() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let a = projiziere(
            &ereignis(RUN, Wert::Bekannt(100)),
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        let b = projiziere(
            &ereignis("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", Wert::Bekannt(150)),
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        let zeitraum = bericht_zeitraum(&[a, b]);
        assert_eq!(zeitraum.anzahl_requests, 2);
        assert_eq!(zeitraum.verworfen_duplikate, 0);
        assert_eq!(
            zeitraum.tokens.input_uncached,
            FeldSumme {
                bekannt: 250,
                unbekannt: 0
            }
        );
    }

    #[test]
    fn modellbericht_nutzt_startmodell_als_fallback_und_filtert_usage_utc() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut e = ereignis(RUN, Wert::Bekannt(3));
        if let Payload::Usage(nutzung) = &mut e[1].payload {
            nutzung.models.clear();
            nutzung.duration_ms = Some(Wert::Bekannt(1_000));
            nutzung.input_tokens = Wert::Bekannt(3);
            nutzung.output_tokens = Wert::Bekannt(7);
            nutzung.cache_write_tokens = Wert::Bekannt(0);
        }
        e[1].ts = "2026-11-12T00:00:30Z".to_owned();
        let projektion = projiziere(
            &e,
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        let jetzt = time::OffsetDateTime::parse(
            "2026-11-12T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let bericht = bericht_je_backend_modell(
            &[(e.clone(), projektion.clone())],
            Berichtszeitraum::Heute,
            jetzt,
        );
        assert_eq!(bericht.len(), 1);
        assert_eq!(bericht[0].backend, "claude");
        assert_eq!(bericht[0].model, "claude-sonnet-5-5");
        assert_eq!(bericht[0].tokens_pro_sekunde, Wert::Bekannt(7));
        assert_eq!(bericht[0].tokens.reasoning.unbekannt, 1);

        e[1].ts = "2026-11-11T23:59:59Z".to_owned();
        let vor_mitternacht = projiziere(
            &e,
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            tabelle,
            &BillingEingaben::default(),
        );
        assert!(
            bericht_je_backend_modell(&[(e, vor_mitternacht)], Berichtszeitraum::Heute, jetzt)
                .is_empty()
        );
    }

    #[test]
    fn modellbericht_ohne_start_und_rate_overflow_bleiben_nutzbar() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let jetzt = time::OffsetDateTime::parse(
            "2026-11-12T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let mut e = ereignis(RUN, Wert::Bekannt(0));
        e.remove(0);
        if let Payload::Usage(nutzung) = &mut e[0].payload {
            nutzung.models.clear();
            nutzung.output_tokens = Wert::Bekannt(u64::MAX);
            nutzung.duration_ms = Some(Wert::Bekannt(1));
        }
        e[0].ts = "2026-11-12T10:00:00Z".to_owned();
        let projektion = projiziere(
            &e,
            Quelle::Live,
            BillingModus::Unbekannt,
            tabelle,
            &BillingEingaben::default(),
        );
        let zeilen = bericht_je_backend_modell(&[(e, projektion)], Berichtszeitraum::Heute, jetzt);
        assert_eq!(zeilen.len(), 1);
        assert_eq!(zeilen[0].backend, "unknown");
        assert_eq!(zeilen[0].model, "unknown");
        assert_eq!(zeilen[0].tokens.output.bekannt, u64::MAX);
        assert_eq!(zeilen[0].tokens_pro_sekunde, Wert::Unbekannt);
    }

    fn ereignis_mit_id(run_id: &str, provider_request_id: &str, input: Wert<u64>) -> Vec<Ereignis> {
        vec![
            Ereignis {
                schema_version: 0,
                run_id: run_id.to_owned(),
                seq: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    workcopy_id: None,
                    reasoning: None,
                    backend: "claude".to_owned(),
                    session_id: Wert::Bekannt("sess".to_owned()),
                    model: Wert::Bekannt("claude-sonnet-5-5".to_owned()),
                    cwd: Wert::Bekannt("/".to_owned()),
                    effort: None,
                }),
                prev_hash: "0".repeat(64),
            },
            Ereignis {
                schema_version: 0,
                run_id: run_id.to_owned(),
                seq: 1,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::Usage(Nutzung {
                    input_tokens: input,
                    output_tokens: Wert::Unbekannt,
                    cache_read_tokens: Wert::Bekannt(5),
                    cache_write_tokens: Wert::Unbekannt,
                    reasoning_tokens: Wert::Unbekannt,
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec!["claude-sonnet-5-5".to_owned()],
                    provider: "anthropic".to_owned(),
                    provider_request_id: Wert::Bekannt(provider_request_id.to_owned()),
                    raw: serde_json::json!({"input_tokens": 0}),
                    duration_ms: None,
                }),
                prev_hash: "0".repeat(64),
            },
        ]
    }

    #[test]
    fn monatsverlauf_trennt_an_utc_monatsgrenzen_und_entdoppelt() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mit_ts = |run: &str, id: &str, ts: &str| {
            let mut e = ereignis_mit_id(run, id, Wert::Bekannt(100));
            e[1].ts = ts.to_owned();
            let p = projiziere(
                &e,
                Quelle::Live,
                BillingModus::ApiMetered,
                tabelle,
                &BillingEingaben::default(),
            );
            (e, p)
        };
        let laeufe = vec![
            mit_ts("run_a", "m1", "2026-10-31T23:59:59.000Z"),
            mit_ts("run_b", "m2", "2026-11-01T00:00:01.000Z"),
            // 01:00 in +02:00 ist 23:00 UTC des Vortags: Oktober
            mit_ts("run_c", "m3", "2026-11-01T01:00:00+02:00"),
            // dieselbe Anfrage noch einmal: entdoppelt
            mit_ts("run_d", "m1", "2026-10-31T23:59:59.000Z"),
        ];
        let jetzt = time::OffsetDateTime::parse(
            "2026-11-13T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let zeilen = bericht_je_monat_backend_modell(&laeufe, Berichtszeitraum::Gesamt, jetzt);
        let je = |monat: &str| -> u64 {
            zeilen
                .iter()
                .filter(|(m, _)| m == monat)
                .map(|(_, z)| z.anzahl_requests)
                .sum()
        };
        assert_eq!((je("2026-10"), je("2026-11")), (2, 1));
        // Zeitraum Monat: nur der November
        let nur = bericht_je_monat_backend_modell(&laeufe, Berichtszeitraum::Monat, jetzt);
        assert!(nur.iter().all(|(m, _)| m == "2026-11"));
        assert_eq!(nur.iter().map(|(_, z)| z.anzahl_requests).sum::<u64>(), 1);
        let ereignisse: Vec<Vec<Ereignis>> = laeufe.into_iter().map(|(e, _)| e).collect();
        assert_eq!(
            usage_tage(&ereignisse),
            Some(("2026-10-31".to_owned(), "2026-11-01".to_owned()))
        );
        assert_eq!(usage_tage(&[]), None);
    }

    #[test]
    fn cache_hit_permille_grenzen_rundung_und_kein_null_bei_unbekannt() {
        assert_eq!(cache_hit_permille_aus(0, 0), Wert::Unbekannt);
        assert_eq!(cache_hit_permille_aus(100, 0), Wert::Bekannt(0));
        assert_eq!(cache_hit_permille_aus(0, 100), Wert::Bekannt(1_000));
        assert_eq!(cache_hit_permille_aus(1, 1), Wert::Bekannt(500));
        // Kaufmaennische Rundung rein ganzzahlig (ohne Gleitkomma).
        assert_eq!(cache_hit_permille_aus(2, 1), Wert::Bekannt(333));
        assert_eq!(cache_hit_permille_aus(1, 2), Wert::Bekannt(667));
        assert_eq!(cache_hit_permille_aus(1_999, 1), Wert::Bekannt(1));
        assert_eq!(cache_hit_permille_aus(2_001, 1), Wert::Bekannt(0));
        // Grosse u64-Werte laufen durch u128-Arithmetik nicht ueber.
        assert_eq!(cache_hit_permille_aus(0, u64::MAX), Wert::Bekannt(1_000));
        assert_eq!(
            cache_hit_permille_aus(u64::MAX, u64::MAX),
            Wert::Bekannt(500)
        );
    }

    #[test]
    fn tokens_pro_lauf_grenzen_und_rundung() {
        assert_eq!(tokens_pro_lauf_aus(1_000, 0), Wert::Unbekannt);
        assert_eq!(tokens_pro_lauf_aus(0, 0), Wert::Unbekannt);
        assert_eq!(tokens_pro_lauf_aus(0, 2), Wert::Bekannt(0));
        assert_eq!(tokens_pro_lauf_aus(1_000, 2), Wert::Bekannt(500));
        assert_eq!(tokens_pro_lauf_aus(1_001, 2), Wert::Bekannt(501));
        assert_eq!(tokens_pro_lauf_aus(10, 3), Wert::Bekannt(3));
        assert_eq!(tokens_pro_lauf_aus(11, 3), Wert::Bekannt(4));
        assert_eq!(tokens_pro_lauf_aus(u128::MAX, 1), Wert::Unbekannt);
    }

    fn lauf_beendet(run_id: &str, seq: u64, status: LaufEndStatus) -> Ereignis {
        Ereignis {
            schema_version: 0,
            run_id: run_id.to_owned(),
            seq,
            ts: "2026-11-08T10:00:05.000Z".to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::RunFinished(LaufBeendet {
                status,
                exit_code: Some(i64::from(status != LaufEndStatus::Completed)),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
            prev_hash: "0".repeat(64),
        }
    }

    #[test]
    fn zeitraum_berechnet_effizienz_telemetrie_und_laesst_unbekannt_unbekannt() {
        let tabelle = PreisTabelle::eingebettet().unwrap();

        // Leerer Zeitraum: alles unbekannt (nie 0 bei cache_hit_permille / tokens_per_run).
        let leer = bericht_zeitraum(&[]);
        assert_eq!(leer.cache_hit_permille, Wert::Unbekannt);
        assert_eq!(leer.tokens_per_run, Wert::Unbekannt);
        assert_eq!(leer.completed_runs, 0);
        assert_eq!(leer.failed_runs, 0);
        let leer_json = serde_json::to_value(&leer).unwrap();
        assert_eq!(leer_json["cache_hit_permille"], "unknown");
        assert_eq!(leer_json["tokens_per_run"], "unknown");
        assert_eq!(leer_json["completed_runs"], 0);
        assert_eq!(leer_json["failed_runs"], 0);

        // 1) Abgeschlossener Lauf A: input=200, cache_read=800, cache_write=100, output=100 (Summe 1200)
        let mut e_a = ereignis_mit_id(
            "run_11111111111111111111111111111111",
            "req-a",
            Wert::Bekannt(200),
        );
        if let Payload::Usage(n) = &mut e_a[1].payload {
            n.cache_read_tokens = Wert::Bekannt(800);
            n.cache_write_tokens = Wert::Bekannt(100);
            n.output_tokens = Wert::Bekannt(100);
        }
        e_a.push(lauf_beendet(
            "run_11111111111111111111111111111111",
            2,
            LaufEndStatus::Completed,
        ));
        let p_a = projiziere(
            &e_a,
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );

        // 2) Abgeschlossener Lauf B: input=400, cache_read=600, cache_write=0, output=200 (Summe 1200)
        let mut e_b = ereignis_mit_id(
            "run_22222222222222222222222222222222",
            "req-b",
            Wert::Bekannt(400),
        );
        if let Payload::Usage(n) = &mut e_b[1].payload {
            n.cache_read_tokens = Wert::Bekannt(600);
            n.cache_write_tokens = Wert::Bekannt(0);
            n.output_tokens = Wert::Bekannt(200);
        }
        e_b.push(lauf_beendet(
            "run_22222222222222222222222222222222",
            2,
            LaufEndStatus::Completed,
        ));
        let p_b = projiziere(
            &e_b,
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );

        // 3) Gescheiterter Lauf C (Error): input=1000, cache_read=0, output=500 -> zaehlt als failed_run,
        //    verfaelscht aber nicht tokens_per_run der abgeschlossenen Laeufe.
        let mut e_c = ereignis_mit_id(
            "run_33333333333333333333333333333333",
            "req-c",
            Wert::Bekannt(1000),
        );
        if let Payload::Usage(n) = &mut e_c[1].payload {
            n.cache_read_tokens = Wert::Bekannt(0);
            n.cache_write_tokens = Wert::Bekannt(0);
            n.output_tokens = Wert::Bekannt(500);
        }
        e_c.push(lauf_beendet(
            "run_33333333333333333333333333333333",
            2,
            LaufEndStatus::Error,
        ));
        let p_c = projiziere(
            &e_c,
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );

        // 4) Lauf D ohne bekannten input (Timeout): zaehlt als failed_run, darf cache_hit_permille
        //    nicht durch implizites input=0 verfaelschen.
        let mut e_d = ereignis_mit_id(
            "run_44444444444444444444444444444444",
            "req-d",
            Wert::Unbekannt,
        );
        e_d.push(lauf_beendet(
            "run_44444444444444444444444444444444",
            2,
            LaufEndStatus::Timeout,
        ));
        let p_d = projiziere(
            &e_d,
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &BillingEingaben::default(),
        );

        let z = bericht_zeitraum(&[p_a, p_b, p_c, p_d]);
        assert_eq!(z.anzahl_laeufe, 4);
        assert_eq!(z.completed_runs, 2);
        assert_eq!(z.failed_runs, 2);
        // cache_hit ueber A+B+C: cache_read = 800+600+0 = 1400, input = 200+400+1000 = 1600,
        // Nenner = 3000 -> round(1_400_000 / 3000) = 467.
        assert_eq!(z.cache_hit_permille, Wert::Bekannt(467));
        // tokens_per_run ueber abgeschlossene Laeufe A (1200) + B (1200) / 2 = 1200.
        assert_eq!(z.tokens_per_run, Wert::Bekannt(1_200));

        // JSON enthaelt reine Ganzzahlen (keine Gleitkommazahlen).
        let json = serde_json::to_value(&z).unwrap();
        assert_eq!(json["cache_hit_permille"].as_u64(), Some(467));
        assert_eq!(json["tokens_per_run"].as_u64(), Some(1_200));
        assert_eq!(json["completed_runs"].as_u64(), Some(2));
        assert_eq!(json["failed_runs"].as_u64(), Some(2));
    }
}
