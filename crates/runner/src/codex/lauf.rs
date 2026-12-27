//! Lauf-Funktion: verbindet Profil, Policy, Supervisor, Mapper und Ledger.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kalnor_ledger::{LaufErgebnis, LaufSpeicher};
use kalnor_protocol::ereignis::LaufBeendet;
use kalnor_protocol::{RunId, Wert};
use serde_json::Value;

use crate::codex::policy::{
    codex_env_erlaubt, codex_env_explizit, codex_kind_env, pruefe_codex_policy,
};
use crate::codex::profil::codex_args;
use crate::codex::{CodexBasis, CodexFehler, CodexMapper, CodexProfil};
use crate::gemeinsam::{KernSpez, MAX_ZUSAMMENBAU_STANDARD, lauf_kern};
use crate::huelle::Huelle;
use crate::typen::{Abbruch, Abschlussergebnis, CGROUP_WURZEL_STANDARD, MAX_ZEILENLAENGE_STANDARD};

/// Huelle um den Codex-Aufruf (gemeinsamer Typ mit claude).
pub type CodexHuelle = Huelle;

/// Spezifikation eines Codex-Laufs.
#[derive(Debug, Clone)]
pub struct CodexLaufSpez {
    /// Eindeutige Kennung dieses Laufs.
    pub run_id: RunId,
    /// Lease-Eigentuemer im Ledger.
    pub owner: String,
    /// Lease-Dauer in Millisekunden.
    pub lease_ms: u64,
    /// Akteurskennung fuer Ereignisse im Ledger.
    pub actor_id: String,
    /// Aufgabentext fuer `codex`.
    pub prompt: String,
    /// Profil mit Modell, Sandbox-Modus und Optionen.
    pub profil: CodexProfil,
    /// Das Codex-Programm; ohne Huelle wird es direkt gestartet.
    pub programm: PathBuf,
    /// Optionale Huelle (Lese-Sandbox).
    pub huelle: Option<CodexHuelle>,
    /// Bei einer Wiederaufnahme: Usage-Rohobjekt (kumulativ) des letzten
    /// bekannten Zuges der Sitzung. Fehlt es, sind die Deltas `unknown`.
    pub usage_basis: Option<Value>,
    /// Pfad zum Supervisor-Trampolin.
    pub trampolin: PathBuf,
    /// Wurzelverzeichnis der cgroup v2 fuer diesen Lauf.
    pub cgroup_wurzel: PathBuf,
    /// Absolutes Arbeitsverzeichnis; wird auch als `-C` uebergeben.
    pub arbeitsverzeichnis: PathBuf,
    /// Optionale Gesamtlaufzeitbegrenzung.
    pub timeout: Option<Duration>,
    /// Optionale PID-Datei fuer Recovery und Signalsteuerung.
    pub pid_datei: Option<PathBuf>,
    /// Optionales Verzeichnis fuer den Rohstrom-Mitschnitt.
    pub rohstrom_verzeichnis: Option<PathBuf>,
    /// Frist fuer den cgroup-Beitritt des Kindprozesses.
    pub beitritt_frist: Duration,
    /// Wartezeit nach `SIGTERM` vor `SIGKILL`.
    pub term_frist: Duration,
    /// Wartezeit nach `SIGKILL` bis zum Abbruch.
    pub kill_frist: Duration,
    /// Nachlauffrist zum Leeren von stdout/stderr nach Prozessende.
    pub ausgabe_nachlauf_frist: Duration,
    /// Maximale Laenge eines einzelnen gelesenen Zeilenstuecks in Bytes.
    pub max_zeilenlaenge: usize,
    /// Obergrenze fuer die wieder zusammengesetzte Ausgabezeile je Kanal.
    pub max_zusammenbau: usize,
    /// Freigabe-Ereignisse des MCP-Brokers.
    pub freigaben: Option<crate::gateway::FreigabeEmpfaenger>,
    /// Arbeitskopie-ID eines Kettenschritts (`wc_...`); erscheint in `run_started`.
    pub workcopy_id: Option<String>,
    /// Pfade zu Eingabebildern, die per `-i <pfad>` an Codex uebergeben werden.
    pub bild_pfade: Vec<PathBuf>,
    /// Optionale Loopback-HTTP-Egress-Proxy-URL (`http://127.0.0.1:<port>`).
    pub egress_proxy_url: Option<String>,
}

impl CodexLaufSpez {
    /// Baut eine Spezifikation mit sicheren Standardwerten.
    pub fn neu(
        run_id: RunId,
        programm: PathBuf,
        trampolin: PathBuf,
        prompt: String,
        profil: CodexProfil,
    ) -> CodexLaufSpez {
        CodexLaufSpez {
            run_id,
            owner: "codex-runner".to_owned(),
            lease_ms: 60_000,
            actor_id: "codex-runner".to_owned(),
            prompt,
            profil,
            programm,
            huelle: None,
            usage_basis: None,
            trampolin,
            cgroup_wurzel: PathBuf::from(CGROUP_WURZEL_STANDARD),
            arbeitsverzeichnis: PathBuf::from("/"),
            timeout: None,
            pid_datei: None,
            rohstrom_verzeichnis: None,
            beitritt_frist: Duration::from_secs(5),
            term_frist: Duration::from_secs(5),
            kill_frist: Duration::from_secs(5),
            ausgabe_nachlauf_frist: Duration::from_secs(2),
            max_zeilenlaenge: MAX_ZEILENLAENGE_STANDARD,
            max_zusammenbau: MAX_ZUSAMMENBAU_STANDARD,
            freigaben: None,
            workcopy_id: None,
            bild_pfade: Vec::new(),
            egress_proxy_url: None,
        }
    }
}

/// Ergebnis eines abgeschlossenen Codex-Laufs.
#[derive(Debug, Clone)]
pub struct CodexLaufErgebnis {
    /// Prozess-Abschlussergebnis des Supervisors.
    pub abschluss: Abschlussergebnis,
    /// Abgebildetes `run_finished`-Ereignis fuer das Ledger.
    pub beendet: LaufBeendet,
    /// Persistiertes Abschlussergebnis aus dem Ledger.
    pub lauf_ergebnis: LaufErgebnis,
}

/// Fuehrt einen Codex-Lauf aus: Policy pruefen, Lauf anlegen, Supervisor
/// starten, Ereignisse anhaengen und atomar abschliessen.
///
/// # Errors
///
/// Liefert `CodexFehler`, wenn die Argumente ungueltig sind, die Abo-Policy
/// verletzt wird (`CodexFehler::AboPolicy`), die Huelle nicht zum Aufruf passt
/// (`CodexFehler::HuelleUnpassend`) oder Supervisor, Mapper bzw. Ledger
/// fehlschlagen.
pub fn codex_lauf<L: LaufSpeicher + Sync + Send + 'static + ?Sized>(
    lauf: &Arc<L>,
    spez: &CodexLaufSpez,
    abbruch: &Abbruch,
) -> Result<CodexLaufErgebnis, CodexFehler> {
    let mut profil = spez.profil.clone();
    if profil.bild_pfade.is_empty() && !spez.bild_pfade.is_empty() {
        profil.bild_pfade = spez.bild_pfade.clone();
    }
    let codex_argumente = codex_args(&profil, &spez.prompt, &spez.arbeitsverzeichnis)?;
    let mut umgebung = codex_kind_env();
    let mut explizit = codex_env_explizit();
    crate::gemeinsam::setze_egress_proxy_env(&mut explizit, spez.egress_proxy_url.as_deref());
    for (k, v) in &explizit {
        umgebung.insert(k.clone(), v.clone());
    }
    let verstoesse = pruefe_codex_policy(&codex_argumente, &umgebung);
    if !verstoesse.is_empty() {
        return Err(CodexFehler::AboPolicy(verstoesse.join(", ")));
    }

    let (programm, argumente) = match &spez.huelle {
        None => (spez.programm.clone(), codex_argumente.clone()),
        Some(huelle) => {
            if !huelle.traegt(&spez.programm, &codex_argumente) {
                return Err(CodexFehler::HuelleUnpassend);
            }
            (huelle.programm.clone(), huelle.argumente.clone())
        }
    };

    let basis = if spez.profil.resume_id().is_none() {
        CodexBasis::Null
    } else {
        match &spez.usage_basis {
            Some(stand) => CodexBasis::Stand(stand.clone()),
            None => CodexBasis::Unbekannt,
        }
    };
    let modell = match spez.profil.modell() {
        Some(modell) => Wert::Bekannt(modell.to_owned()),
        None => Wert::Unbekannt,
    };
    let cwd = Wert::Bekannt(spez.arbeitsverzeichnis.to_string_lossy().into_owned());

    let kern = KernSpez {
        run_id: spez.run_id.clone(),
        owner: spez.owner.clone(),
        lease_ms: spez.lease_ms,
        actor_id: spez.actor_id.clone(),
        programm,
        argumente,
        env_erlaubt: codex_env_erlaubt(),
        env_explizit: explizit,
        trampolin: spez.trampolin.clone(),
        cgroup_wurzel: spez.cgroup_wurzel.clone(),
        arbeitsverzeichnis: spez.arbeitsverzeichnis.clone(),
        timeout: spez.timeout,
        pid_datei: spez.pid_datei.clone(),
        rohstrom_verzeichnis: spez.rohstrom_verzeichnis.clone(),
        beitritt_frist: spez.beitritt_frist,
        term_frist: spez.term_frist,
        kill_frist: spez.kill_frist,
        ausgabe_nachlauf_frist: spez.ausgabe_nachlauf_frist,
        max_zeilenlaenge: spez.max_zeilenlaenge,
        max_zusammenbau: spez.max_zusammenbau,
        freigaben: spez.freigaben.clone(),
        stdin_daten: None,
        stdin_kanal: None,
        live_wurzel: None,
    };
    let mapper = CodexMapper::neu(modell, cwd, &basis)
        .mit_gateway(spez.profil.gateway.clone())
        .mit_workcopy(spez.workcopy_id.clone())
        .mit_effort(spez.profil.effort.clone());
    let ergebnis = lauf_kern::<L, CodexMapper, CodexFehler>(lauf, &kern, mapper, abbruch)?;
    Ok(CodexLaufErgebnis {
        abschluss: ergebnis.abschluss,
        beendet: ergebnis.beendet,
        lauf_ergebnis: ergebnis.lauf_ergebnis,
    })
}
