//! Lauf-Funktion: verbindet Profil, Policy, Supervisor, Mapper und Ledger fuer `agy`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kalnor_ledger::{LaufErgebnis, LaufSpeicher};
use kalnor_protocol::ereignis::LaufBeendet;
use kalnor_protocol::{RunId, Wert};

use crate::agy::policy::{agy_env_erlaubt, agy_env_explizit, agy_kind_env, pruefe_agy_policy};
use crate::agy::profil::agy_args;
use crate::agy::{AgyFehler, AgyMapper, AgyProfil};
use crate::gemeinsam::{KernSpez, MAX_ZUSAMMENBAU_STANDARD, lauf_kern};
use crate::huelle::Huelle;
use crate::typen::{Abbruch, Abschlussergebnis, CGROUP_WURZEL_STANDARD, MAX_ZEILENLAENGE_STANDARD};

/// Spezifikation eines Antigravity-Laufs (`agy`).
#[derive(Debug, Clone)]
pub struct AgyLaufSpez {
    /// Eindeutige Kennung dieses Laufs.
    pub run_id: RunId,
    /// Lease-Eigentuemer im Ledger.
    pub owner: String,
    /// Lease-Dauer in Millisekunden.
    pub lease_ms: u64,
    /// Akteurskennung fuer Ereignisse im Ledger.
    pub actor_id: String,
    /// Aufgabentext fuer `agy`.
    pub prompt: String,
    /// Profil mit Modell, Stufe, Settings-Pfad und Optionen.
    pub profil: AgyProfil,
    /// Pfad zur ausfuehrbaren `agy`-Datei.
    pub programm: PathBuf,
    /// Pfad zum Supervisor-Trampolin.
    pub trampolin: PathBuf,
    /// Wurzelverzeichnis der cgroup v2 fuer diesen Lauf.
    pub cgroup_wurzel: PathBuf,
    /// Arbeitsverzeichnis des Kindprozesses.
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
    /// Huelle (bwrap mit Projektion); ohne Huelle wird `agy` direkt gestartet.
    pub huelle: Option<Huelle>,
    /// Arbeitskopie-ID eines Kettenschritts (`wc_...`); erscheint in `run_started`.
    pub workcopy_id: Option<String>,
    /// Optionale Adresse des isolierten D-Bus-Geheimnis-Proxys (`DBUS_SESSION_BUS_ADDRESS`).
    pub dbus_adresse: Option<String>,
    /// Optionale stdin-Daten (z. B. bei `--input-format stream-json`).
    pub stdin_daten: Option<Vec<u8>>,
    /// Optionaler Streaming-Kanal fuer fortlaufende stdin-Nachrichten (`stream-json`).
    pub stdin_kanal: Option<crate::typen::StdinKanal>,
    /// Optionale Loopback-HTTP-Egress-Proxy-URL (`http://127.0.0.1:<port>`).
    pub egress_proxy_url: Option<String>,
}

impl AgyLaufSpez {
    /// Baut eine Spezifikation mit sicheren Standardwerten.
    pub fn neu(
        run_id: RunId,
        programm: PathBuf,
        trampolin: PathBuf,
        prompt: String,
        profil: AgyProfil,
    ) -> AgyLaufSpez {
        AgyLaufSpez {
            run_id,
            owner: "agy-runner".to_owned(),
            lease_ms: 60_000,
            actor_id: "agy-runner".to_owned(),
            prompt,
            profil,
            programm,
            trampolin,
            cgroup_wurzel: PathBuf::from(CGROUP_WURZEL_STANDARD),
            arbeitsverzeichnis: PathBuf::from("."),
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
            huelle: None,
            workcopy_id: None,
            dbus_adresse: None,
            stdin_daten: None,
            stdin_kanal: None,
            egress_proxy_url: None,
        }
    }
}

/// Ergebnis eines abgeschlossenen `agy`-Laufs.
#[derive(Debug, Clone)]
pub struct AgyLaufErgebnis {
    /// Prozess-Abschlussergebnis des Supervisors.
    pub abschluss: Abschlussergebnis,
    /// Abgebildetes `run_finished`-Ereignis fuer das Ledger.
    pub beendet: LaufBeendet,
    /// Persistiertes Abschlussergebnis aus dem Ledger.
    pub lauf_ergebnis: LaufErgebnis,
}

/// Fuehrt einen `agy`-Lauf aus: Policy pruefen, Lauf anlegen, Supervisor
/// starten, Ereignisse anhaengen und atomar abschliessen.
///
/// # Errors
///
/// Liefert `AgyFehler`, wenn die Argumente ungueltig sind, die Abo-Policy
/// verletzt wird (`AgyFehler::AboPolicy`), die Huelle nicht zum Aufruf passt
/// (`AgyFehler::HuelleUnpassend`) oder Supervisor, Mapper bzw. Ledger
/// fehlschlagen.
pub fn agy_lauf<L: LaufSpeicher + Sync + Send + 'static + ?Sized>(
    lauf: &Arc<L>,
    spez: &AgyLaufSpez,
    abbruch: &Abbruch,
) -> Result<AgyLaufErgebnis, AgyFehler> {
    let mut profil = spez.profil.clone();
    if spez.stdin_daten.is_some() || spez.stdin_kanal.is_some() {
        profil.stream_input = true;
    }
    let agy_argumente = agy_args(&profil, &spez.prompt)?;
    let mut env_explizit = agy_env_explizit();
    if let Some(adresse) = &spez.dbus_adresse {
        env_explizit.insert("DBUS_SESSION_BUS_ADDRESS".to_owned(), adresse.clone());
    }
    crate::gemeinsam::setze_egress_proxy_env(&mut env_explizit, spez.egress_proxy_url.as_deref());
    let mut umgebung = agy_kind_env();
    for (k, v) in &env_explizit {
        umgebung.insert(k.clone(), v.clone());
    }
    let verstoesse = pruefe_agy_policy(&agy_argumente, &umgebung);
    if !verstoesse.is_empty() {
        return Err(AgyFehler::AboPolicy(verstoesse.join(", ")));
    }

    let (programm, argumente) = match &spez.huelle {
        None => (spez.programm.clone(), agy_argumente),
        Some(huelle) => {
            if !huelle.traegt(&spez.programm, &agy_argumente) {
                return Err(AgyFehler::HuelleUnpassend);
            }
            (huelle.programm.clone(), huelle.argumente.clone())
        }
    };

    let modell = match spez.profil.modell() {
        Some(m) => Wert::Bekannt(m.to_owned()),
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
        env_erlaubt: agy_env_erlaubt(),
        env_explizit,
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
        stdin_daten: spez.stdin_daten.clone(),
        stdin_kanal: spez.stdin_kanal.clone(),
        live_wurzel: None,
    };
    let mapper = AgyMapper::neu(modell, cwd)
        .mit_gateway(spez.profil.gateway.clone())
        .mit_workcopy(spez.workcopy_id.clone())
        .mit_effort(spez.profil.effort.clone());
    let ergebnis = lauf_kern::<L, AgyMapper, AgyFehler>(lauf, &kern, mapper, abbruch)?;
    Ok(AgyLaufErgebnis {
        abschluss: ergebnis.abschluss,
        beendet: ergebnis.beendet,
        lauf_ergebnis: ergebnis.lauf_ergebnis,
    })
}
