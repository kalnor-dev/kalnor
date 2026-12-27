//! Lauf-Funktion: verbindet Profil, Policy, Supervisor, Mapper und Ledger.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kalnor_ledger::{LaufErgebnis, LaufSpeicher};
use kalnor_protocol::RunId;
use kalnor_protocol::ereignis::LaufBeendet;

use crate::claude::policy::{env_erlaubt, env_explizit, kind_env, pruefe_abo_policy};
use crate::claude::profil::claude_args;
use crate::claude::{ClaudeFehler, ClaudeMapper, ClaudeProfil};
use crate::gemeinsam::{BildDaten, KernSpez, MAX_ZUSAMMENBAU_STANDARD, lauf_kern};
use crate::huelle::Huelle;
use crate::typen::{Abbruch, Abschlussergebnis, CGROUP_WURZEL_STANDARD, MAX_ZEILENLAENGE_STANDARD};

/// Spezifikation eines Claude-Laufs.
#[derive(Debug, Clone)]
pub struct ClaudeLaufSpez {
    /// Eindeutige Kennung dieses Laufs.
    pub run_id: RunId,
    /// Lease-Eigentuemer im Ledger.
    pub owner: String,
    /// Lease-Dauer in Millisekunden.
    pub lease_ms: u64,
    /// Akteurskennung fuer Ereignisse im Ledger.
    pub actor_id: String,
    /// Aufgabentext fuer `claude`.
    pub prompt: String,
    /// Profil mit Modell, Werkzeugen, Regeln und Optionen.
    pub profil: ClaudeProfil,
    /// Pfad zur ausfuehrbaren `claude`-Datei.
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
    /// Huelle (bwrap mit Projektion); ohne Huelle wird claude direkt gestartet.
    pub huelle: Option<Huelle>,
    /// Arbeitskopie-ID eines Kettenschritts (`wc_...`); erscheint in `run_started`.
    pub workcopy_id: Option<String>,
    /// Angehaengte Bilder fuer den Auftrag (gehen zusammen mit dem Prompt ueber stdin).
    pub bilder: Vec<BildDaten>,
    /// Optionale Loopback-HTTP-Egress-Proxy-URL (`http://127.0.0.1:<port>`).
    pub egress_proxy_url: Option<String>,
    /// Datenordner fuer die Live-Datei (Textdeltas, Paket R23); `None` ohne Deltas.
    pub live_wurzel: Option<PathBuf>,
}

impl ClaudeLaufSpez {
    /// Baut eine Spezifikation mit sicheren Standardwerten.
    pub fn neu(
        run_id: RunId,
        programm: PathBuf,
        trampolin: PathBuf,
        prompt: String,
        profil: ClaudeProfil,
    ) -> ClaudeLaufSpez {
        ClaudeLaufSpez {
            run_id,
            owner: "claude-runner".to_owned(),
            lease_ms: 60_000,
            actor_id: "claude-runner".to_owned(),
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
            bilder: Vec::new(),
            egress_proxy_url: None,
            live_wurzel: None,
        }
    }
}

fn claude_stdin_ndjson(prompt: &str, bilder: &[BildDaten]) -> Vec<u8> {
    use base64::Engine as _;
    let mut content: Vec<serde_json::Value> = Vec::with_capacity(bilder.len() + 1);
    for bild in bilder {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bild.daten);
        content.push(serde_json::json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": bild.mime,
                "data": b64,
            }
        }));
    }
    content.push(serde_json::json!({
        "type": "text",
        "text": prompt,
    }));
    let zeile = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        }
    });
    let mut bytes = serde_json::to_vec(&zeile).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// Ergebnis eines abgeschlossenen Claude-Laufs.
#[derive(Debug, Clone)]
pub struct ClaudeLaufErgebnis {
    /// Prozess-Abschlussergebnis des Supervisors.
    pub abschluss: Abschlussergebnis,
    /// Abgebildetes `run_finished`-Ereignis fuer das Ledger.
    pub beendet: LaufBeendet,
    /// Persistiertes Abschlussergebnis aus dem Ledger.
    pub lauf_ergebnis: LaufErgebnis,
}

/// Fuehrt einen Claude-Lauf aus: Policy pruefen, Lauf anlegen, Supervisor
/// starten, Ereignisse anhaengen und atomar abschliessen.
///
/// # Errors
///
/// Liefert `ClaudeFehler`, wenn die Argumente ungueltig sind, die Abo-Policy
/// verletzt wird (`ClaudeFehler::AboPolicy`), die Huelle nicht zum Aufruf passt
/// (`ClaudeFehler::HuelleUnpassend`) oder Supervisor, Mapper bzw. Ledger
/// fehlschlagen.
pub fn claude_lauf<L: LaufSpeicher + Sync + Send + 'static + ?Sized>(
    lauf: &Arc<L>,
    spez: &ClaudeLaufSpez,
    abbruch: &Abbruch,
) -> Result<ClaudeLaufErgebnis, ClaudeFehler> {
    let mut profil = spez.profil.clone();
    let stdin_daten = if spez.bilder.is_empty() {
        None
    } else {
        profil.mit_bildern = true;
        Some(claude_stdin_ndjson(&spez.prompt, &spez.bilder))
    };
    let argumente = claude_args(&profil, &spez.prompt)?;
    let mut umgebung = kind_env();
    let mut explizit = env_explizit();
    crate::gemeinsam::setze_egress_proxy_env(&mut explizit, spez.egress_proxy_url.as_deref());
    for (k, v) in &explizit {
        umgebung.insert(k.clone(), v.clone());
    }
    let verstoesse = pruefe_abo_policy(&argumente, &umgebung);
    if !verstoesse.is_empty() {
        return Err(ClaudeFehler::AboPolicy(verstoesse.join(", ")));
    }

    let (programm, kind_argumente) = match &spez.huelle {
        None => (spez.programm.clone(), argumente),
        Some(huelle) => {
            if !huelle.traegt(&spez.programm, &argumente) {
                return Err(ClaudeFehler::HuelleUnpassend);
            }
            (huelle.programm.clone(), huelle.argumente.clone())
        }
    };
    let kern = KernSpez {
        run_id: spez.run_id.clone(),
        owner: spez.owner.clone(),
        lease_ms: spez.lease_ms,
        actor_id: spez.actor_id.clone(),
        programm,
        argumente: kind_argumente,
        env_erlaubt: env_erlaubt(),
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
        stdin_daten,
        stdin_kanal: None,
        live_wurzel: spez.live_wurzel.clone(),
    };
    let ergebnis = lauf_kern::<L, ClaudeMapper, ClaudeFehler>(
        lauf,
        &kern,
        ClaudeMapper::neu()
            .mit_gateway(spez.profil.gateway.clone())
            .mit_workcopy(spez.workcopy_id.clone())
            .mit_effort(spez.profil.effort.clone()),
        abbruch,
    )?;
    Ok(ClaudeLaufErgebnis {
        abschluss: ergebnis.abschluss,
        beendet: ergebnis.beendet,
        lauf_ergebnis: ergebnis.lauf_ergebnis,
    })
}
