//! Ein Schrittlauf der Kette als `kalnor run`-Kindprozess (Spec "Begriffe",
//! "Schrittberechtigung", "Budget und Grenzen"): Freigabe ausstellen, Kind mit
//! der Nonce auf stdin starten, warten (Abbruch, Kettenzeit, Budget beobachten),
//! beenden und Aufraeumen nachweisen.
//!
//! Der Supervisor schreibt hier keine Ketten-Ereignisse; das macht der Aufrufer
//! (so liegt `chain_step_started` nach dem Ausstellen und vor dem Start des Kindes).

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::projektion::{BillingEingaben, BillingModus, projiziere_billing};
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_lifecycle::Ablaeufe;
use kalnor_protocol::ereignis::{Ereignis, LaufEndStatus};
use kalnor_protocol::{Payload, RunId, Wert};
use kalnor_runner::typen::CGROUP_WURZEL_STANDARD;
use kalnor_runner::{Abbruch, LaufCgroup, PidDatei, ProzessStat};
use kalnor_workcopy::Arbeitskopie;
use rustix::process::{Pid, Signal, kill_process};

use super::dateien::{atomar_schreiben, ketten_verzeichnis};
use super::freigabe::{
    AusgestellteFreigabe, FreigabeInhalt, freigabe_ausstellen, freigabe_entfernen,
};
use super::rollen::Rolle;
use crate::befehle::letzter_assistent_text;
use crate::bericht::billing_modus;

/// So lange darf ein Kind nach SIGTERM selbst aufraeumen, bevor hart beendet wird.
const GNADENFRIST: Duration = Duration::from_secs(10);
/// So oft werden die Kosten des laufenden Schritts aus dem Ledger gelesen.
const KOSTEN_INTERVALL: Duration = Duration::from_millis(1500);
/// Frist, bis eine Lauf-cgroup nach `cgroup.kill` leer sein muss.
const CGROUP_FRIST: Duration = Duration::from_secs(10);
/// Hoechstlaenge der Fehlerausgabe eines Kindes in einer Meldung.
const FEHLER_AUSGABE_MAX: usize = 600;

/// Kosten eines oder mehrerer Laeufe in Mikro-USD: echtes Geld (`bekannt`,
/// `unbekannt`) und der API-Gegenwert (`equiv`, `equiv_unbekannt`; Router-Spec,
/// Entscheidung 1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Kosten {
    /// Bekannte Kosten in echtem Geld.
    pub bekannt: u64,
    /// Mindestens ein API-Request mit unbekanntem Preis.
    pub unbekannt: bool,
    /// Bekannter API-Gegenwert (Abo-Laeufe zum Listenpreis, lokal 0).
    pub equiv: u64,
    /// Mindestens ein Request mit unbekanntem Listenpreis (auch bei Abo-Laeufen).
    pub equiv_unbekannt: bool,
}

impl Kosten {
    /// Summe zweier Kosten (saettigend).
    #[must_use]
    pub fn plus(self, andere: Kosten) -> Kosten {
        Kosten {
            bekannt: self.bekannt.saturating_add(andere.bekannt),
            unbekannt: self.unbekannt || andere.unbekannt,
            equiv: self.equiv.saturating_add(andere.equiv),
            equiv_unbekannt: self.equiv_unbekannt || andere.equiv_unbekannt,
        }
    }
}

/// Kosten eines Laufs aus seinen Ereignissen. Abo-Laeufe (claude, codex) und
/// lokale Laeufe kosten 0 USD (Spec); fuer API-Laeufe zaehlt der Listenpreis aus
/// der Preistabelle, ein Request ohne Preis macht die Kosten unbekannt. Der
/// Gegenwert zaehlt den Listenpreis auch fuer Abo-Laeufe (`projiziere_billing`),
/// lokale Laeufe kosten 0.
#[must_use]
pub fn laufkosten(ereignisse: &[Ereignis], preise: &PreisTabelle) -> Kosten {
    let modus = billing_modus(ereignisse);
    if modus == BillingModus::Local {
        return Kosten::default();
    }
    let mut summe = Kosten::default();
    for billing in projiziere_billing(ereignisse, modus, preise, &BillingEingaben::default()) {
        match billing.cost_computed_micro_usd {
            Wert::Bekannt(betrag) => summe.equiv = summe.equiv.saturating_add(betrag),
            Wert::Unbekannt => summe.equiv_unbekannt = true,
        }
    }
    if modus != BillingModus::SubscriptionSeat {
        summe.bekannt = summe.equiv;
        summe.unbekannt = summe.equiv_unbekannt;
    }
    summe
}

/// Was der Aufrufer ueber einen Schritt wissen muss.
#[derive(Debug, Clone)]
pub struct Schritt {
    /// Lauf-ID des Schrittlaufs.
    pub step_run_id: RunId,
    /// Hash der Freigabe (ohne Nonce).
    pub grant_sha256: String,
}

/// Ausgestellte, noch nicht gestartete Freigabe.
pub struct Vorbereitet {
    /// Kennzeichen fuer die Ereignisse.
    pub schritt: Schritt,
    freigabe: AusgestellteFreigabe,
    rolle: Rolle,
    access: String,
}

/// Feste Parameter aller Schritte einer Kette.
pub struct Umgebung<'a> {
    /// Datenordner.
    pub daten: &'a Path,
    /// Ledger.
    pub ledger: &'a SqliteLedger,
    /// Das eigene kalnor-Binary (die Kinder sind `kalnor run`).
    pub programm: &'a Path,
    /// Lauf-ID der Kette.
    pub kette: &'a str,
    /// Kanonischer Arbeitsordner.
    pub cwd: &'a Path,
    /// Arbeitskopie-ID der Kette.
    pub workcopy_id: &'a str,
    /// Vertraulichkeitsklasse.
    pub klasse: &'a str,
    /// Lease-Epoche der Kette.
    pub lease_epoch: u64,
    /// Abbruch der Kette.
    pub abbruch: &'a Abbruch,
    /// Preistabelle fuer die Kostenbeobachtung.
    pub preise: &'a PreisTabelle,
}

/// Grenzen waehrend eines Schritts.
#[derive(Debug, Clone, Copy)]
pub struct Grenzen {
    /// Ende der Kettenzeit.
    pub frist: Instant,
    /// Budget in Mikro-USD, falls gesetzt.
    pub budget: Option<u64>,
    /// Budget auf den API-Gegenwert in Mikro-USD, falls gesetzt (nur `--route auto`).
    pub budget_equiv: Option<u64>,
    /// Kosten der bereits beendeten Schritte.
    pub vorher: Kosten,
}

/// Wie das Warten endete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ende {
    /// Das Kind hat sich selbst beendet.
    Beendet,
    /// Abbruch durch den Bediener (Abbruchmarke oder Signal).
    Abbruch,
    /// Kettenzeit erschoepft.
    KettenZeit,
    /// Budget ueberschritten.
    Budget,
    /// Unbekannte Kosten bei gesetztem Budget.
    UnbekannteKosten,
}

/// Ein laufendes Kind.
pub struct Laeuft {
    kind: Child,
    step_run_id: RunId,
    fehler_datei: PathBuf,
    /// Erwarteter Pfad der Lauf-cgroup des Schritts (Nachweis ohne PID-Datei).
    cgroup: Option<PathBuf>,
}

impl Laeuft {
    /// PID des Kindes (fuer Tests und Anzeige).
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.kind.id()
    }
}

/// Stellt die Freigabe fuer einen Schritt aus.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn keine neue `RunId` erzeugt werden kann oder [`freigabe_ausstellen`] fehlschlaegt.
pub fn vorbereiten(
    umgebung: &Umgebung<'_>,
    rolle_name: &str,
    rolle: &Rolle,
    access: &str,
    budget_rest_micro_usd: Option<u64>,
) -> Result<Vorbereitet, String> {
    let step_run_id = RunId::neu().map_err(|f| f.to_string())?;
    let inhalt = FreigabeInhalt {
        chain_run_id: umgebung.kette.to_owned(),
        step_run_id: step_run_id.as_str().to_owned(),
        role: rolle_name.to_owned(),
        workcopy_id: umgebung.workcopy_id.to_owned(),
        basis: umgebung.cwd.to_string_lossy().into_owned(),
        access: access.to_owned(),
        class: umgebung.klasse.to_owned(),
        backend: rolle.backend.name().to_owned(),
        model: rolle.modell.clone(),
        effort: rolle.effort.clone(),
        lease_epoch: umgebung.lease_epoch,
        budget_rest_micro_usd,
    };
    let freigabe = freigabe_ausstellen(umgebung.daten, inhalt).map_err(|f| f.to_string())?;
    Ok(Vorbereitet {
        schritt: Schritt {
            step_run_id,
            grant_sha256: freigabe.grant_sha256.clone(),
        },
        freigabe,
        rolle: rolle.clone(),
        access: access.to_owned(),
    })
}

fn ausgabe_datei(pfad: &Path) -> Result<std::fs::File, String> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(pfad)
        .map_err(|f| format!("Ausgabedatei {}: {f}", pfad.display()))
}

/// Fehler beim Start eines Schrittlaufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFehler {
    /// Meldung.
    pub text: String,
    /// Es ist nachweislich nichts zurueckgeblieben (kein Prozess, keine cgroup). Sonst
    /// bleibt die Reservierung bis `recover`.
    pub aufgeraeumt: bool,
}

fn sauber(text: impl Into<String>) -> StartFehler {
    StartFehler {
        text: text.into(),
        aufgeraeumt: true,
    }
}

/// Schreibt `<schritt>.child` atomar mit fsync (Schreibfehler sind Startfehler).
fn kind_schreiben(ordner: &Path, name: &str, inhalt: &str) -> Result<(), String> {
    atomar_schreiben(&ordner.join(format!("{name}.child")), inhalt.as_bytes())
        .map_err(|f| format!("Kind-Datei {name}.child nicht schreibbar: {f}"))
}

/// Startet das Kind. Der Prompt geht ueber stdin (nach der Nonce-Zeile); ein
/// eigener Faden schreibt ihn, damit ein haengendes Kind nie den Supervisor blockiert.
///
/// `<schritt>.child` entsteht **vor** dem Start (Status `starting`, erwarteter
/// cgroup-Pfad, atomar mit fsync) und wird nach dem Start um PID und Startzeit ergaenzt.
/// Jeder Schreibfehler bricht ab, ein bereits gestartetes Kind wird beendet.
///
/// # Errors
///
/// Gibt einen [`StartFehler`] zurueck, wenn Ausgabedatei, `.child`-Datei oder Kindprozess nicht gestartet/dokumentiert werden koennen.
pub fn starten(
    umgebung: &Umgebung<'_>,
    vorbereitet: Vorbereitet,
    prompt: String,
    timeout: Duration,
) -> Result<Laeuft, StartFehler> {
    let Vorbereitet {
        schritt,
        freigabe,
        rolle,
        access,
    } = vorbereitet;
    let ordner = ketten_verzeichnis(umgebung.daten, umgebung.kette)
        .map_err(sauber)?
        .join("steps");
    let name = schritt.step_run_id.as_str();
    let aus = ausgabe_datei(&ordner.join(format!("{name}.stdout"))).map_err(sauber)?;
    let fehler_datei = ordner.join(format!("{name}.stderr"));
    let fehler = ausgabe_datei(&fehler_datei).map_err(sauber)?;
    let cgroup =
        LaufCgroup::erwarteter_pfad(&schritt.step_run_id, Path::new(CGROUP_WURZEL_STANDARD))
            .map_err(|f| sauber(format!("Pfad der Lauf-cgroup nicht ermittelbar: {f}")))?;
    kind_schreiben(
        &ordner,
        name,
        &format!("starting {}\n", cgroup.to_string_lossy()),
    )
    .map_err(sauber)?;
    let AusgestellteFreigabe {
        kind_stdin,
        mut schreiber,
        ..
    } = freigabe;
    let mut befehl = Command::new(umgebung.programm);
    befehl
        .arg("run")
        .arg("--cwd")
        .arg(umgebung.cwd)
        .arg("--backend")
        .arg(rolle.backend.name());
    if let Some(modell) = &rolle.modell {
        befehl.arg("--model").arg(modell);
    }
    if let Some(effort) = &rolle.effort {
        befehl.arg("--effort").arg(effort);
    }
    befehl
        .arg("--class")
        .arg(umgebung.klasse)
        .arg("--access")
        .arg(&access)
        .arg("--skills")
        .arg("none")
        .arg("--step-grant-fd")
        .arg("0")
        .arg("--prompt-stdin")
        .arg("--timeout")
        .arg(timeout.as_secs().max(1).to_string())
        .env_remove("KALNOR_CHAIN_TEST_PAUSE")
        .env_remove("KALNOR_CHAIN_TEST_PAUSE_DIR")
        .process_group(0)
        .stdin(Stdio::from(kind_stdin))
        .stdout(Stdio::from(aus))
        .stderr(Stdio::from(fehler));
    let mut kind = match befehl.spawn() {
        Ok(k) => k,
        Err(f) => {
            kind_datei_entfernen(umgebung.daten, umgebung.kette, name);
            return Err(sauber(format!("Schrittlauf nicht startbar: {f}")));
        }
    };
    // PID und Startzeit ergaenzen; scheitert das, wird das Kind sofort beendet.
    let ergaenzt = ProzessStat::lesen(kind.id())
        .map_err(|f| format!("Prozessstatus des Kindes: {f}"))
        .and_then(|stat| {
            kind_schreiben(
                &ordner,
                name,
                &format!(
                    "{} {} {}\n",
                    kind.id(),
                    stat.startzeit,
                    cgroup.to_string_lossy()
                ),
            )
        });
    if let Err(text) = ergaenzt {
        let _ = kind.kill();
        let _ = kind.wait();
        let aufgeraeumt = cgroup_bestaetigen(&cgroup).is_ok();
        if aufgeraeumt {
            kind_datei_entfernen(umgebung.daten, umgebung.kette, name);
        }
        return Err(StartFehler { text, aufgeraeumt });
    }
    // Die Befehlsstruktur haelt das Leseende der Pipe; freigeben, sonst sieht das
    // Kind nie EOF, falls der Supervisor stirbt.
    drop(befehl);
    std::thread::spawn(move || {
        let _ = schreiber.write_all(prompt.as_bytes());
        let _ = schreiber.write_all(b"\n");
        // schreiber faellt: EOF nach dem Prompt.
    });
    Ok(Laeuft {
        kind,
        step_run_id: schritt.step_run_id,
        fehler_datei,
        cgroup: Some(cgroup),
    })
}

/// Wartet auf das Kind und beobachtet Abbruch, Kettenzeit und Budget. Endet das
/// Warten aus einem anderen Grund als dem Ende des Kindes, wird das Kind beendet
/// (SIGTERM, nach der Gnadenfrist `cgroup.kill`).
pub fn warten(umgebung: &Umgebung<'_>, laeuft: &mut Laeuft, grenzen: &Grenzen) -> Ende {
    let mut naechste_kosten = Instant::now() + KOSTEN_INTERVALL;
    let ende = loop {
        match laeuft.kind.try_wait() {
            Ok(Some(_)) => return Ende::Beendet,
            Ok(None) => {}
            Err(_) => break Ende::Beendet,
        }
        if umgebung.abbruch.ist_gesetzt() {
            break Ende::Abbruch;
        }
        let jetzt = Instant::now();
        if jetzt >= grenzen.frist {
            break Ende::KettenZeit;
        }
        if (grenzen.budget.is_some() || grenzen.budget_equiv.is_some()) && jetzt >= naechste_kosten
        {
            naechste_kosten = jetzt + KOSTEN_INTERVALL;
            if let Ok(ereignisse) = umgebung.ledger.ereignisse(&laeuft.step_run_id) {
                let gesamt = grenzen
                    .vorher
                    .plus(laufkosten(&ereignisse, umgebung.preise));
                if let Some(ende) = budget_ende(&gesamt, grenzen) {
                    break ende;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    beenden(umgebung, laeuft);
    ende
}

/// Budgetbeobachtung im Schritt (rein): unbekannte Kosten bei gesetztem Budget, dann
/// "groesser als das Budget"; je fuer echtes Geld und den Gegenwert.
fn budget_ende(gesamt: &Kosten, grenzen: &Grenzen) -> Option<Ende> {
    if (grenzen.budget.is_some() && gesamt.unbekannt)
        || (grenzen.budget_equiv.is_some() && gesamt.equiv_unbekannt)
    {
        return Some(Ende::UnbekannteKosten);
    }
    let ueber = |budget: Option<u64>, wert: u64| budget.is_some_and(|b| wert > b);
    if ueber(grenzen.budget, gesamt.bekannt) || ueber(grenzen.budget_equiv, gesamt.equiv) {
        return Some(Ende::Budget);
    }
    None
}

/// Beendet das Kind: SIGTERM, nach der Gnadenfrist `cgroup.kill` der Lauf-cgroup
/// und SIGKILL; wartet auf das Ende des Prozesses.
pub fn beenden(umgebung: &Umgebung<'_>, laeuft: &mut Laeuft) {
    if matches!(laeuft.kind.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Some(pid) = Pid::from_raw(laeuft.kind.id() as i32) {
        let _ = kill_process(pid, Signal::TERM);
    }
    let ende = Instant::now() + GNADENFRIST;
    while Instant::now() < ende {
        if matches!(laeuft.kind.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    cgroup_beenden(umgebung.daten, &laeuft.step_run_id);
    let _ = laeuft.kind.kill();
    let _ = laeuft.kind.wait();
}

/// `cgroup.kill` der Lauf-cgroup eines Schrittlaufs (aus seiner PID-Datei).
fn cgroup_beenden(daten: &Path, step_run_id: &RunId) {
    if let Ok(pid) = PidDatei::lesen(&daten.join("pid").join(step_run_id.as_str())) {
        let cgroup = LaufCgroup::aus_pfad(pid.cgroup_pfad);
        if cgroup.existiert() {
            let _ = cgroup.kill();
        }
    }
}

/// Ergebnis des Aufraeumens nach einem Schritt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aufgeraeumt {
    /// Die Lauf-cgroup des Schritts ist leer bzw. entfernt.
    pub cgroup_leer: bool,
    /// Fehlermeldung, falls etwas nicht bestaetigt werden konnte.
    pub hinweis: Option<String>,
}

/// Beendet eine Lauf-cgroup und bestaetigt, dass sie weg ist (Mitglieder per
/// `cgroup.kill`, dann `rmdir`). Eine cgroup, die es nicht (mehr) gibt, ist bestaetigt;
/// eine, die sich nicht entfernen laesst, ist ein Fehler.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die cgroup nicht vollstaendig entfernt werden konnte.
pub fn cgroup_bestaetigen(cgroup: &Path) -> Result<(), String> {
    let cgroup = LaufCgroup::aus_pfad(cgroup.to_path_buf());
    if !cgroup.existiert() {
        return Ok(());
    }
    let a = cgroup.aufraeumen(CGROUP_FRIST, true);
    if a.entfernt && !cgroup.existiert() {
        Ok(())
    } else {
        Err(format!(
            "Lauf-cgroup {} nicht entfernt ({} Überlebende{})",
            cgroup.pfad().display(),
            a.ueberlebende.len(),
            a.fehler.map(|f| format!(", {f}")).unwrap_or_default()
        ))
    }
}

/// Raeumt nach einem Schritt auf und bestaetigt es **positiv**: Kind beendet, die
/// Lauf-cgroup des Schritts nachweislich weg (der Pfad aus der PID-Datei und der
/// erwartete Pfad unter der cgroup des Supervisors; eine fehlende PID-Datei ist nie ein
/// Nachweis), Freigabedateien entfernt, ein nicht abgeschlossener Schrittlauf im Ledger
/// auf `orphaned` gesetzt. Gelingt der Nachweis nicht, bleiben PID-Datei und `.child`
/// stehen, damit `recover` sie findet.
pub fn aufraeumen(umgebung: &Umgebung<'_>, laeuft: &mut Laeuft) -> Aufgeraeumt {
    beenden(umgebung, laeuft);
    let _ = laeuft.kind.wait();
    let mut hinweise: Vec<String> = Vec::new();
    let pid_pfad = umgebung.daten.join("pid").join(laeuft.step_run_id.as_str());
    let mut pfade: Vec<PathBuf> = Vec::new();
    let mut pid_datei_da = false;
    match PidDatei::lesen(&pid_pfad) {
        Ok(pid) => {
            pid_datei_da = true;
            pfade.push(pid.cgroup_pfad);
        }
        Err(kalnor_runner::PidDateiFehler::Io(f)) if f.kind() == std::io::ErrorKind::NotFound => {}
        Err(f) => hinweise.push(format!("PID-Datei des Schritts nicht lesbar: {f}")),
    }
    match &laeuft.cgroup {
        Some(erwartet) => {
            if !pfade.contains(erwartet) {
                pfade.push(erwartet.clone());
            }
        }
        None => hinweise.push("Pfad der Lauf-cgroup nicht ermittelbar: kein Nachweis".to_owned()),
    }
    for pfad in &pfade {
        if let Err(f) = cgroup_bestaetigen(pfad) {
            hinweise.push(f);
        }
    }
    let cgroup_leer = hinweise.is_empty();
    if cgroup_leer {
        if pid_datei_da {
            let _ = std::fs::remove_file(&pid_pfad);
        }
        schrittlauf_abschliessen(umgebung.ledger, &laeuft.step_run_id);
    }
    freigabe_entfernen(umgebung.daten, umgebung.kette, laeuft.step_run_id.as_str());
    if cgroup_leer {
        kind_datei_entfernen(umgebung.daten, umgebung.kette, laeuft.step_run_id.as_str());
    }
    Aufgeraeumt {
        cgroup_leer,
        hinweis: (!hinweise.is_empty()).then(|| hinweise.join("; ")),
    }
}

/// Inhalt von `<schritt>.child`: erwartete Lauf-cgroup, nach dem Start auch PID und Startzeit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindInfo {
    /// PID; `None`, solange das Kind (noch) nicht gestartet war (`starting`).
    pub pid: Option<u32>,
    /// Startzeit; `None` wie `pid`.
    pub startzeit: Option<u64>,
    /// Erwarteter Pfad der Lauf-cgroup des Schritts.
    pub cgroup: Option<PathBuf>,
}

/// Liest `chains/<kette>/steps/<schritt>.child`.
#[must_use]
pub fn kind_lesen(daten: &Path, kette: &str, schritt: &str) -> Option<KindInfo> {
    let ordner = ketten_verzeichnis(daten, kette).ok()?.join("steps");
    let text = std::fs::read_to_string(ordner.join(format!("{schritt}.child"))).ok()?;
    let mut teile = text.split_whitespace();
    let erste = teile.next()?;
    if erste == "starting" {
        return Some(KindInfo {
            pid: None,
            startzeit: None,
            cgroup: teile.next().map(PathBuf::from),
        });
    }
    let pid = erste.parse().ok()?;
    let startzeit = teile.next()?.parse().ok()?;
    let cgroup = teile.next().map(PathBuf::from);
    Some(KindInfo {
        pid: Some(pid),
        startzeit: Some(startzeit),
        cgroup,
    })
}

/// Entfernt die `.child`-Datei eines Schritts.
pub fn kind_datei_entfernen(daten: &Path, kette: &str, schritt: &str) {
    if let Ok(ordner) = ketten_verzeichnis(daten, kette) {
        let _ = std::fs::remove_file(ordner.join("steps").join(format!("{schritt}.child")));
    }
}

/// Setzt einen nicht abgeschlossenen, nachweislich toten Schrittlauf per
/// Lebenszyklus-Recovery auf `unknown` (Ereignis `run_finished(orphaned)`).
pub fn schrittlauf_abschliessen(ledger: &SqliteLedger, run: &RunId) {
    let Ok(zustand) = ledger.zustand(run) else {
        return;
    };
    if super::super::befehle::ist_terminal_zustand(&zustand.zustand) || zustand.zustand == "unknown"
    {
        return;
    }
    // Ohne gehaltene Lease (abgelaufen) uebernimmt die Recovery sie regulaer.
    let alter_owner = zustand.lease.as_ref().map(|l| l.owner.clone());
    let Ok(owner) = crate::konfig::lease_owner() else {
        return;
    };
    let _ = Ablaeufe::neu(ledger).recover(
        run,
        &owner,
        60_000,
        "cli",
        &crate::konfig::jetzt_ts(),
        alter_owner.as_deref(),
    );
}

/// Kosten-Gate eines Provider-Schrittlaufs (siehe `FreigabeInhalt::budget_rest_micro_usd`):
/// vor jedem Request die bisher bekannten Kosten des Laufs gegen das Restbudget pruefen.
/// `Err` (Text beginnt mit `budget:` oder `unknown_cost:`), wenn das Restbudget erreicht ist
/// oder Kosten unbekannt sind. Ohne Preistabelle sind alle Kosten unbekannt.
pub fn kosten_gate(
    ledger: std::sync::Arc<SqliteLedger>,
    run: RunId,
    preise: Option<PreisTabelle>,
    rest_micro_usd: u64,
) -> kalnor_provider::KostenGate {
    std::sync::Arc::new(move || {
        let Some(preise) = &preise else {
            return Err("unknown_cost: Preistabelle nicht ladbar".to_owned());
        };
        let ereignisse = ledger
            .ereignisse(&run)
            .map_err(|f| format!("unknown_cost: Ledger nicht lesbar: {f}"))?;
        gate_entscheiden(laufkosten(&ereignisse, preise), rest_micro_usd)
    })
}

/// Entscheidung des Gates (rein): unbekannte Kosten oder erreichtes Restbudget verweigern.
///
/// # Errors
///
/// Gibt einen Fehlertext mit Praefix `unknown_cost:` bei unbekannten Kosten oder `budget:` bei erreichtem Restbudget zurueck.
pub fn gate_entscheiden(kosten: Kosten, rest_micro_usd: u64) -> Result<(), String> {
    if kosten.unbekannt {
        return Err(
            "unknown_cost: die Kosten des Laufs sind unbekannt, ein Budget ist gesetzt".to_owned(),
        );
    }
    if kosten.bekannt > 0 && kosten.bekannt >= rest_micro_usd {
        return Err(format!(
            "budget: das Restbudget ({rest_micro_usd} Mikro-USD) ist erreicht ({} Mikro-USD)",
            kosten.bekannt
        ));
    }
    Ok(())
}

/// Was ein beendeter Schrittlauf im Ledger hinterlassen hat.
#[derive(Debug, Clone)]
pub struct LaufErgebnis {
    /// Lebenszyklus-Zustand.
    pub zustand: String,
    /// Endstatus aus `run_finished`, falls vorhanden.
    pub status: Option<LaufEndStatus>,
    /// Detail aus `run_finished`, falls vorhanden.
    pub detail: Option<String>,
    /// Strukturierte Fehlerursache aus `run_finished` (contract 0.20.0), falls vorhanden.
    pub failure: Option<kalnor_protocol::LaufFehler>,
    /// Letzte Assistentenausgabe.
    pub text: Option<String>,
    /// Kosten des Laufs.
    pub kosten: Kosten,
}

/// Liest das Ergebnis eines Schrittlaufs aus dem Ledger.
#[must_use]
pub fn ergebnis_lesen(ledger: &SqliteLedger, run: &RunId, preise: &PreisTabelle) -> LaufErgebnis {
    // Ein Lesefehler ist kein leerer Lauf: er wird als Detail gemeldet.
    let (ereignisse, lesefehler) = match ledger.ereignisse(run) {
        Ok(e) => (e, None),
        Err(f) => (Vec::new(), Some(format!("Ledger nicht lesbar: {f}"))),
    };
    let status = ereignisse.iter().rev().find_map(|e| match &e.payload {
        Payload::RunFinished(b) => Some(b.status),
        _ => None,
    });
    let detail = ereignisse.iter().rev().find_map(|e| match &e.payload {
        Payload::RunFinished(b) => b.detail.bekannt().cloned(),
        _ => None,
    });
    let failure = ereignisse.iter().rev().find_map(|e| match &e.payload {
        Payload::RunFinished(b) => b.failure.clone(),
        _ => None,
    });
    let mut text = letzter_assistent_text(&ereignisse);
    let mut detail = lesefehler.or(detail);
    // Text, der gewaehrleistet roh sein muss (Plan, Review: wird geparst und an
    // Modelle weitergereicht), darf keine Schwaerzungsmarke tragen: dann fehlt die
    // Roh-Kopie, und er wird nicht benutzt.
    if text.as_deref().is_some_and(|t| t.contains("[geschwärzt:")) {
        text = None;
        detail = Some(
            "Schritttext enthält eine Schwärzungsmarke (Roh-Kopie fehlt oder passt nicht); \
             er wird nicht verwendet"
                .to_owned(),
        );
    }
    LaufErgebnis {
        detail,
        failure,
        zustand: ledger
            .zustand(run)
            .map_or_else(|_| "unknown".to_owned(), |z| z.zustand),
        status,
        text,
        kosten: laufkosten(&ereignisse, preise),
    }
}

/// Ende der Fehlerausgabe des Kindes fuer Meldungen (leer, wenn es nichts gab).
#[must_use]
pub fn fehlerausgabe(laeuft: &Laeuft) -> String {
    let text = std::fs::read_to_string(&laeuft.fehler_datei).unwrap_or_default();
    let ende: Vec<&str> = text.lines().rev().take(6).collect();
    let mut zeilen: Vec<&str> = ende.into_iter().rev().collect();
    zeilen.retain(|z| !z.trim().is_empty());
    super::prompts::kuerzen_ende(&zeilen.join(" | "), FEHLER_AUSGABE_MAX)
}

/// Kategorie eines gescheiterten llama-Autostarts aus der Fehlerausgabe des Kindes (Marke
/// `llama::lauf::KATEGORIE_MARKE`); der Volltext bleibt in der stderr-Datei des Schritts.
/// Gibt es eine Markenzeile, kommt nie rohes stderr zurueck (`unknown` bei ungueltigem Wert).
#[must_use]
pub fn llama_kategorie(laeuft: &Laeuft) -> Option<&'static str> {
    let text = std::fs::read_to_string(&laeuft.fehler_datei).unwrap_or_default();
    kategorie_aus_text(&text)
}

/// Nur die ERSTE Markenzeile zaehlt: kalnor schreibt sie vor jedem Fehlertext und Log-Ende;
/// spaetere (gespoofte) Zeilen werden ignoriert. Der Wert muss ein bekannter Kategoriename sein.
fn kategorie_aus_text(text: &str) -> Option<&'static str> {
    text.lines()
        .find_map(|z| z.strip_prefix(crate::llama::lauf::KATEGORIE_MARKE))
        .map(|wert| {
            crate::llama::Kategorie::aus_name(wert.trim())
                .unwrap_or(crate::llama::Kategorie::Unbekannt)
                .name()
        })
}

/// Ist die Arbeitskopie nicht mehr gesperrt (kein Schrittlauf, keine Pruefung haelt sie)?
/// Eine fehlende Arbeitskopie gilt als frei.
#[must_use]
pub fn sperre_frei(daten: &Path, workcopy_id: &str, cwd: &Path) -> bool {
    match Arbeitskopie::oeffnen(daten, workcopy_id, cwd) {
        Ok(ak) => ak.sperren().is_ok(),
        Err(kalnor_workcopy::ArbeitskopieFehler::Fehlt(_)) => true,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_mit_schwaerzungsmarke_wird_nicht_verwendet() {
        use kalnor_ledger::EventStore;
        use kalnor_protocol::ereignis::AssistentText;
        use kalnor_protocol::{NeuesEreignis, Payload};
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        let run = RunId::parse("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        let plan = "{\"check\":\"DB_PASSWORD=testpass123 pytest\"}";
        ledger
            .anhaengen(
                &run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-08T10:00:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::AssistantText(AssistentText {
                        text: plan.to_owned(),
                        partial: None,
                    }),
                },
            )
            .unwrap();
        // Roh-Kopie geht verloren: der geschwaerzte Text darf nicht weitergereicht werden.
        std::fs::remove_dir_all(temp.path().join("roh-text")).unwrap();
        let preise = PreisTabelle::eingebettet().unwrap();
        let ergebnis = ergebnis_lesen(&ledger, &run, preise);
        assert_eq!(ergebnis.text, None);
        assert!(ergebnis.detail.unwrap().contains("Schwärzungsmarke"));
    }

    #[test]
    fn schritttext_kommt_roh_beim_leser_an_und_gefiltert_im_ledger() {
        use kalnor_ledger::EventStore;
        use kalnor_protocol::ereignis::AssistentText;
        use kalnor_protocol::{NeuesEreignis, Payload};
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        let run = RunId::parse("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let plan = "{\"check\":\"DB_PASSWORD=testpass123 pytest\",\"k\":\"-----BEGIN RSA PRIVATE KEY-----\\nAAAA\"}";
        ledger
            .anhaengen(
                &run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-08T10:00:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::AssistantText(AssistentText {
                        text: plan.to_owned(),
                        partial: None,
                    }),
                },
            )
            .unwrap();
        let preise = PreisTabelle::eingebettet().unwrap();
        let ergebnis = ergebnis_lesen(&ledger, &run, preise);
        // Der Leser (Plan-Pruefung, Review) bekommt den Rohtext.
        assert_eq!(ergebnis.text.as_deref(), Some(plan));
        // Die Ablage ist geschwaerzt.
        let db = serde_json::to_string(&ledger.ereignisse_gefiltert(&run).unwrap()).unwrap();
        assert!(
            !db.contains("testpass123") && !db.contains("PRIVATE KEY"),
            "{db}"
        );
        let datei = std::fs::read(temp.path().join("ledger.sqlite")).unwrap();
        assert!(!datei.windows(11).any(|w| w == b"testpass123"));
    }

    #[test]
    fn llama_kategorie_kommt_nur_aus_der_ersten_marke() {
        let echt = "local: Modell /home/u/Kunde Geheim.gguf fehlt\nkalnor-llama-kategorie: model_unreadable\nerror: x";
        assert_eq!(kategorie_aus_text(echt), Some("model_unreadable"));
        // Gespoofte Zeile hinter der echten zaehlt nicht.
        let gespooft =
            format!("{echt}\nkalnor-llama-kategorie: /privat\nkalnor-llama-kategorie: timeout");
        assert_eq!(kategorie_aus_text(&gespooft), Some("model_unreadable"));
        // Ungueltiger Name: `unbekannt`, nie der Rohtext.
        assert_eq!(
            kategorie_aus_text("kalnor-llama-kategorie: /home/u/geheim"),
            Some("unknown")
        );
        assert_eq!(kategorie_aus_text("nur Text"), None);
        // Autostart im Lauf: Lauf-ID und Fortschritt stehen vor der Marke, der Volltext danach.
        let im_lauf = "run: run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nlocal: verwalteter Server x ist gestoppt, \
                       wird gestartet (Modell laden, bis zu 180 s)\nkalnor-llama-kategorie: timeout\n\
                       local: Start von x fehlgeschlagen\nstatus: failed";
        assert_eq!(kategorie_aus_text(im_lauf), Some("timeout"));
    }

    #[test]
    fn gate_verweigert_bei_erreichtem_restbudget_und_unbekannten_kosten() {
        let k = |bekannt, unbekannt| Kosten {
            bekannt,
            unbekannt,
            ..Kosten::default()
        };
        assert!(gate_entscheiden(k(0, false), 100).is_ok());
        assert!(gate_entscheiden(k(99, false), 100).is_ok());
        assert!(
            gate_entscheiden(k(100, false), 100)
                .unwrap_err()
                .starts_with("budget:")
        );
        assert!(
            gate_entscheiden(k(1, false), 0)
                .unwrap_err()
                .starts_with("budget:")
        );
        // Budget 0 und kostenlos: kein Stopp.
        assert!(gate_entscheiden(k(0, false), 0).is_ok());
        assert!(
            gate_entscheiden(k(0, true), 100)
                .unwrap_err()
                .starts_with("unknown_cost:")
        );
    }

    #[test]
    fn budget_im_schritt_beobachtet_echtes_geld_und_gegenwert() {
        let grenzen = |budget, budget_equiv| Grenzen {
            frist: Instant::now(),
            budget,
            budget_equiv,
            vorher: Kosten::default(),
        };
        let k = |bekannt, equiv| Kosten {
            bekannt,
            equiv,
            ..Kosten::default()
        };
        // Genau auf dem Budget ist kein Stopp, darueber schon.
        assert_eq!(budget_ende(&k(100, 0), &grenzen(Some(100), None)), None);
        assert_eq!(
            budget_ende(&k(101, 0), &grenzen(Some(100), None)),
            Some(Ende::Budget)
        );
        // Der Gegenwert zaehlt nur mit eigenem Budget.
        assert_eq!(budget_ende(&k(0, 500), &grenzen(Some(100), None)), None);
        assert_eq!(
            budget_ende(&k(0, 500), &grenzen(None, Some(400))),
            Some(Ende::Budget)
        );
        let unbekannt = Kosten {
            equiv_unbekannt: true,
            ..Kosten::default()
        };
        assert_eq!(budget_ende(&unbekannt, &grenzen(Some(100), None)), None);
        assert_eq!(
            budget_ende(&unbekannt, &grenzen(None, Some(100))),
            Some(Ende::UnbekannteKosten)
        );
    }

    #[test]
    fn kosten_summe_ist_saettigend_und_merkt_unbekanntes() {
        let a = Kosten {
            bekannt: u64::MAX,
            unbekannt: false,
            equiv: u64::MAX,
            equiv_unbekannt: false,
        };
        let b = Kosten {
            bekannt: 5,
            unbekannt: true,
            equiv: 7,
            equiv_unbekannt: true,
        };
        let s = a.plus(b);
        assert_eq!(s.bekannt, u64::MAX);
        assert!(s.unbekannt);
        assert_eq!(s.equiv, u64::MAX);
        assert!(s.equiv_unbekannt);
        assert_eq!(Kosten::default().plus(Kosten::default()), Kosten::default());
    }
}
