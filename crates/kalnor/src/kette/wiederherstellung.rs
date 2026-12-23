//! Recovery der Ketten (Spec "Abbruch, Absturz, Recovery"), Teil von
//! `kalnor recover` und `kalnor chain cancel` bei totem Supervisor.
//!
//! Eine Kette gilt als verwaist, wenn ihr Owner (PID plus Startzeit) tot ist. Dann
//! beendet die Recovery ueberlebende Schrittlaeufe und Pruefungen, bestaetigt leere
//! cgroups, setzt offene Schrittlaeufe und die Kette auf `orphaned` (Zustand
//! `unknown`) und gibt die Reservierung frei, nur mit [`AufraeumNachweis`]. Sie ist
//! wiederholbar und setzt nie fort. Scheitert das Aufraeumen, bleibt die
//! Reservierung und die Meldung sagt es.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, StateStore};
use kalnor_lifecycle::{Ablaeufe, RecoveryErgebnis};
use kalnor_protocol::{Payload, RunId, Wert};
use kalnor_runner::prozess::signalisiere_supervisor;
use kalnor_runner::typen::Leben;
use kalnor_runner::{
    PidDatei, RecoveryAktion, SupervisorSignal, recover as runner_recover, supervisor_lebt,
};
use rustix::process::Signal;

use super::dateien::{KETTEN_ORDNER, Owner, OwnerLeben, cgroup_basis_lesen, ketten_verzeichnis};
use super::reservierung::{
    AufraeumNachweis, ReservierungFehler, dateien_der_kette, freigeben_datei,
};
use super::schritt::{
    cgroup_bestaetigen, kind_datei_entfernen, kind_lesen, schrittlauf_abschliessen, sperre_frei,
};
use crate::befehle::{Daten, ist_terminal_zustand};
use crate::konfig;

/// So lange darf ein ueberlebender Schrittlauf nach SIGTERM aufraeumen.
const TERM_FRIST: Duration = Duration::from_secs(10);
/// So lange wartet die Recovery nach SIGKILL auf das Ende des Prozesses.
const KILL_FRIST: Duration = Duration::from_secs(5);
const LEASE_MS: u64 = 60_000;

/// Meldung zu einer Kette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meldung {
    /// Lauf-ID der Kette.
    pub run: String,
    /// Text fuer die Ausgabe.
    pub text: String,
    /// `false`: Aufraeumen nicht bestaetigt oder Fehler (Exit 1 von `recover`).
    pub ok: bool,
}

fn meldung(run: &RunId, ok: bool, text: impl Into<String>) -> Meldung {
    Meldung {
        run: run.as_str().to_owned(),
        text: text.into(),
        ok,
    }
}

/// Wartet, bis der Prozess weg ist (oder die Frist ablaeuft); `true`, wenn weg.
fn warte_auf_ende(pid: u32, start: u64, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    loop {
        if supervisor_lebt(pid, start) == Leben::Tot {
            return true;
        }
        if Instant::now() >= ende {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Beendet einen Prozess nachweislich (SIGTERM, dann SIGKILL); `Err`, wenn er nicht
/// feststellbar oder nicht beendbar ist.
fn prozess_beenden(pid: u32, start: u64) -> Result<(), String> {
    match supervisor_lebt(pid, start) {
        Leben::Tot => return Ok(()),
        Leben::Unbekannt => return Err(format!("Prozess {pid} nicht feststellbar")),
        Leben::Lebt => {}
    }
    for (signal, frist) in [(Signal::TERM, TERM_FRIST), (Signal::KILL, KILL_FRIST)] {
        match signalisiere_supervisor(pid, start, signal) {
            Ok(SupervisorSignal::Tot) => return Ok(()),
            Ok(SupervisorSignal::Gesendet) => {
                if warte_auf_ende(pid, start, frist) {
                    return Ok(());
                }
            }
            Err(fehler) => return Err(format!("Prozess {pid}: {fehler}")),
        }
    }
    Err(format!("Prozess {pid} lässt sich nicht beenden"))
}

/// Beendet einen Schrittlauf samt Rest: Kind (aus `.child`), Supervisor (PID-Datei),
/// Lauf-cgroup; setzt den Lauf im Ledger auf `unknown`, falls er offen war.
fn schrittlauf_beenden(daten: &Daten, kette: &str, schritt: &RunId) -> Result<(), String> {
    let fehler = |f: String| format!("Schrittlauf {schritt}: {f}");
    let mut cgroups: Vec<PathBuf> = Vec::new();
    let mut nachweisbar = false;
    if let Some(kind) = kind_lesen(&daten.wurzel, kette, schritt.as_str()) {
        if let (Some(pid), Some(start)) = (kind.pid, kind.startzeit) {
            prozess_beenden(pid, start).map_err(fehler)?;
        }
        if let Some(cgroup) = kind.cgroup {
            nachweisbar = true;
            cgroups.push(cgroup);
        }
    }
    let pid_pfad = daten.wurzel.join("pid").join(schritt.as_str());
    match PidDatei::lesen(&pid_pfad) {
        Ok(pid) => {
            nachweisbar = true;
            // Der Supervisor des Laufs (das `kalnor run`-Kind), falls er nicht das Kind war.
            prozess_beenden(pid.supervisor_pid, pid.supervisor_startzeit).map_err(fehler)?;
            match runner_recover(&pid_pfad) {
                Ok(
                    RecoveryAktion::Beendet
                    | RecoveryAktion::CgroupVerschwunden
                    | RecoveryAktion::NichtsZuTun,
                ) => {
                    let _ = std::fs::remove_file(&pid_pfad);
                }
                Ok(andere) => {
                    return Err(fehler(format!("Lauf-cgroup nicht aufgeräumt ({andere})")));
                }
                Err(f) => return Err(fehler(f.to_string())),
            }
        }
        Err(kalnor_runner::PidDateiFehler::Io(f)) if f.kind() == std::io::ErrorKind::NotFound => {}
        Err(f) => return Err(fehler(format!("PID-Datei: {f}"))),
    }
    // Der erwartete cgroup-Pfad jedes bekannten Schritts (Ordner aus `cgroup-base`).
    if let Some(basis) = cgroup_basis_lesen(&daten.wurzel, kette) {
        nachweisbar = true;
        cgroups.push(basis.join(schritt.as_str()));
    }
    // Eine fehlende `.child` und eine fehlende PID-Datei sind nie ein Nachweis.
    if !nachweisbar {
        return Err(fehler(
            "kein Nachweis: weder .child noch PID-Datei noch cgroup-Basis der Kette lesbar"
                .to_owned(),
        ));
    }
    for cgroup in &cgroups {
        cgroup_bestaetigen(cgroup).map_err(fehler)?;
    }
    schrittlauf_abschliessen(daten.ledger.as_ref(), schritt);
    kind_datei_entfernen(&daten.wurzel, kette, schritt.as_str());
    Ok(())
}

/// Beendet die Pruefungen einer toten Kette (PID-Dateien unter `checks-pid/`).
fn pruefungen_beenden(daten: &Daten, kette: &str) -> Result<(), String> {
    let ordner = ketten_verzeichnis(&daten.wurzel, kette)?.join("checks-pid");
    let Ok(eintraege) = std::fs::read_dir(&ordner) else {
        return Ok(());
    };
    for eintrag in eintraege.flatten() {
        let pfad = eintrag.path();
        match runner_recover(&pfad) {
            Ok(
                RecoveryAktion::Beendet
                | RecoveryAktion::CgroupVerschwunden
                | RecoveryAktion::NichtsZuTun,
            ) => {
                let _ = std::fs::remove_file(&pfad);
            }
            Ok(andere) => {
                return Err(format!(
                    "Prüfung {}: nicht aufgeräumt ({andere})",
                    pfad.display()
                ));
            }
            Err(fehler) => return Err(format!("Prüfung {}: {fehler}", pfad.display())),
        }
    }
    Ok(())
}

/// Schritt-IDs einer Kette: aus ihren Ereignissen und den Freigabedateien.
fn schritt_ids(daten: &Daten, kette: &RunId) -> Vec<RunId> {
    let mut ids: Vec<RunId> = Vec::new();
    let mut nimm = |id: RunId| {
        if !ids.iter().any(|b| b.as_str() == id.as_str()) {
            ids.push(id);
        }
    };
    if let Ok(ereignisse) = daten.ledger.ereignisse(kette) {
        for e in &ereignisse {
            if let Payload::ChainStepStarted(s) = &e.payload
                && let Some(id) = s.step_run_id.as_deref().and_then(|t| RunId::parse(t).ok())
            {
                nimm(id);
            }
        }
    }
    if let Ok(ordner) = ketten_verzeichnis(&daten.wurzel, kette.as_str())
        && let Ok(eintraege) = std::fs::read_dir(ordner.join("steps"))
    {
        for eintrag in eintraege.flatten() {
            let name = eintrag.file_name().to_string_lossy().into_owned();
            if let Some((stamm, _)) = name.split_once('.')
                && let Ok(id) = RunId::parse(stamm)
            {
                nimm(id);
            }
        }
    }
    ids
}

/// Raeumt eine Kette mit totem Owner auf (siehe Moduldoku).
pub(crate) fn kette_aufraeumen(daten: &Daten, kette: &RunId) -> Meldung {
    let run = kette.as_str();
    let owner = match Owner::lesen(&daten.wurzel, run) {
        Ok(o) => o,
        Err(f) => return meldung(kette, false, format!("Owner-Datei: {f}")),
    };
    if let Some(owner) = &owner {
        match owner.lebt() {
            OwnerLeben::Lebt => return meldung(kette, true, "supervisor_lebt"),
            OwnerLeben::Unbekannt => {
                return meldung(kette, false, "Supervisor nicht feststellbar");
            }
            OwnerLeben::Tot => {}
        }
    }
    let zustand = daten.ledger.zustand(kette).ok();
    let in_ledger = zustand.is_some();
    // Ordner der Kette aus dem Ledger (run_started.cwd).
    let cwd = daten.ledger.ereignisse(kette).ok().and_then(|e| {
        e.iter().find_map(|x| match &x.payload {
            Payload::RunStarted(g) => match &g.cwd {
                Wert::Bekannt(c) => Some(std::path::PathBuf::from(c)),
                Wert::Unbekannt => None,
            },
            _ => None,
        })
    });
    let mut aufgeraeumt = true;
    let mut hinweise: Vec<String> = Vec::new();
    // 1. Schrittlaeufe.
    for schritt in schritt_ids(daten, kette) {
        if let Err(f) = schrittlauf_beenden(daten, run, &schritt) {
            aufgeraeumt = false;
            hinweise.push(f);
        }
    }
    // 2. Pruefungen.
    if let Err(f) = pruefungen_beenden(daten, run) {
        aufgeraeumt = false;
        hinweise.push(f);
    }
    // 3. Die Kette selbst: offen -> unknown (run_finished orphaned).
    let kettenzustand = kette_im_ledger_schliessen(
        daten,
        kette,
        zustand.as_ref(),
        owner.as_ref(),
        &mut aufgeraeumt,
        &mut hinweise,
    );
    // 4. Bestaetigen und die Reservierung freigeben. Die Reservierung wird ueber
    // `chains/locks/*.json` gefunden (sie kennt die Ketten-ID), nicht ueber das Ledger:
    // eine Kette, die vor `run_started` starb, hat nur diese Datei.
    let reservierungen = dateien_der_kette(&daten.wurzel, run);
    let sperre = match (&cwd, workcopy_id(daten, kette)) {
        (Some(c), Some(wc)) => sperre_frei(&daten.wurzel, &wc, c),
        _ => true,
    };
    let nachweis = AufraeumNachweis::bestaetigt(aufgeraeumt, aufgeraeumt, sperre);
    let frei = reservierungen_freigeben(
        daten,
        run,
        &reservierungen,
        nachweis.as_ref(),
        &mut aufgeraeumt,
        &mut hinweise,
    );
    if aufgeraeumt && nachweis.is_some() {
        // Reste der Pruefung (Build-Verzeichnisse) und der Freigaben entfernen.
        let _ = super::pruefung::build_reste_entfernen(run);
        for schritt in schritt_ids(daten, kette) {
            super::freigabe::freigabe_entfernen(&daten.wurzel, run, schritt.as_str());
        }
    }
    if !in_ledger && aufgeraeumt && nachweis.is_some() {
        // Kette ohne Ledger-Lauf (Absturz vor dem Start): nur Reste.
        let _ = std::fs::remove_dir_all(ketten_verzeichnis(&daten.wurzel, run).unwrap_or_default());
        return meldung(
            kette,
            true,
            format!("ohne Ledger-Lauf, Reste entfernt{frei}"),
        );
    }
    let ok = aufgeraeumt && nachweis.is_some();
    let mut text = format!("{kettenzustand}{frei}");
    if !hinweise.is_empty() {
        text.push_str(&format!("; {}", hinweise.join("; ")));
    }
    meldung(kette, ok, text)
}

fn kette_im_ledger_schliessen(
    daten: &Daten,
    kette: &RunId,
    zustand: Option<&kalnor_ledger::LaufZustand>,
    owner: Option<&Owner>,
    aufgeraeumt: &mut bool,
    hinweise: &mut Vec<String>,
) -> String {
    let Some(z) = zustand else {
        return String::from("unbekannt");
    };
    if ist_terminal_zustand(&z.zustand) || z.zustand == "unknown" {
        return z.zustand.clone();
    }
    let toter_owner = match owner {
        Some(o) => Some(konfig::lease_owner_fuer(o.pid, o.startzeit)),
        None => z.lease.as_ref().map(|l| l.owner.clone()),
    };
    let Ok(me) = konfig::lease_owner() else {
        *aufgeraeumt = false;
        hinweise.push("Lease-Owner nicht ermittelbar".to_owned());
        return String::from("unbekannt");
    };
    match Ablaeufe::neu(daten.ledger.as_ref()).recover(
        kette,
        &me,
        LEASE_MS,
        "cli",
        &konfig::jetzt_ts(),
        toter_owner.as_deref(),
    ) {
        Ok(RecoveryErgebnis::Wiederhergestellt) => "unknown (orphaned)".to_owned(),
        Ok(RecoveryErgebnis::QueuedAbgebrochen) => "cancelled".to_owned(),
        Ok(RecoveryErgebnis::Unveraendert) => "unveraendert".to_owned(),
        Err(f) => {
            *aufgeraeumt = false;
            hinweise.push(format!("Kette nicht auf orphaned gesetzt: {f}"));
            String::from("unbekannt")
        }
    }
}

fn reservierungen_freigeben(
    daten: &Daten,
    run: &str,
    reservierungen: &[std::path::PathBuf],
    nachweis: Option<&AufraeumNachweis>,
    aufgeraeumt: &mut bool,
    hinweise: &mut Vec<String>,
) -> String {
    let mut frei = String::new();
    match nachweis {
        Some(nachweis) => {
            for datei in reservierungen {
                match freigeben_datei(&daten.wurzel, datei, run, nachweis) {
                    Ok(()) => frei = "; Reservierung freigegeben".to_owned(),
                    Err(ReservierungFehler::Nicht(_)) => {}
                    Err(f) => {
                        *aufgeraeumt = false;
                        hinweise.push(format!("Reservierung nicht freigegeben: {f}"));
                    }
                }
            }
        }
        None if !reservierungen.is_empty() => {
            hinweise.push("Die Reservierung bleibt: Aufräumen nicht bestätigt".to_owned());
        }
        None => {}
    }
    frei
}

fn workcopy_id(daten: &Daten, kette: &RunId) -> Option<String> {
    daten
        .ledger
        .ereignisse(kette)
        .ok()?
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(g) => g.workcopy_id.clone(),
            _ => None,
        })
}

/// Raeumt alle Ketten mit totem Owner auf (oder nur `filter`). Ketten, die nichts zu
/// tun haben (beendet, keine Reservierung), erscheinen nicht.
pub(crate) fn ketten_aufraeumen(daten: &Daten, filter: Option<&RunId>) -> Vec<Meldung> {
    let mut ausgabe = Vec::new();
    let Ok(eintraege) = std::fs::read_dir(daten.wurzel.join(KETTEN_ORDNER)) else {
        return ausgabe;
    };
    let mut ids: Vec<RunId> = eintraege
        .flatten()
        .filter_map(|e| RunId::parse(&e.file_name().to_string_lossy()).ok())
        .collect();
    ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    for id in ids {
        if filter.is_some_and(|f| f.as_str() != id.as_str()) {
            continue;
        }
        if !hat_arbeit(daten, &id) {
            continue;
        }
        ausgabe.push(kette_aufraeumen(daten, &id));
    }
    ausgabe
}

/// Gibt es an dieser Kette etwas aufzuraeumen? Ja, wenn der Lauf noch offen ist
/// (nicht terminal, nicht `unknown`), eine Reservierung auf sie zeigt oder Reste
/// (PID-Dateien, Kind-Dateien, Freigaben) liegen.
fn hat_arbeit(daten: &Daten, kette: &RunId) -> bool {
    let run = kette.as_str();
    let Ok(ordner) = ketten_verzeichnis(&daten.wurzel, run) else {
        return false;
    };
    match daten.ledger.zustand(kette) {
        Ok(z) if !ist_terminal_zustand(&z.zustand) && z.zustand != "unknown" => return true,
        Err(_) => return true,
        Ok(_) => {}
    }
    let hat_dateien = |unter: &str, endung: Option<&str>| {
        std::fs::read_dir(ordner.join(unter)).is_ok_and(|d| {
            d.flatten().any(|e| match endung {
                Some(end) => e.file_name().to_string_lossy().ends_with(end),
                None => true,
            })
        })
    };
    if hat_dateien("checks-pid", None)
        || hat_dateien("steps", Some(".child"))
        || hat_dateien("steps", Some(".grant"))
        || hat_dateien("steps", Some(".claimed"))
    {
        return true;
    }
    !dateien_der_kette(&daten.wurzel, run).is_empty()
}
