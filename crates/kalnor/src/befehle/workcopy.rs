//! Arbeitskopie- und Worktree-Befehle (`aenderungen`, `uebernehmen`, `verwerfen`, `worktree`).

use std::path::{Path, PathBuf};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{NeuesEreignis, Payload, RunId, Wert};
use kalnor_workcopy::{Aenderungen, Arbeitskopie, ArbeitskopieFehler};
use serde_json::json;
use time::OffsetDateTime;

use crate::cli::{AenderungenArgs, UebernehmenArgs, VerwerfenArgs, WorktreeArgs, WorktreeBefehl};
use crate::git_worktree::{GitWorktree, GitWorktreeFehler};
use crate::{fehler::Fehler, konfig};

use super::{Daten, daten_nur_lesen, daten_oeffnen, parse_run_id, schreibe_stderr};

/// Zielunterhaltung eines CLI-Aufrufs: Session, Basis und letzter Lauf.
pub(super) struct UnterhaltungZiel {
    session_id: String,
    basis: PathBuf,
    ziel_run: RunId,
}

/// Sucht die vererbbare Sitzungs-Arbeitskopie entlang von `parent_run_id`.
/// Kettenkopien duerfen auch ueber aeltere Vorfahren nie vererbt werden.
#[must_use]
pub fn arbeitskopie_fuer_run_in_ledger(
    daten_wurzel: &Path,
    ledger: &SqliteLedger,
    run_id: &RunId,
    erwartete_basis: Option<&Path>,
) -> Option<(String, PathBuf)> {
    let erwartet_kanon =
        erwartete_basis.map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let mut besucht = std::collections::HashSet::new();
    let mut aktuell = Some(run_id.clone());
    let mut schritte = 0usize;
    while let Some(rid) = aktuell {
        if schritte >= 64 || !besucht.insert(rid.as_str().to_owned()) {
            break;
        }
        schritte += 1;
        let Ok(ereignisse) = ledger.ereignisse(&rid) else {
            break;
        };
        let gestartet = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        });
        if let Some(g) = gestartet
            && let Some(session) = g.arbeitskopie_schluessel()
            && kalnor_workcopy::session_id_gueltig(session)
            && let Wert::Bekannt(cwd) = &g.cwd
        {
            let basis = PathBuf::from(cwd);
            let basis_passt = match &erwartet_kanon {
                Some(erwartet) => {
                    let basis_kanon =
                        std::fs::canonicalize(&basis).unwrap_or_else(|_| basis.clone());
                    basis_kanon == *erwartet
                }
                None => true,
            };
            if basis_passt && Arbeitskopie::oeffnen(daten_wurzel, session, &basis).is_ok() {
                return Some((session.to_owned(), basis));
            }
        }
        aktuell = ereignisse
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => t.parent_run_id.as_deref(),
                _ => None,
            })
            .and_then(|parent| RunId::parse(parent).ok());
    }
    None
}

/// Loest einen Lauf auf den Arbeitskopie-Schluessel und den juengsten Lauf dieser
/// Unterhaltung auf. Der Schluessel folgt `LaufGestartet::arbeitskopie_schluessel`
/// ([`kalnor_protocol::ereignis::LaufGestartet::arbeitskopie_schluessel`]):
/// zuerst `workcopy_id`, sonst `session_id`.
pub(super) fn unterhaltung_ziel(
    daten_wurzel: &Path,
    ledger: &SqliteLedger,
    eingabe: &str,
) -> Result<UnterhaltungZiel, Fehler> {
    let run_id = parse_run_id(eingabe)?;
    let (schluessel, cwd) = run_started_mit_basis(ledger, &run_id)?;
    let mut basis = match &cwd {
        Wert::Bekannt(cwd) => PathBuf::from(cwd),
        _ => {
            return Err(Fehler::Bedienung(format!(
                "changes/apply/discard: Lauf {run_id} hat kein bekanntes Arbeitsverzeichnis"
            )));
        }
    };
    let session_id = match schluessel {
        Some(s) if Arbeitskopie::oeffnen(daten_wurzel, &s, &basis).is_ok() => s,
        opt => {
            if let Some((gefunden_id, gefunden_basis)) =
                arbeitskopie_fuer_run_in_ledger(daten_wurzel, ledger, &run_id, Some(&basis))
            {
                basis = gefunden_basis;
                gefunden_id
            } else {
                opt.ok_or_else(|| {
                    Fehler::Bedienung(format!(
                        "changes/apply/discard: Lauf {run_id} hat keine gültige Session-ID"
                    ))
                })?
            }
        }
    };
    let mut ziel = run_id.clone();
    let mut ziel_ts: Option<OffsetDateTime> = ledger
        .ereignisse(&run_id)?
        .first()
        .and_then(|ereignis| konfig::parse_ts(&ereignis.ts).ok());
    for lauf in ledger.lauf_ids()? {
        let ereignisse = ledger.ereignisse(&lauf)?;
        let Some(gestartet) = ereignisse
            .iter()
            .find_map(|ereignis| match &ereignis.payload {
                Payload::RunStarted(gestartet) => Some(gestartet),
                _ => None,
            })
        else {
            continue;
        };
        if gestartet.arbeitskopie_schluessel() != Some(session_id.as_str()) {
            continue;
        }
        let ts = ereignisse
            .first()
            .and_then(|ereignis| konfig::parse_ts(&ereignis.ts).ok());
        if ziel_ts.is_none() || ts.is_some_and(|ts| ziel_ts.is_some_and(|ziel| ts > ziel)) {
            ziel_ts = ts.or(ziel_ts);
            ziel = lauf;
        }
    }
    Ok(UnterhaltungZiel {
        session_id,
        basis,
        ziel_run: ziel,
    })
}

/// Liefert `(Schluessel der Arbeitskopie, cwd)` aus `run_started` eines Laufs.
pub(super) fn run_started_mit_basis(
    ledger: &SqliteLedger,
    run_id: &RunId,
) -> Result<(Option<String>, Wert<String>), Fehler> {
    let ereignisse = ledger.ereignisse(run_id)?;
    let gestartet = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
        .ok_or_else(|| Fehler::Bedienung(format!("Lauf {run_id} hat kein run_started-Ereignis")))?;
    Ok((
        gestartet.arbeitskopie_schluessel().map(str::to_owned),
        gestartet.cwd.clone(),
    ))
}

/// Oeffnet die Arbeitskopie einer Unterhaltung ohne Sperre.
pub(super) fn arbeitskopie_oeffnen(
    daten: &Daten,
    ziel: &UnterhaltungZiel,
) -> Result<Arbeitskopie, Fehler> {
    Arbeitskopie::oeffnen(&daten.wurzel, &ziel.session_id, &ziel.basis).map_err(Fehler::from)
}

/// Fuehrt `kalnor changes` aus.
pub fn aenderungen(args: AenderungenArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let ziel = unterhaltung_ziel(&daten.wurzel, daten.ledger.as_ref(), &args.run)?;
    let ak = match Arbeitskopie::oeffnen(&daten.wurzel, &ziel.session_id, &ziel.basis) {
        Ok(ak) => ak,
        Err(ArbeitskopieFehler::Fehlt(_)) => {
            if args.json {
                println!("{}", json!({"working_copy": false}));
            } else {
                eprintln!("keine Arbeitskopie für Lauf {}", args.run);
            }
            return Ok(1);
        }
        Err(fehler) => return Err(Fehler::from(fehler)),
    };

    if let Some(pfad) = &args.diff {
        let diff = ak.datei_diff(pfad)?;
        println!("{}", serde_json::to_string(&diff)?);
        return Ok(0);
    }

    let aenderungen = ak.aenderungen()?;
    if args.json {
        let eintraege: Vec<serde_json::Value> = aenderungen
            .eintraege
            .iter()
            .map(|eintrag| {
                json!({
                    "path": eintrag.pfad,
                    "kind": art_name(eintrag.art),
                    "type": typ_name(eintrag.typ),
                    "size": eintrag.groesse,
                    "permissions": eintrag.rechte,
                    "ignored": eintrag.ignoriert,
                    "blocked": eintrag.gesperrt_grund.clone(),
                    "conflict": eintrag.konflikt,
                })
            })
            .collect();
        let zusammenfassung = aenderungen.zusammenfassung;
        println!(
            "{}",
            serde_json::to_string(&json!({
                "working_copy": true,
                "state_hash": aenderungen.stand,
                "base_display": ziel.basis.display().to_string(),
                "entries": eintraege,
                "summary": {
                    "new": zusammenfassung.neu,
                    "changed": zusammenfassung.geaendert,
                    "deleted": zusammenfassung.geloescht,
                    "ignored": zusammenfassung.ignoriert,
                    "blocked": zusammenfassung.gesperrt,
                    "conflicts": zusammenfassung.konflikte,
                },
                "truncated": aenderungen.abgeschnitten,
            }))?
        );
    } else {
        print!(
            "{}",
            aenderungen_text(&aenderungen, &ziel.basis.display().to_string())
        );
    }
    Ok(0)
}

/// Lesbare Art-Bezeichnung fuer die Textausgabe (mit Umlauten, im Gegensatz
/// zu den ASCII-Werten der JSON-Ausgabe).
pub(super) fn art_anzeige(art: kalnor_workcopy::Art) -> &'static str {
    match art {
        kalnor_workcopy::Art::Neu => "neu",
        kalnor_workcopy::Art::Geaendert => "geändert",
        kalnor_workcopy::Art::Geloescht => "gelöscht",
    }
}

/// Baut die Textausgabe von `kalnor changes`: Kopfzeile mit den Zahlen
/// der Zusammenfassung, hoechstens 20 Eintraege und bei mehr eine Summenzeile.
pub(super) fn aenderungen_text(aenderungen: &Aenderungen, basis_anzeige: &str) -> String {
    let zusammenfassung = aenderungen.zusammenfassung;
    let mut zeilen = vec![
        "arbeitskopie: true".to_owned(),
        format!(
            "basis: {}",
            crate::terminal::terminal_sicher_zeile(basis_anzeige)
        ),
        format!(
            "neu: {}  geändert: {}  gelöscht: {}  ignoriert: {}  gesperrt: {}",
            zusammenfassung.neu,
            zusammenfassung.geaendert,
            zusammenfassung.geloescht,
            zusammenfassung.ignoriert,
            zusammenfassung.gesperrt,
        ),
    ];
    let sichtbar = aenderungen.eintraege.len().min(20);
    for eintrag in &aenderungen.eintraege[..sichtbar] {
        zeilen.push(format!(
            "{} {} {} {} bytes{}{}",
            crate::terminal::terminal_sicher_zeile(&eintrag.pfad),
            art_anzeige(eintrag.art),
            typ_name(eintrag.typ),
            eintrag.groesse,
            if eintrag.ignoriert { " ignoriert" } else { "" },
            if eintrag.gesperrt {
                format!(
                    " gesperrt ({})",
                    crate::terminal::terminal_sicher_zeile(
                        eintrag.gesperrt_grund.as_deref().unwrap_or("")
                    )
                )
            } else {
                String::new()
            }
        ));
    }
    if aenderungen.eintraege.len() > 20 {
        let rest = &aenderungen.eintraege[20..];
        let ignoriert = rest.iter().filter(|eintrag| eintrag.ignoriert).count();
        zeilen.push(format!(
            "… und {} weitere, davon {} ignoriert",
            rest.len(),
            ignoriert
        ));
    }
    zeilen
        .into_iter()
        .map(|zeile| format!("{}\n", crate::terminal::terminal_sicher(&zeile)))
        .collect()
}

pub(super) fn baue_auswahl(
    dateien: &[String],
    hunks: &[String],
) -> Result<Option<kalnor_workcopy::UebernahmeAuswahl>, Fehler> {
    if dateien.is_empty() && hunks.is_empty() {
        return Ok(None);
    }
    let mut hunk_karte: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for angabe in hunks {
        let Some((pfad, index_text)) = angabe.rsplit_once(':') else {
            return Err(Fehler::Bedienung(format!(
                "ungültige --hunk-Angabe (erwartet <pfad>:<index>): {angabe}"
            )));
        };
        if pfad.is_empty() {
            return Err(Fehler::Bedienung(format!(
                "ungültige --hunk-Angabe (Pfad fehlt): {angabe}"
            )));
        }
        let index: usize = index_text.parse().map_err(|_| {
            Fehler::Bedienung(format!(
                "ungültiger Hunk-Index in --hunk (erwartet Ganzzahl >= 0): {angabe}"
            ))
        })?;
        hunk_karte.entry(pfad.to_owned()).or_default().push(index);
    }
    Ok(Some(kalnor_workcopy::UebernahmeAuswahl {
        dateien: dateien.to_vec(),
        hunks: hunk_karte,
    }))
}

pub(super) fn ungueltige_auswahl_ausgabe(json: bool, meldung: &str) -> Result<i32, Fehler> {
    if json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "error": "invalid_selection",
                "message": meldung,
            }))?
        );
    } else {
        schreibe_stderr(meldung);
    }
    Ok(2)
}

/// Fuehrt `kalnor apply` aus.
pub fn uebernehmen(args: UebernehmenArgs) -> Result<i32, Fehler> {
    let auswahl = match baue_auswahl(&args.dateien, &args.hunks) {
        Ok(auswahl) => auswahl,
        Err(Fehler::Bedienung(meldung)) => {
            return ungueltige_auswahl_ausgabe(args.json, &meldung);
        }
        Err(fehler) => return Err(fehler),
    };
    let daten = daten_oeffnen()?;
    let ziel = unterhaltung_ziel(&daten.wurzel, daten.ledger.as_ref(), &args.run)?;
    // Geteilte Sperre fuer die Dauer der Mutation; unter ihr wird die Reservierung geprueft.
    let _nutzung =
        match crate::kette::reservierung::nutzung_beginnen(&daten.wurzel, &ziel.basis, None) {
            Ok(wache) => wache,
            Err(fehler) => {
                if args.json {
                    println!(
                        "{}",
                        json!({"error": "chain_reserved", "message": fehler.to_string()})
                    );
                } else {
                    // Die Reservierung nennt den Projektordner (Dateiname, Fremdtext).
                    schreibe_stderr(&fehler.to_string());
                }
                return Ok(5);
            }
        };
    let mut ak = arbeitskopie_oeffnen(&daten, &ziel)?;
    if args.rueckgaengig {
        return rueckgaengig_ausgabe(args.json, ak.uebernahme_rueckgaengig());
    }
    let ergebnis = match (&auswahl, args.stand.as_deref()) {
        (Some(auswahl), stand) => ak.uebernehmen_auswahl(args.trotz_konflikt, stand, auswahl),
        (None, Some(stand)) => ak.uebernehmen_mit_stand(args.trotz_konflikt, stand),
        (None, None) => ak.uebernehmen(args.trotz_konflikt),
    };
    match ergebnis {
        Ok(bericht) => {
            daten.ledger.anhaengen(
                &ziel.ziel_run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: konfig::jetzt_ts(),
                    actor_id: "cli".to_owned(),
                    payload: Payload::ChangesApplied(kalnor_protocol::AenderungenAngewandt {
                        session_id: ziel.session_id.clone(),
                        files_new: bericht.neu as u64,
                        files_changed: bericht.geaendert as u64,
                        files_deleted: bericht.geloescht as u64,
                        bytes: bericht.bytes,
                        conflicts_overridden: bericht.konflikte_ueberschrieben as u64,
                        entries: Some(
                            bericht
                                .eintraege
                                .iter()
                                .take(crate::ergebnisse::MAX_EREIGNIS_DATEIEN)
                                .map(|datei| kalnor_protocol::DateiEintrag {
                                    path: datei.pfad.clone(),
                                    kind: art_name(datei.art).to_owned(),
                                    size: datei.groesse,
                                })
                                .collect(),
                        ),
                        partial: bericht.teilweise.then_some(true),
                    }),
                },
            )?;
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "new": bericht.neu,
                        "changed": bericht.geaendert,
                        "deleted": bericht.geloescht,
                        "bytes": bericht.bytes,
                        "skipped_blocked": bericht.gesperrt_uebersprungen,
                        "skipped_ignored": bericht.ignoriert_uebersprungen,
                        "conflicts_overridden": bericht.konflikte_ueberschrieben,
                        "target": ziel.basis.display().to_string(),
                        "undo_available": bericht.rueckgaengig_moeglich,
                        "undo_reason": bericht.rueckgaengig_grund,
                        "partial": bericht.teilweise,
                        "remaining": bericht.verbleibend,
                    }))?
                );
            } else if bericht.teilweise {
                println!(
                    "teilweise übernommen: {} neu, {} geändert, {} gelöscht, {} bytes ({} offen) -> {}",
                    bericht.neu,
                    bericht.geaendert,
                    bericht.geloescht,
                    bericht.bytes,
                    bericht.verbleibend,
                    crate::terminal::terminal_sicher_zeile(&ziel.basis.display().to_string())
                );
            } else {
                println!(
                    "übernommen: {} neu, {} geändert, {} gelöscht, {} bytes -> {}",
                    bericht.neu,
                    bericht.geaendert,
                    bericht.geloescht,
                    bericht.bytes,
                    crate::terminal::terminal_sicher_zeile(&ziel.basis.display().to_string())
                );
            }
            Ok(0)
        }
        Err(ArbeitskopieFehler::Bedienung(meldung)) => {
            ungueltige_auswahl_ausgabe(args.json, &meldung)
        }
        Err(ArbeitskopieFehler::StandAbweichend) => {
            eprintln!("Änderungen haben sich geändert");
            Ok(6)
        }
        Err(ArbeitskopieFehler::Gesperrt) => {
            if args.json {
                println!("{}", json!({"error": "working_copy_locked"}));
            } else {
                eprintln!("Arbeitskopie ist durch einen laufenden Lauf gesperrt");
            }
            Ok(5)
        }
        Err(ArbeitskopieFehler::Konflikte(pfade)) => {
            if args.json {
                println!("{}", serde_json::to_string(&json!({"conflicts": pfade}))?);
            } else {
                eprintln!(
                    "unbestätigte Konflikte: {}",
                    pfade
                        .iter()
                        .map(|pfad| crate::terminal::terminal_sicher_zeile(pfad).into_owned())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Ok(4)
        }
        Err(fehler) => Err(Fehler::from(fehler)),
    }
}

/// Fuehrt `kalnor discard` aus.
pub fn verwerfen(args: VerwerfenArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let ziel = unterhaltung_ziel(&daten.wurzel, daten.ledger.as_ref(), &args.run)?;
    // Geteilte Sperre fuer die Dauer der Mutation; unter ihr wird die Reservierung geprueft.
    let _nutzung =
        match crate::kette::reservierung::nutzung_beginnen(&daten.wurzel, &ziel.basis, None) {
            Ok(wache) => wache,
            Err(fehler) => {
                if args.json {
                    println!(
                        "{}",
                        json!({"error": "chain_reserved", "message": fehler.to_string()})
                    );
                } else {
                    // Die Reservierung nennt den Projektordner (Dateiname, Fremdtext).
                    schreibe_stderr(&fehler.to_string());
                }
                return Ok(5);
            }
        };
    let ak = arbeitskopie_oeffnen(&daten, &ziel)?;
    if args.rueckgaengig {
        let ergebnis =
            ak.verwerfen_rueckgaengig()
                .map(|anzahl| kalnor_workcopy::RueckgaengigBericht {
                    files: anzahl,
                    ..Default::default()
                });
        return rueckgaengig_ausgabe(args.json, ergebnis);
    }
    // Die Dateiliste muss vor dem Verwerfen ermittelt werden; ein Fehler dabei
    // verhindert das Verwerfen nicht (die Liste fehlt dann im Ereignis).
    let verworfen_liste = ak.aenderungen().ok().map(|aenderungen| {
        aenderungen
            .eintraege
            .iter()
            .filter(|eintrag| !eintrag.ignoriert && eintrag.typ == kalnor_workcopy::Typ::Datei)
            .take(crate::ergebnisse::MAX_EREIGNIS_DATEIEN)
            .map(|eintrag| kalnor_protocol::DateiEintrag {
                path: eintrag.pfad.clone(),
                kind: art_name(eintrag.art).to_owned(),
                size: eintrag.groesse,
            })
            .collect::<Vec<_>>()
    });
    match ak.verwerfen() {
        Ok(anzahl) => {
            daten.ledger.anhaengen(
                &ziel.ziel_run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: konfig::jetzt_ts(),
                    actor_id: "cli".to_owned(),
                    payload: Payload::ChangesDiscarded(kalnor_protocol::AenderungenVerworfen {
                        session_id: ziel.session_id.clone(),
                        files: anzahl as u64,
                        entries: verworfen_liste,
                    }),
                },
            )?;
            if args.json {
                println!("{}", json!({"discarded": anzahl}));
            } else {
                println!("verworfen: {anzahl}");
            }
            Ok(0)
        }
        Err(ArbeitskopieFehler::Gesperrt) => {
            if args.json {
                println!("{}", json!({"error": "working_copy_locked"}));
            } else {
                eprintln!("Arbeitskopie ist durch einen laufenden Lauf gesperrt");
            }
            Ok(5)
        }
        Err(fehler) => Err(Fehler::from(fehler)),
    }
}

/// Sucht den aktiven Git-Worktree eines Laufs (ueber `session_id`, vorlaeufige `sess_<hex>`
/// oder entlang von `parent_run_id` rueckwaerts durch die Unterhaltung).
#[must_use]
pub fn worktree_fuer_run_in_ledger(
    daten_wurzel: &Path,
    ledger: &SqliteLedger,
    run_id: &RunId,
) -> Option<GitWorktree> {
    let mut besucht = std::collections::HashSet::new();
    let mut aktuell = Some(run_id.clone());
    let mut schritte = 0usize;
    while let Some(rid) = aktuell {
        if schritte >= 64 || !besucht.insert(rid.as_str().to_owned()) {
            break;
        }
        schritte += 1;
        let Ok(ereignisse) = ledger.ereignisse(&rid) else {
            break;
        };
        let gestartet = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        });
        let basis_opt = gestartet.and_then(|g| g.cwd.bekannt()).map(PathBuf::from);
        if let Some(session) = gestartet.and_then(|g| g.arbeitskopie_schluessel())
            && let Ok(wt) = GitWorktree::oeffnen(daten_wurzel, session, basis_opt.as_deref())
        {
            return Some(wt);
        }
        let vorlaeufig = format!("sess_{}", rid.as_str().trim_start_matches("run_"));
        if let Ok(wt) = GitWorktree::oeffnen(daten_wurzel, &vorlaeufig, basis_opt.as_deref()) {
            return Some(wt);
        }
        aktuell = ereignisse
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => t.parent_run_id.as_deref(),
                _ => None,
            })
            .and_then(|parent| RunId::parse(parent).ok());
    }
    None
}

pub(super) fn worktree_fehlt_ausgabe(json: bool, run: &str) -> i32 {
    if json {
        println!(
            "{}",
            json!({"error": format!("Kein Git-Worktree für Lauf {run}"), "reason": "not_found"})
        );
    } else {
        eprintln!("Kein Git-Worktree für Lauf {run}");
    }
    2
}

/// Fuehrt `kalnor worktree status|merge|discard` aus.
pub fn worktree(args: WorktreeArgs) -> Result<i32, Fehler> {
    match args.befehl {
        WorktreeBefehl::Status(a) => {
            let daten = daten_nur_lesen()?;
            let run_id = parse_run_id(&a.run)?;
            let Some(wt) =
                worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), &run_id)
            else {
                return Ok(worktree_fehlt_ausgabe(a.json, &a.run));
            };
            let st = wt.status()?;
            if a.json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                println!(
                    "Branch: {} (Basis: {}, +{} Commits, {} uncommittet, Pfad: {})",
                    st.branch,
                    st.target_branch.as_deref().unwrap_or("-"),
                    st.commits_ahead,
                    st.dirty_files,
                    crate::terminal::terminal_sicher_zeile(&st.path)
                );
                for f in &st.files {
                    println!(
                        "  {} {}",
                        f.status,
                        crate::terminal::terminal_sicher_zeile(&f.path)
                    );
                }
            }
            Ok(0)
        }
        WorktreeBefehl::Merge(a) => {
            let daten = daten_oeffnen()?;
            let run_id = parse_run_id(&a.run)?;
            let Some(wt) =
                worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), &run_id)
            else {
                return Ok(worktree_fehlt_ausgabe(a.json, &a.run));
            };
            match wt.mergen(a.commit_dirty, a.behalten) {
                Ok(erg) => {
                    if a.json {
                        println!("{}", serde_json::to_string(&erg)?);
                    } else {
                        println!(
                            "übernommen: Branch {} -> {} ({})",
                            erg.branch,
                            erg.target_branch.as_deref().unwrap_or("HEAD"),
                            erg.strategy
                        );
                        if !erg.cleaned_up && !a.behalten {
                            println!(
                                "Worktree mit lokalen Dateien bleibt erhalten: {}",
                                wt.baum().display()
                            );
                        }
                    }
                    Ok(0)
                }
                Err(GitWorktreeFehler::Gesperrt) => {
                    if a.json {
                        println!(
                            "{}",
                            json!({"error": "Git-Worktree ist durch einen aktiven Lauf gesperrt", "reason": "run_active"})
                        );
                    } else {
                        eprintln!("Git-Worktree ist durch einen aktiven Lauf gesperrt");
                    }
                    Ok(5)
                }
                Err(GitWorktreeFehler::Konflikt(msg)) => {
                    if a.json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({"error": msg, "reason": "conflict"}))?
                        );
                    } else {
                        eprintln!("{msg}");
                    }
                    Ok(4)
                }
                Err(GitWorktreeFehler::Schmutzig(msg)) => {
                    if a.json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({"error": msg, "reason": "dirty"}))?
                        );
                    } else {
                        eprintln!("{msg}");
                    }
                    Ok(4)
                }
                Err(fehler) => Err(Fehler::from(fehler)),
            }
        }
        WorktreeBefehl::Discard(a) => {
            let daten = daten_oeffnen()?;
            let run_id = parse_run_id(&a.run)?;
            let Some(wt) =
                worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), &run_id)
            else {
                return Ok(worktree_fehlt_ausgabe(a.json, &a.run));
            };
            let branch = wt.branch().to_owned();
            match wt.verwerfen() {
                Ok(()) => {
                    if a.json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({"discarded": true, "branch": branch}))?
                        );
                    } else {
                        println!("verworfen: Branch {branch}");
                    }
                    Ok(0)
                }
                Err(GitWorktreeFehler::Gesperrt) => {
                    if a.json {
                        println!(
                            "{}",
                            json!({"error": "Git-Worktree ist durch einen aktiven Lauf gesperrt", "reason": "run_active"})
                        );
                    } else {
                        eprintln!("Git-Worktree ist durch einen aktiven Lauf gesperrt");
                    }
                    Ok(5)
                }
                Err(fehler) => Err(Fehler::from(fehler)),
            }
        }
    }
}

/// Ausgabe und Exit-Code von `apply --undo` und `discard --undo`: 0 erledigt, 4 Dateien
/// seit der Uebernahme veraendert (nichts geaendert), 5 gesperrt, 7 nicht moeglich.
pub(super) fn rueckgaengig_ausgabe(
    json: bool,
    ergebnis: Result<kalnor_workcopy::RueckgaengigBericht, ArbeitskopieFehler>,
) -> Result<i32, Fehler> {
    match ergebnis {
        Ok(bericht) => {
            if json {
                println!("{}", serde_json::to_string(&bericht)?);
            } else {
                println!("rückgängig gemacht: {} Dateien", bericht.files);
            }
            Ok(0)
        }
        Err(ArbeitskopieFehler::Gesperrt) => {
            if json {
                println!("{}", json!({"error": "working_copy_locked"}));
            } else {
                eprintln!("Arbeitskopie ist durch einen laufenden Lauf gesperrt");
            }
            Ok(5)
        }
        Err(ArbeitskopieFehler::RueckgaengigKonflikte(pfade)) => {
            if json {
                println!("{}", serde_json::to_string(&json!({"conflicts": pfade}))?);
            } else {
                eprintln!(
                    "Rückgängig nicht möglich, diese Dateien wurden seit der Übernahme verändert: {}",
                    pfade
                        .iter()
                        .map(|pfad| crate::terminal::terminal_sicher_zeile(pfad).into_owned())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Ok(4)
        }
        Err(ArbeitskopieFehler::KeinRueckgaengig(grund)) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({"error": "undo_unavailable", "message": grund}))?
                );
            } else {
                eprintln!("Rückgängig nicht möglich: {grund}");
            }
            Ok(7)
        }
        Err(fehler) => Err(Fehler::from(fehler)),
    }
}

pub(super) fn art_name(art: kalnor_workcopy::Art) -> &'static str {
    match art {
        kalnor_workcopy::Art::Neu => "new",
        kalnor_workcopy::Art::Geaendert => "changed",
        kalnor_workcopy::Art::Geloescht => "deleted",
    }
}

pub(super) fn typ_name(typ: kalnor_workcopy::Typ) -> &'static str {
    match typ {
        kalnor_workcopy::Typ::Datei => "file",
        kalnor_workcopy::Typ::Symlink => "symlink",
        kalnor_workcopy::Typ::Sonderdatei => "special",
        kalnor_workcopy::Typ::Ordner => "directory",
    }
}

/// Anzahl offener, uebernehmbarer Aenderungen in der Arbeitskopie eines Laufs.
pub(crate) fn offene_aenderungen_anzahl(daten: &Daten, run_id: &RunId) -> usize {
    let Ok(ereignisse) = daten.ledger.ereignisse(run_id) else {
        return 0;
    };
    let Some(gestartet) = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
    else {
        return 0;
    };
    let (Some(session), Wert::Bekannt(cwd)) = (gestartet.arbeitskopie_schluessel(), &gestartet.cwd)
    else {
        return 0;
    };
    let Ok(ak) = Arbeitskopie::oeffnen(&daten.wurzel, session, Path::new(cwd)) else {
        return 0;
    };
    let Ok(aenderungen) = ak.aenderungen() else {
        return 0;
    };
    aenderungen
        .eintraege
        .iter()
        .filter(|eintrag| !eintrag.gesperrt && !eintrag.ignoriert)
        .count()
}
