//! Berichts-, Datei-, Export- und Ordner-Oeffnen-Befehle.

use std::path::Path;

use kalnor_ledger::bericht::{
    FeldSumme, KostenSummen, LaufBericht, TokenSummen, ZeitraumBericht, bericht_je_lauf,
    bericht_zeitraum,
};
use kalnor_ledger::projektion::{BillingEingaben, Quelle, projiziere};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::ereignis::Ereignis;
use kalnor_protocol::{Payload, RunId, Wert};
use serde::Serialize;
use time::OffsetDateTime;

use crate::cli::{ExportArgs, FilesArgs, OpenArgs, ReportArgs};
use crate::ergebnisse::{self};
use crate::{fehler::Fehler, konfig};

use super::status::cwd_unveraendert;
use super::{daten_nur_lesen, parse_run_id};

/// Fuehrt `kalnor report` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigen Parametern, Preistabellen-, Ledger- oder Ausgabefehlern.
pub fn report(args: ReportArgs) -> Result<i32, Fehler> {
    let preise = konfig::preise_geladen()?;
    if args.by_model || args.by.is_some() || args.period.is_some() || args.origin.is_some() {
        return report_modell_ansicht(&args, &preise);
    }
    report_lauf_ansicht(&args, &preise)
}

fn report_modell_ansicht(
    args: &ReportArgs,
    preise: &kalnor_ledger::preise::PreisTabelle,
) -> Result<i32, Fehler> {
    let zeitraum = crate::bericht::zeitraum(args.period.as_deref())?;
    let herkunft = crate::bericht::herkunft(args.origin.as_deref())?;
    let wurzel = konfig::daten_verzeichnis()?;
    let ledger = match SqliteLedger::oeffnen_nur_lesen(wurzel.join("ledger.sqlite")) {
        Ok(ledger) => Some(ledger),
        Err(kalnor_ledger::LedgerFehler::Fehlt { .. }) => None,
        Err(fehler) => return Err(fehler.into()),
    };
    let extern_konfig = crate::bericht::ExternKonfig::fuer(&wurzel);
    let menge = match (&ledger, args.run.as_deref()) {
        (Some(ledger), Some(run)) => Some(crate::kette::anzeige::mitglieder(ledger, run)),
        _ => None,
    };
    let bericht = crate::bericht::laden_fuer(
        ledger.as_ref(),
        preise,
        zeitraum,
        menge.as_ref(),
        time::OffsetDateTime::now_utc(),
        herkunft,
        Some(&extern_konfig),
    )
    .map_err(Fehler::Bedienung)?;
    if args.json {
        println!("{}", serde_json::to_string(&bericht_json(&bericht)?)?);
    } else {
        if !bericht.by_model.is_empty() {
            match args.by.as_deref() {
                Some("system") => {
                    print!(
                        "{}",
                        crate::bericht::text_tabelle_system(&bericht.by_backend)
                    );
                }
                Some("month") => {
                    print!("{}", crate::bericht::text_tabelle_monat(&bericht.by_month));
                }
                _ => print!("{}", crate::bericht::text_tabelle(&bericht.by_model)),
            }
            println!(
                "Neu = Eingabe ungecacht + Cache geschrieben + Ausgabe; Cache gelesen steht separat."
            );
        }
        if bericht.by_model.is_empty() {
            println!("Kein Verbrauch im gewählten Zeitraum.");
        }
        if bericht
            .by_model
            .iter()
            .any(|zeile| zeile.origin == "external")
        {
            println!(
                "Hinweis: Externe Zeilen (Claude Code, Codex außerhalb von Kalnor) zeigen Kosten nur als API-Gegenwert. Abo-Nutzung kostet pro Token nichts."
            );
        }
        for abdeckung in &bericht.coverage {
            println!("{}", crate::bericht::abdeckung_text(abdeckung));
        }
        if let Some(overlap) = &bericht.archive_overlap {
            println!(
                "Archiv und Live-Erfassung überschneiden sich an {} Agent/UTC-Tagen. Archivanteile bleiben dort zur Vermeidung von Doppelzählung unberücksichtigt. Der Verbrauch kann unvollständig sein.{}",
                crate::bericht::zahl_de(overlap.affected_agent_days as u64),
                if overlap.local_host_known {
                    ""
                } else {
                    " Lokaler Hostname unbekannt."
                }
            );
        }
        if let Some(import) = &bericht.external_import {
            if let Some(fehler) = &import.error {
                println!(
                    "Import externer Sitzungen: Fehler: {}",
                    crate::terminal::terminal_sicher_zeile(fehler)
                );
            } else if !import.complete {
                println!(
                    "Import externer Sitzungen unvollständig ({} von {} Dateien, Frist erreicht); der nächste Aufruf liest nach.",
                    import.total_files.saturating_sub(import.pending_files),
                    import.total_files
                );
            }
        }
    }
    Ok(0)
}

fn report_lauf_ansicht(
    args: &ReportArgs,
    preise: &kalnor_ledger::preise::PreisTabelle,
) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let von = args.von.as_deref().map(konfig::parse_ts).transpose()?;
    let bis = args.bis.as_deref().map(konfig::parse_ts).transpose()?;

    let mut projektionen = Vec::new();
    let mut gemeldet_je_lauf = Vec::new();
    let menge = args
        .run
        .as_deref()
        .map(|run| crate::kette::anzeige::mitglieder(daten.ledger.as_ref(), run));
    let ist_kette_bericht = args.run.as_deref().is_some_and(|run| {
        RunId::parse(run)
            .ok()
            .and_then(|id| daten.ledger.ereignisse(&id).ok())
            .is_some_and(|e| crate::kette::anzeige::ist_kette(&e))
    });
    for run_id in &daten.ledger.lauf_ids()? {
        if let Some(menge) = &menge
            && !menge.contains(run_id.as_str())
        {
            continue;
        }
        let ereignisse = daten.ledger.ereignisse(run_id)?;
        if ereignisse.is_empty() {
            continue;
        }
        if !liegt_im_zeitraum(&ereignisse, von, bis)? {
            continue;
        }
        gemeldet_je_lauf.push(gemeldete_laufkosten(&ereignisse));
        projektionen.push(projiziere(
            &ereignisse,
            Quelle::Live,
            billing_modus(&ereignisse),
            preise,
            &BillingEingaben::default(),
        ));
    }
    let gemeldet_gesamt = feld_summe(&gemeldet_je_lauf);

    if args.json {
        if args.run.is_some() && projektionen.len() == 1 && !ist_kette_bericht {
            let projektion = &projektionen[0];
            let bericht = bericht_je_lauf(&projektion.requests, &projektion.billings);
            let ausgabe = LaufBerichtJson {
                bericht: &bericht,
                gemeldete_laufkosten: gemeldet_je_lauf[0],
            };
            println!("{}", serde_json::to_string(&bericht_json(&ausgabe)?)?);
        } else {
            let bericht = bericht_zeitraum(&projektionen);
            let ausgabe = ZeitraumBerichtJson {
                bericht: &bericht,
                gemeldete_laufkosten: gemeldet_gesamt,
            };
            println!("{}", serde_json::to_string(&bericht_json(&ausgabe)?)?);
        }
    } else if args.run.is_some() && projektionen.len() == 1 && !ist_kette_bericht {
        let projektion = &projektionen[0];
        let bericht = bericht_je_lauf(&projektion.requests, &projektion.billings);
        println!("run: {}", bericht.run_id);
        drucke_summen(
            &bericht.tokens,
            &bericht.kosten,
            &gemeldet_je_lauf[0],
            bericht.anzahl_requests,
            bericht.verworfen_duplikate,
        );
    } else {
        let bericht = bericht_zeitraum(&projektionen);
        println!("anzahl_laeufe: {}", bericht.anzahl_laeufe);
        drucke_summen(
            &bericht.tokens,
            &bericht.kosten,
            &gemeldet_gesamt,
            bericht.anzahl_requests,
            bericht.verworfen_duplikate,
        );
    }
    Ok(0)
}

/// Uebersetzt Berichtsfelder an der Schnittstelle, ohne Ledger-Formate zu aendern.
pub(crate) fn bericht_json(wert: &impl Serialize) -> Result<serde_json::Value, serde_json::Error> {
    fn englisch(wert: serde_json::Value) -> serde_json::Value {
        match wert {
            serde_json::Value::Object(felder) => serde_json::Value::Object(
                felder
                    .into_iter()
                    .map(|(name, wert)| {
                        let name = match name.as_str() {
                            "bekannt" => "known",
                            "unbekannt" => "unknown",
                            "anzahl_requests" => "request_count",
                            "anzahl_laeufe" => "run_count",
                            "verworfen_duplikate" => "duplicates_discarded",
                            "kosten" => "cost",
                            "dauer_ms" => "duration_ms",
                            "tokens_pro_sekunde" => "tokens_per_s",
                            "gemeldete_laufkosten" => "reported_run_cost",
                            _ => &name,
                        }
                        .to_owned();
                        (name, englisch(wert))
                    })
                    .collect(),
            ),
            serde_json::Value::Array(werte) => {
                serde_json::Value::Array(werte.into_iter().map(englisch).collect())
            }
            wert => wert,
        }
    }
    serde_json::to_value(wert).map(englisch)
}

/// JSON-Huelle fuer den Laufbericht mit den gemeldeten Laufkosten.
#[derive(Serialize)]
struct LaufBerichtJson<'a> {
    #[serde(flatten)]
    bericht: &'a LaufBericht,
    gemeldete_laufkosten: FeldSumme,
}

/// JSON-Huelle fuer den Zeitraum-Bericht mit den gemeldeten Laufkosten.
#[derive(Serialize)]
struct ZeitraumBerichtJson<'a> {
    #[serde(flatten)]
    bericht: &'a ZeitraumBericht,
    gemeldete_laufkosten: FeldSumme,
}

// ---------- Helfer ----------

/// Bestimmt den Abrechnungsmodus eines Laufs aus dem `run_started`-Backend.
pub(crate) use crate::bericht::billing_modus;

/// Prueft, ob der Start eines Laufs im Zeitraum liegt.
pub(super) fn liegt_im_zeitraum(
    ereignisse: &[Ereignis],
    von: Option<OffsetDateTime>,
    bis: Option<OffsetDateTime>,
) -> Result<bool, Fehler> {
    let Some(erstes) = ereignisse.first() else {
        return Ok(false);
    };
    let start = konfig::parse_ts(&erstes.ts)?;
    if let Some(von) = von
        && start < von
    {
        return Ok(false);
    }
    if let Some(bis) = bis
        && start > bis
    {
        return Ok(false);
    }
    Ok(true)
}

/// Rendert einen `Wert` als Text.
pub(super) fn wert_text<T: Serialize>(wert: &Wert<T>) -> String {
    match wert {
        Wert::Bekannt(wert) => serde_json::to_string(wert).unwrap_or_else(|_| "?".to_owned()),
        Wert::Unbekannt => "unknown".to_owned(),
    }
}

/// Rendert einen Enum-Wert im Wire-Format statt als Rust-Debug.
pub(super) fn serde_name<T: Serialize>(wert: &T) -> String {
    serde_json::to_value(wert)
        .ok()
        .and_then(|wert| wert.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Extrahiert die vom Backend gemeldeten Laufkosten aus dem letzten
/// `run_finished`-Ereignis. `None` bedeutet, dass kein `result` mit
/// `total_cost_usd` vorlag.
pub(crate) fn gemeldete_laufkosten(ereignisse: &[Ereignis]) -> FeldSumme {
    for ereignis in ereignisse.iter().rev() {
        if let Payload::RunFinished(beendet) = &ereignis.payload {
            return match &beendet.reported_cost_micro_usd {
                Some(Wert::Bekannt(betrag)) => FeldSumme {
                    bekannt: *betrag,
                    unbekannt: 0,
                },
                Some(Wert::Unbekannt) => FeldSumme {
                    bekannt: 0,
                    unbekannt: 1,
                },
                None => FeldSumme::default(),
            };
        }
    }
    FeldSumme::default()
}

/// Summiert Feld-Summen sattigend.
pub(crate) fn feld_summe(teile: &[FeldSumme]) -> FeldSumme {
    let mut summe = FeldSumme::default();
    for teil in teile {
        summe.bekannt = summe.bekannt.saturating_add(teil.bekannt);
        summe.unbekannt = summe.unbekannt.saturating_add(teil.unbekannt);
    }
    summe
}

/// Zeile einer Summe.
pub(super) fn feld_zeile(name: &str, summe: &FeldSumme) -> String {
    format!(
        "{name}: bekannt {} unbekannt {}",
        summe.bekannt, summe.unbekannt
    )
}

/// Druckt die gemeinsamen Summen eines Berichts.
pub(super) fn drucke_summen(
    tokens: &TokenSummen,
    kosten: &KostenSummen,
    gemeldete_laufkosten: &FeldSumme,
    anzahl_requests: u64,
    duplikate: u64,
) {
    println!("tokens:");
    println!("  {}", feld_zeile("input_uncached", &tokens.input_uncached));
    println!("  {}", feld_zeile("cache_read", &tokens.cache_read));
    println!("  {}", feld_zeile("cache_write", &tokens.cache_write));
    println!("  {}", feld_zeile("output", &tokens.output));
    println!("  {}", feld_zeile("reasoning", &tokens.reasoning));
    println!("kosten:");
    println!("  {}", feld_zeile("reported", &kosten.reported));
    println!("  {}", feld_zeile("computed", &kosten.computed));
    println!("  {}", feld_zeile("billed", &kosten.billed));
    println!(
        "{}",
        feld_zeile("gemeldete_laufkosten", gemeldete_laufkosten)
    );
    println!("anzahl_requests: {anzahl_requests}");
    println!("verworfene_duplikate: {duplikate}");
}

pub(super) fn menschenlesbar(groesse: u64) -> String {
    if groesse >= 1024 * 1024 {
        format!("{:.1} MiB", groesse as f64 / (1024.0 * 1024.0))
    } else if groesse >= 1024 {
        format!("{:.1} KiB", groesse as f64 / 1024.0)
    } else {
        format!("{groesse} B")
    }
}

/// Fuehrt `kalnor files` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltiger Lauf-ID, Datenordner-, Ergebnis- oder Ausgabefehlern.
pub fn dateien(args: FilesArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    let liste = ergebnisse::liste(
        daten.ledger.as_ref(),
        &daten.wurzel,
        &run_id,
        &cwd_unveraendert,
    )?;
    if args.json {
        println!("{}", serde_json::to_string(&liste)?);
        return Ok(0);
    }
    println!(
        "Projektordner: {}",
        crate::terminal::terminal_sicher_zeile(&liste.base)
    );
    if liste.files.is_empty() {
        println!("Keine Ergebnisdateien. Mit Lesezugriff (--access read) entstehen keine Dateien.");
        return Ok(0);
    }
    for datei in &liste.files {
        let zustand = match (datei.state.as_str(), datei.in_project) {
            ("open", _) => "offen (Arbeitskopie)",
            ("applied", true) => "übernommen",
            ("applied", false) => "übernommen, nicht mehr vorhanden",
            ("discarded", _) => "verworfen",
            (_, true) => "im Projektordner",
            _ => "unbekannt",
        };
        let art = match datei.kind.as_str() {
            "new" => "neu",
            "deleted" => "gelöscht",
            _ => "geändert",
        };
        println!(
            "{zustand:<32} {art:<9} {:>9}  {}",
            menschenlesbar(datei.size),
            crate::terminal::terminal_sicher_zeile(&datei.abs_path)
        );
    }
    if liste.open > 0 {
        println!(
            "{} Datei(en) liegen nur in der Arbeitskopie; `kalnor apply {}` speichert sie im Projektordner.",
            liste.open, args.run
        );
    }
    Ok(0)
}

/// Fuehrt `kalnor export` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei fehlendem Zielmodus, ungueltiger Lauf-ID, Datenordner-, Export- oder Dateisystemfehlern.
pub fn exportieren(args: ExportArgs) -> Result<i32, Fehler> {
    if args.zip.is_none()
        && args.answer.is_none()
        && args.code_blocks.is_none()
        && args.file.is_none()
    {
        return Err(Fehler::Bedienung(
            "export: --zip, --file, --answer oder --code-blocks angeben".to_owned(),
        ));
    }
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    if let (Some(datei), Some(ziel)) = (&args.file, &args.to) {
        let bytes = ergebnisse::datei_lesen(
            daten.ledger.as_ref(),
            &daten.wurzel,
            &run_id,
            &cwd_unveraendert,
            datei,
        )?;
        std::fs::write(ziel, &bytes)?;
        println!(
            "Datei geschrieben: {} ({})",
            ziel.display(),
            menschenlesbar(bytes.len() as u64)
        );
    }
    if let Some(ziel) = &args.zip {
        let zip = ergebnisse::zip_bauen(
            daten.ledger.as_ref(),
            &daten.wurzel,
            &run_id,
            &cwd_unveraendert,
        )?;
        std::fs::write(ziel, &zip)?;
        println!(
            "ZIP geschrieben: {} ({})",
            ziel.display(),
            menschenlesbar(zip.len() as u64)
        );
    }
    if let Some(ziel) = &args.answer {
        let text = ergebnisse::antwort_markdown(daten.ledger.as_ref(), &run_id)?;
        std::fs::write(ziel, text)?;
        println!("Antwort geschrieben: {}", ziel.display());
    }
    if let Some(ordner) = &args.code_blocks {
        let bloecke = ergebnisse::code_bloecke(daten.ledger.as_ref(), &run_id)?;
        std::fs::create_dir_all(ordner)?;
        for block in &bloecke {
            std::fs::write(ordner.join(&block.name), &block.inhalt)?;
            println!(
                "Codeblock geschrieben: {}",
                crate::terminal::terminal_sicher_zeile(
                    &ordner.join(&block.name).display().to_string()
                )
            );
        }
        if bloecke.is_empty() {
            println!("Die Antwort enthält keine Codeblöcke.");
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor open` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltiger Lauf-ID, Datenordner-, Ergebnis- oder Oeffnen-Fehlern.
pub fn ordner_oeffnen(args: OpenArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    let liste = ergebnisse::liste(
        daten.ledger.as_ref(),
        &daten.wurzel,
        &run_id,
        &cwd_unveraendert,
    )?;
    ergebnisse::ordner_oeffnen(Path::new(&liste.base))?;
    println!(
        "Geöffnet: {}",
        crate::terminal::terminal_sicher_zeile(&liste.base)
    );
    Ok(0)
}
