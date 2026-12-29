//! Werkzeugschleife und Lauf-Ablauf des Provider-Adapters.

mod freigabe;
mod nachrichten;
mod pruefung;
#[cfg(test)]
mod tests;
mod transport;
mod zaehler;

pub use self::zaehler::tokenzaehler;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use kalnor_ledger::{LaufErgebnis, LaufSpeicher};
use kalnor_lifecycle::Ablaeufe;
use kalnor_protocol::FreigabeEntscheidung;
use kalnor_protocol::ereignis::{
    AssistentText, LaufBeendet, LaufEndStatus, LaufGestartet, Nutzung, WerkzeugAufruf,
    WerkzeugErgebnis as EreignisWerkzeugErgebnis,
};
use kalnor_protocol::{FehlerKlasse, NeuesEreignis, Payload, RunId, Wert};
use kalnor_runner::Abbruch;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::anzeige::AnzeigeStrom;
use crate::client::{ChatTransport, StromEnde};
use crate::erweiterung::LaufErweiterung;
use crate::fehler::ProviderFehler;
use crate::fehlerklasse;
use crate::freigabe::{self as freigabe_modul, FreigabeModus};
use crate::groesse::OBEN_GRENZE;
use crate::kontext::{
    Arbeitsplan, FestfahrWaechter, MAX_KOMPAKTIERUNGEN_PRO_LAUF, STANDARD_KONTEXT_FENSTER_TOKENS,
    SpillSpeicher, WERKZEUG_UPDATE_PLAN, braucht_proaktive_kompaktierung, kompaktiere_verlauf,
    kuerze_alte_werkzeugausgaben,
};
use crate::live::{self, LiveDatei};
use crate::profil::{AnbieterProfil, Protokoll, Zugriff, anfrage_endpunkt};
use crate::rohstrom::ProviderRohstrom;
use crate::sitzung::{SessionVerlauf, session_id_neu, sitzung_speichern};
use crate::textaufruf::{self, Textaufrufe};
use crate::werkzeug::{ANTWORT_RESERVE_S, befehl_timeout_s};

use self::freigabe::freigabe_einholen;
use self::nachrichten::{
    ABGESCHNITTEN_ERGEBNIS, anfrage_koerper, assistent_nachricht, baue_tools,
    inhalt_fuer_assistent_text, inhalt_ohne_think, inhaltsfilter_fehler, ist_inhaltsfilter,
    ist_spill_werkzeug, prompt_ist_ui_relevant, pruefe_werkzeug_argumente,
    schliesse_offene_aufrufe, system_nachricht, unbekannte_nutzung, ungueltiges_json_meldung,
    user_nachricht, verbuchtes_modell, verlauf_maskierte_bilder_als_text, werkzeug_nachricht,
    zerlege_antwort,
};
use self::pruefung::{
    erlaubte_werkzeug_namen, erwartete_ausgabedateien, normalisiere_relativ,
    pruefe_fehlende_ausgaben, snapshot_neue_ausgaben, unbekanntes_werkzeug_fehler,
};
use self::transport::{restzeit, rufe_mit_wiederholung, rufe_strom, strom_grund};

/// Standard-Rundenzahl eines Provider-Laufs.
pub const MAX_RUNDEN_STANDARD: usize = 20;
/// Anzahl der HTTP-Versuche inklusive Wiederholungen.
pub const VERSUCHE: usize = 3;
/// Pausen zwischen den Versuchen.
pub const PAUSEN: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];
/// Frist fuer eine einzelne Werkzeug-Ausfuehrung (ausser `befehl_ausfuehren`).
pub const WERKZEUG_FRIST: Duration = Duration::from_secs(30);

/// Frist, die der Eltern-Prozess auf die Antwort eines Werkzeugs wartet:
/// bei `befehl_ausfuehren` die Frist des Befehls plus Reserve, sonst
/// `WERKZEUG_FRIST`.
#[must_use]
pub fn werkzeug_frist(name: &str, argumente: &Value) -> Duration {
    if name == "execute_command" {
        let timeout_s = befehl_timeout_s(argumente.get("timeout_s").and_then(Value::as_u64));
        Duration::from_secs(timeout_s + ANTWORT_RESERVE_S)
    } else {
        WERKZEUG_FRIST
    }
}
/// Frist fuer das Beenden des Werkzeug-Kinds.
pub const BEENDEN_FRIST: Duration = Duration::from_secs(10);
/// Poll-Intervall fuer Warteschleifen.
const POLL_INTERVALL: Duration = Duration::from_millis(50);

/// MCP- und Skills-Auswahl eines Laufs fuer `run_started`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuswahlEintrag {
    /// Namen der freigegebenen Lese-MCP-Server.
    pub mcp: Vec<String>,
    /// Namen der freigegebenen Schreib-MCP-Server.
    pub mcp_write: Vec<String>,
    /// Erlaubt risikobehaftete MCP-Werkzeuge nach Freigabe.
    pub allow_risk: bool,
    /// `"all"`, `"none"` oder eine Liste von Namen.
    pub skills: Value,
}

/// Gate vor jedem Request inklusive Wiederholungen: `Err(text)` verweigert den
/// Request; der Text beginnt mit `budget:` oder `unknown_cost:`.
pub type KostenGate = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Vorstart eines lokalen Servers (Autostart), im Lauf nach `run_started`: bekommt das
/// Abbruch-Handle und die Restzeit bis zum Zeitlimit des Laufs. `Err` beendet den Lauf
/// ohne Modellanfrage; der Fehler bestimmt den Endzustand (`Abgebrochen`,
/// `Zeitueberschritten`, sonst `LokalStart`).
pub type Vorstart =
    Arc<dyn Fn(&Abbruch, Option<Duration>) -> Result<(), ProviderFehler> + Send + Sync>;

/// Bildeingabe fuer einen Provider-Lauf (`data:<mime>;base64,...` im User-Content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BildEingabe {
    /// MIME-Typ des Bildes (z. B. `image/png`).
    pub mime: String,
    /// Rohe Bildbytes.
    pub daten: Vec<u8>,
}

/// Spezifikation eines Provider-Laufs.
#[derive(Clone)]
pub struct ProviderLaufSpez {
    /// Eindeutige Kennung dieses Laufs.
    pub run_id: RunId,
    /// Lease-Eigentuemer im Ledger.
    pub owner: String,
    /// Lease-Dauer in Millisekunden.
    pub lease_ms: u64,
    /// Akteurskennung fuer Ereignisse im Ledger.
    pub actor_id: String,
    /// Aufgabentext fuer das Modell.
    pub prompt: String,
    /// Anbieterprofil mit URL, Modell und Protokollregeln.
    pub profil: AnbieterProfil,
    /// API-Schluessel (leer bei lokalem Anbieter ohne Auth).
    pub schluessel: String,
    /// Das eigene kalnor-Binary; dient als Trampolin und Werkzeug-Ziel.
    pub programm: PathBuf,
    /// Wurzelverzeichnis der cgroup v2 fuer das Werkzeug-Kind.
    pub cgroup_wurzel: PathBuf,
    /// Arbeitsverzeichnis des Laufs und Werkzeug-Kinds.
    pub arbeitsverzeichnis: PathBuf,
    /// Optionale Gesamtlaufzeitbegrenzung.
    pub timeout: Option<Duration>,
    /// Maximale Anzahl Modellrunden pro Lauf.
    pub max_runden: usize,
    /// Optionale PID-Datei fuer Recovery und Signalsteuerung.
    pub pid_datei: Option<PathBuf>,
    /// Optionales Verzeichnis fuer den Rohstrom-Mitschnitt.
    pub rohstrom_verzeichnis: Option<PathBuf>,
    /// Zugriffsstufe des Werkzeug-Kinds.
    pub zugriff: Zugriff,
    /// Session-ID einer Wiederaufnahme; `None` erzeugt eine neue Unterhaltung.
    pub sitzung: Option<String>,
    /// Geladener Nachrichtenverlauf einer Wiederaufnahme.
    pub verlauf: Vec<Value>,
    /// Ordner fuer Session-Dateien; `None` schaltet das Speichern ab (Tests).
    pub sitzungs_verzeichnis: Option<PathBuf>,
    /// Wurzel fuer Arbeitskopien (`KALNOR_DATA`); `None` deaktiviert Overlay.
    pub daten_wurzel: Option<PathBuf>,
    /// Session-ID des aktuellen Laufs; wird vom Lauf gesetzt.
    pub session_id_aktuell: Option<String>,
    /// Nur lesend eingeblendete Toolchain-Pfade der Ausfuehren-Stufe.
    pub toolchain: Vec<PathBuf>,
    /// Obergrenze fuer die Groesse der oberen Overlay-Schicht in Bytes.
    pub oben_grenze: u64,
    /// Zusaetzliche Werkzeuge (MCP, Skills); `None` ohne.
    pub erweiterung: Option<Arc<dyn LaufErweiterung>>,
    /// Wie Freigaben je Aufruf eingeholt werden.
    pub freigabe_modus: FreigabeModus,
    /// Frist, nach der eine offene Freigabe als abgelehnt gilt.
    pub freigabe_frist: Duration,
    /// Lease-Epoche des Laufs; wird vom Lauf gesetzt.
    pub lease_epoche: u64,
    /// Auswahl, die in `run_started` landet (nur wenn vom Standard abweichend).
    pub auswahl: Option<AuswahlEintrag>,
    /// Arbeitskopie-ID eines Kettenschritts (`wc_...`): Schluessel der Arbeitskopie
    /// statt der Session-ID; erscheint in `run_started`.
    pub workcopy_id: Option<String>,
    /// Vorhandener Arbeitskopie-Schluessel aus einer Unterhaltung (`--follows`), der
    /// nicht als `workcopy_id` in `run_started` erscheint.
    pub arbeitskopie_schluessel: Option<String>,
    /// Kosten-Gate vor jedem Request (Budget eines Kettenschritts); `None` ohne.
    pub kosten_gate: Option<KostenGate>,
    /// Vorstart eines gestoppten verwalteten lokalen Servers; `None` ohne.
    pub vorstart: Option<Vorstart>,
    /// Lesewerkzeuge duerfen typische Geheimnisdateien liefern (`--allow-secret-files`).
    pub geheimnisdateien_frei: bool,
    /// Antworten als Strom (SSE) holen (`stream:true`); der Transport faellt bei einem Server
    /// ohne SSE auf die fertige Antwort zurueck.
    pub strom: bool,
    /// Datenwurzel (`KALNOR_DATA`) fuer die Live-Datei der Textdeltas; `None` schreibt
    /// keine (Kettenschritte, Tests). Nur mit `strom`.
    pub live_wurzel: Option<PathBuf>,
    /// Geschuetzte Pfade (Datenordner, Konfiguration, Registry-Repo mit `secrets/`, ...), die
    /// in der Huelle des Werkzeug-Kinds nie sichtbar sein duerfen: liegen sie im Arbeitsordner,
    /// werden sie dort ausgeblendet (`LeseSandbox::ausblenden`).
    pub ausblenden: Vec<PathBuf>,
    /// Angehaengte Bilder des aktuellen Auftrags (bereits bereinigt).
    pub bilder: Vec<BildEingabe>,
    /// Kontextfenster des Zielmodells in Tokens (fuer Pruning und Kompaktierung).
    pub kontext_fenster_tokens: usize,
    /// Kompakter Guide aktiver Entwicklungsstandards (`standards.v1.json` + `.kalnor/standards.json`).
    pub standards_guide: Option<String>,
    /// Ob `.kalnor/ui-profile.json` in den System-Prompt eingebunden wird (deaktiviert bei
    /// Ketten-Schritten, deren User-Prompt das Profil bereits enthaelt).
    pub ui_profil_in_system: bool,
    /// Zusaetzliche, nur lesend eingebundene Ordner: `(kanonischer_pfad, rekursiv)`.
    pub lese_ordner: Vec<(PathBuf, bool)>,
}

impl std::fmt::Debug for ProviderLaufSpez {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderLaufSpez")
            .field("run_id", &self.run_id)
            .field("profil", &self.profil)
            .field("bilder", &self.bilder.len())
            .field("kosten_gate", &self.kosten_gate.is_some())
            .field("vorstart", &self.vorstart.is_some())
            .finish_non_exhaustive()
    }
}

impl ProviderLaufSpez {
    /// Baut eine Spezifikation mit sicheren Standardwerten.
    pub fn neu(
        run_id: RunId,
        programm: PathBuf,
        prompt: String,
        profil: AnbieterProfil,
        schluessel: String,
        arbeitsverzeichnis: PathBuf,
    ) -> ProviderLaufSpez {
        ProviderLaufSpez {
            run_id,
            owner: "provider-runner".to_owned(),
            lease_ms: 60_000,
            actor_id: "provider-runner".to_owned(),
            prompt,
            profil,
            schluessel,
            programm,
            cgroup_wurzel: PathBuf::from(kalnor_runner::typen::CGROUP_WURZEL_STANDARD),
            arbeitsverzeichnis,
            timeout: None,
            max_runden: MAX_RUNDEN_STANDARD,
            pid_datei: None,
            rohstrom_verzeichnis: None,
            zugriff: Zugriff::Lesen,
            sitzung: None,
            verlauf: Vec::new(),
            sitzungs_verzeichnis: None,
            daten_wurzel: None,
            session_id_aktuell: None,
            toolchain: Vec::new(),
            oben_grenze: OBEN_GRENZE,
            erweiterung: None,
            freigabe_modus: FreigabeModus::Ablehnen,
            freigabe_frist: freigabe_modul::FRIST_STANDARD,
            lease_epoche: 0,
            auswahl: None,
            workcopy_id: None,
            arbeitskopie_schluessel: None,
            kosten_gate: None,
            vorstart: None,
            geheimnisdateien_frei: false,
            strom: false,
            live_wurzel: None,
            ausblenden: Vec::new(),
            bilder: Vec::new(),
            kontext_fenster_tokens: STANDARD_KONTEXT_FENSTER_TOKENS,
            standards_guide: None,
            ui_profil_in_system: true,
            lese_ordner: Vec::new(),
        }
    }
}

/// Ergebnis eines abgeschlossenen Provider-Laufs.
#[derive(Debug, Clone)]
pub struct ProviderLaufErgebnis {
    /// Abgebildetes `run_finished`-Ereignis fuer das Ledger.
    pub beendet: LaufBeendet,
    /// Persistiertes Abschlussergebnis aus dem Ledger.
    pub lauf_ergebnis: LaufErgebnis,
}

/// Ein ausgefuehrtes Werkzeug; Implementierungen brauchen keine Sandbox
/// (Tests koennen eine Attrappe einsetzen).
pub trait WerkzeugAusfuehrer {
    /// Fuehrt ein Werkzeug aus und wartet hoechstens `frist`; ein gesetztes
    /// `abbruch` beendet das Warten mit `Abgebrochen`.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn Ausfuehrung, Frist, Abbruch oder das
    /// Werkzeugprotokoll fehlschlagen.
    fn ausfuehren(
        &mut self,
        name: &str,
        argumente: &Value,
        frist: Duration,
        abbruch: &Abbruch,
    ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler>;

    /// Beendet das Kind und raeumt auf; idempotent.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn das Kind oder seine Lauf-cgroup nicht
    /// sauber beendet werden koennen.
    fn beenden(&mut self, frist: Duration) -> Result<(), ProviderFehler>;

    /// Lauf-cgroup, der zusaetzliche Prozesse beitreten sollen; `None` ohne.
    fn cgroup_pfad(&self) -> Option<PathBuf> {
        None
    }
}

/// Fuehrt einen Provider-Lauf aus: Lauf starten, Werkzeugschleife, atomar
/// abschliessen.
///
/// # Errors
///
/// Liefert `ProviderFehler`, wenn URL-Pruefung, Session-Erzeugung,
/// Ledger-Start/Abschluss, Vorstart, Erweiterung, Werkzeug-Kind oder
/// Modellantwort fehlschlagen.
pub fn provider_lauf<L, T, F, W>(
    lauf: &Arc<L>,
    spez: &ProviderLaufSpez,
    transport: Arc<T>,
    werkzeug_fabrik: F,
    abbruch: &Abbruch,
) -> Result<ProviderLaufErgebnis, ProviderFehler>
where
    L: LaufSpeicher + Sync + Send + 'static + ?Sized,
    T: ChatTransport + Send + Sync + 'static,
    F: FnOnce(&ProviderLaufSpez) -> Result<W, ProviderFehler>,
    W: WerkzeugAusfuehrer + Send + 'static,
{
    pruefe_lauf_url(&spez.profil)?;
    let ablauf = Ablaeufe::neu(lauf.as_ref());
    let session_id = match &spez.sitzung {
        Some(sitzung) => sitzung.clone(),
        None => session_id_neu()?,
    };
    let mut spez_mit_session = spez.clone();
    spez_mit_session.session_id_aktuell = Some(session_id.clone());
    let gestartet = baue_gestartet(&spez_mit_session, &session_id);
    let lease = ablauf.starten(
        &spez_mit_session.run_id,
        &spez_mit_session.owner,
        spez_mit_session.lease_ms,
        &spez_mit_session.actor_id,
        &jetzt_ts(),
        gestartet,
    )?;
    spez_mit_session.lease_epoche = lease.epoche;
    let spez = &spez_mit_session;

    let verloren = Arc::new(AtomicBool::new(false));
    let (stop_sender, renewer) = starte_lease_erneuerer(
        Arc::clone(lauf),
        spez,
        lease.epoche,
        abbruch.clone(),
        Arc::clone(&verloren),
    );

    let start = Instant::now();
    let mut werkzeug = werkzeug_fabrik(spez);
    // Nach dem Start muss auch ein Eroeffnungsfehler den gemeinsamen
    // Aufraeum- und Abschlussweg durchlaufen, damit keine Lease offen bleibt.
    let mut rohstrom = spez
        .rohstrom_verzeichnis
        .as_deref()
        .map(|verzeichnis| ProviderRohstrom::oeffnen(verzeichnis, &spez.run_id))
        .transpose();

    let ende = lauf_mit_werkzeug(
        lauf.as_ref(),
        spez,
        &session_id,
        &transport,
        &mut werkzeug,
        &mut rohstrom,
        abbruch,
        start,
    );
    if let Some(wurzel) = &spez.live_wurzel {
        live::loeschen(wurzel, &spez.run_id);
    }
    let beenden = aufraeumen_werkzeug_und_erweiterung(spez, &mut werkzeug);

    drop(stop_sender);
    let _ = renewer.join();
    if let Ok(Some(mut rohstrom)) = rohstrom {
        let _ = rohstrom.abschliessen();
    }

    let beendet = if verloren.load(Ordering::Relaxed) {
        laufbeendet_fehler(
            &ProviderFehler::Ledger("lease_verloren".to_owned()),
            &spez.profil,
        )
    } else {
        ergebnis_zu_laufbeendet(ende, beenden, &spez.profil)
    };
    let lauf_ergebnis = ablauf.abschliessen(
        &spez.run_id,
        &spez.owner,
        lease.epoche,
        &spez.actor_id,
        &jetzt_ts(),
        beendet.clone(),
    )?;
    Ok(ProviderLaufErgebnis {
        beendet,
        lauf_ergebnis,
    })
}

fn pruefe_lauf_url(profil: &AnbieterProfil) -> Result<(), ProviderFehler> {
    // Eine gesetzte Ueberschreibung `KALNOR_PROVIDER_BASE_URL` gilt nur mit Loopback (E7).
    crate::profil::basis_url_ueberschreibung_pruefen()
        .map_err(|e| ProviderFehler::Bedienung(e.to_string()))?;
    // Sicherheitsgrenze: Klasse local geht nur an Loopback; vor jedem Lauf.
    if profil.klasse == kalnor_sandbox::Vertraulichkeitsklasse::LocalOnly {
        crate::profil::loopback_url_pruefen(&profil.base_url)
            .map_err(|e| ProviderFehler::NichtLoopback(e.to_string()))?;
    } else {
        // S1 auch vor dem Start: kein Lauf gegen eine Adresse, an die kein Schluessel darf.
        crate::profil::externe_url_pruefen(&profil.base_url, profil.auth.mit_schluessel())
            .map_err(|grund| ProviderFehler::Bedienung(format!("provider address {grund}")))?;
    }
    Ok(())
}

fn baue_gestartet(spez: &ProviderLaufSpez, session_id: &str) -> LaufGestartet {
    LaufGestartet {
        backend: spez.profil.name.clone(),
        session_id: Wert::Bekannt(session_id.to_owned()),
        model: Wert::Bekannt(spez.profil.modell.clone()),
        cwd: Wert::Bekannt(spez.arbeitsverzeichnis.to_string_lossy().into_owned()),
        server: spez.profil.server.clone(),
        server_kind: spez.profil.server_art.clone(),
        mcp: spez.auswahl.as_ref().map(|a| a.mcp.clone()),
        mcp_write: spez.auswahl.as_ref().map(|a| a.mcp_write.clone()),
        allow_risk: spez.auswahl.as_ref().map(|a| a.allow_risk),
        skills: spez.auswahl.as_ref().map(|a| a.skills.clone()),
        reasoning: spez.profil.reasoning_effort.clone(),
        workcopy_id: spez.workcopy_id.clone(),
        effort: spez.profil.reasoning_effort.clone(),
    }
}

fn starte_lease_erneuerer<L: LaufSpeicher + Sync + Send + 'static + ?Sized>(
    lauf: Arc<L>,
    spez: &ProviderLaufSpez,
    epoche: u64,
    abbruch: Abbruch,
    verloren: Arc<AtomicBool>,
) -> (std::sync::mpsc::SyncSender<()>, std::thread::JoinHandle<()>) {
    let (stop_sender, stop_empfaenger) = std::sync::mpsc::sync_channel::<()>(1);
    let erneuerer_intervall = Duration::from_millis((spez.lease_ms / 3).max(1));
    let run_id = spez.run_id.clone();
    let owner = spez.owner.clone();
    let lease_ms = spez.lease_ms;
    let handle = std::thread::spawn(move || {
        loop {
            match stop_empfaenger.recv_timeout(erneuerer_intervall) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let ablauf = Ablaeufe::neu(lauf.as_ref());
            if ablauf
                .lease_erneuern(&run_id, &owner, epoche, lease_ms)
                .is_err()
            {
                verloren.store(true, Ordering::Relaxed);
                abbruch.ausloesen();
                break;
            }
        }
    });
    (stop_sender, handle)
}

#[allow(clippy::too_many_arguments)]
fn lauf_mit_werkzeug<L, T, W>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    transport: &Arc<T>,
    werkzeug: &mut Result<W, ProviderFehler>,
    rohstrom: &mut Result<Option<ProviderRohstrom>, ProviderFehler>,
    abbruch: &Abbruch,
    start: Instant,
) -> Result<SchleifenEnde, ProviderFehler>
where
    L: LaufSpeicher + ?Sized,
    T: ChatTransport + Send + Sync + 'static,
    W: WerkzeugAusfuehrer,
{
    match (werkzeug, rohstrom) {
        (Ok(werkzeug), Ok(rohstrom)) => {
            // Vorstart (Autostart des lokalen Servers) als Teil des Laufs: die PID-Datei
            // steht, `kalnor kill` erreicht den Lauf; Lease und Zeitlimit laufen mit.
            let vorstart = match &spez.vorstart {
                Some(vorstart) => vorstart(
                    abbruch,
                    spez.timeout
                        .map(|timeout| timeout.saturating_sub(start.elapsed())),
                ),
                None => Ok(()),
            };
            let erweiterung_start = match (&spez.erweiterung, vorstart) {
                (_, Err(fehler)) => Err(fehler),
                (Some(erweiterung), Ok(())) => {
                    erweiterung.starten(werkzeug.cgroup_pfad().as_deref(), abbruch)
                }
                (None, Ok(())) => Ok(()),
            };
            match erweiterung_start {
                Ok(()) => provider_schleife(
                    lauf, spez, session_id, transport, werkzeug, abbruch, rohstrom, start,
                ),
                Err(fehler) => Err(fehler),
            }
        }
        (Err(fehler), _) => Err(fehler.clone()),
        (_, Err(fehler)) => Err(ProviderFehler::Rohstrom(fehler.to_string())),
    }
}

fn aufraeumen_werkzeug_und_erweiterung<W: WerkzeugAusfuehrer>(
    spez: &ProviderLaufSpez,
    werkzeug: &mut Result<W, ProviderFehler>,
) -> Result<(), ProviderFehler> {
    // MCP-Server vor dem Werkzeug-Kind beenden: sie liegen in derselben
    // Lauf-cgroup, die das Kind am Ende entfernt.
    let erweiterung_beenden = match &spez.erweiterung {
        Some(erweiterung) => erweiterung.beenden(),
        None => Ok(()),
    };
    match werkzeug {
        Ok(werkzeug) => werkzeug.beenden(BEENDEN_FRIST),
        Err(_) => Ok(()),
    }
    .and(erweiterung_beenden)
}

fn ergebnis_zu_laufbeendet(
    ende: Result<SchleifenEnde, ProviderFehler>,
    beenden: Result<(), ProviderFehler>,
    profil: &AnbieterProfil,
) -> LaufBeendet {
    match ende {
        Ok(ende) => match beenden {
            Ok(()) => laufbeendet_erfolg(ende, profil),
            Err(fehler) => laufbeendet_fehler(&fehler, profil),
        },
        Err(fehler) => match beenden {
            Ok(()) => laufbeendet_fehler(&fehler, profil),
            // Auch nach einem Fehler: scheitert das Aufraeumen, muss es sichtbar sein.
            Err(aufraeumen) => {
                let mut ende = laufbeendet_fehler(&fehler, profil);
                let bisher = match &ende.detail {
                    Wert::Bekannt(text) => text.clone(),
                    _ => fehler.to_string(),
                };
                ende.detail = Wert::Bekannt(format!("{bisher}; cleanup failed: {aufraeumen}"));
                ende
            }
        },
    }
}

enum SchleifenEnde {
    Fertig {
        runden: usize,
        /// Aus dem Antworttext gerettete Werkzeugaufrufe.
        rettungen: usize,
    },
    /// Schlussantwort mit erkennbarem, aber nicht verwertbarem Werkzeug-Markup.
    MarkupUnbrauchbar {
        runden: usize,
        rettungen: usize,
        grund: String,
    },
}

fn laufbeendet_erfolg(ende: SchleifenEnde, profil: &AnbieterProfil) -> LaufBeendet {
    match ende {
        SchleifenEnde::Fertig { runden, rettungen } => LaufBeendet {
            status: LaufEndStatus::Completed,
            exit_code: Some(0),
            signal: None,
            detail: Wert::Bekannt(if rettungen > 0 {
                format!("runden:{runden};werkzeug_rettungen:{rettungen}")
            } else {
                format!("runden:{runden}")
            }),
            reported_cost_micro_usd: None,
            failure: None,
        },
        // Kein stilles `completed`: das Modell wollte ein Werkzeug aufrufen, der Aufruf lief nicht.
        SchleifenEnde::MarkupUnbrauchbar {
            runden,
            rettungen,
            grund,
        } => LaufBeendet {
            status: LaufEndStatus::Error,
            exit_code: Some(1),
            signal: None,
            detail: Wert::Bekannt(format!(
                "werkzeug_markup_unbrauchbar: {grund}; runden:{runden};werkzeug_rettungen:{rettungen}"
            )),
            reported_cost_micro_usd: None,
            failure: Some(fehlerklasse::fehler_ursache(
                &ProviderFehler::Werkzeug("markup".to_owned()),
                profil,
            )),
        },
    }
}

fn laufbeendet_fehler(fehler: &ProviderFehler, profil: &AnbieterProfil) -> LaufBeendet {
    match fehler {
        ProviderFehler::Zeitueberschritten => LaufBeendet {
            status: LaufEndStatus::Timeout,
            exit_code: None,
            signal: Some("SIGKILL".to_owned()),
            detail: Wert::Bekannt("timeout".to_owned()),
            reported_cost_micro_usd: None,
            failure: None,
        },
        ProviderFehler::Budget(text) => LaufBeendet {
            status: LaufEndStatus::Timeout,
            exit_code: Some(1),
            signal: None,
            detail: Wert::Bekannt(text.clone()),
            reported_cost_micro_usd: None,
            failure: None,
        },
        ProviderFehler::Abgebrochen => LaufBeendet {
            status: LaufEndStatus::Killed,
            exit_code: None,
            signal: Some("SIGTERM".to_owned()),
            detail: Wert::Bekannt("abbruch".to_owned()),
            reported_cost_micro_usd: None,
            failure: None,
        },
        _ => LaufBeendet {
            status: LaufEndStatus::Error,
            exit_code: Some(1),
            signal: None,
            detail: Wert::Bekannt(fehler.detail()),
            reported_cost_micro_usd: None,
            failure: Some(fehlerklasse::fehler_ursache(fehler, profil)),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn provider_schleife<L, T, W>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    transport: &Arc<T>,
    werkzeug: &mut W,
    abbruch: &Abbruch,
    rohstrom: &mut Option<ProviderRohstrom>,
    start: Instant,
) -> Result<SchleifenEnde, ProviderFehler>
where
    L: LaufSpeicher + ?Sized,
    T: ChatTransport + Send + Sync + 'static,
    W: WerkzeugAusfuehrer + ?Sized,
{
    let standards_fuer_system = spez
        .standards_guide
        .as_deref()
        .filter(|_| !spez.prompt.contains("<<<BEGIN STANDARDS "));
    let ui_fuer_system = spez.ui_profil_in_system
        && !spez.prompt.contains("<<<BEGIN UI_PROFILE ")
        && (!spez.profil.kompakt_werkzeuge || prompt_ist_ui_relevant(&spez.prompt));
    let mut system = system_nachricht(
        &spez.arbeitsverzeichnis,
        spez.zugriff,
        standards_fuer_system,
        ui_fuer_system,
        spez.profil.kompakt_werkzeuge,
    );
    if let Some(erweiterung) = &spez.erweiterung {
        let zusatz = erweiterung.system_zusatz();
        if !zusatz.is_empty() {
            system.push_str("\n\n");
            system.push_str(&zusatz);
        }
    }
    let ist_erster_turn = spez.verlauf.is_empty();
    let mut nachrichten = if ist_erster_turn {
        vec![json!({"role":"system","content": system})]
    } else {
        let mut verlauf = spez.verlauf.clone();
        if let Some(erste) = verlauf.first_mut() {
            *erste = json!({"role":"system","content": system});
        }
        verlauf_maskierte_bilder_als_text(&mut verlauf);
        verlauf
    };
    let user_prompt = if ist_erster_turn && spez.zugriff != Zugriff::Kein {
        format!(
            "Arbeitsverzeichnis: {}\n\n{}",
            spez.arbeitsverzeichnis.display(),
            spez.prompt
        )
    } else {
        spez.prompt.clone()
    };
    nachrichten.push(user_nachricht(&user_prompt, &spez.bilder));

    let ergebnis = fuehre_runden_aus(
        lauf,
        spez,
        session_id,
        transport,
        werkzeug,
        abbruch,
        rohstrom,
        start,
        &mut nachrichten,
    );
    if ergebnis.is_err() {
        // Auch nach Fehler oder Abbruch bleibt der Verlauf fortsetzbar. Ein
        // Speicherfehler ueberdeckt den eigentlichen Fehler nicht.
        schliesse_offene_aufrufe(&spez.profil, &mut nachrichten);
        let _ = speichere_sitzung(spez, session_id, &nachrichten);
    }
    ergebnis
}

#[allow(clippy::too_many_arguments)]
fn fuehre_runden_aus<L, T, W>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    transport: &Arc<T>,
    werkzeug: &mut W,
    abbruch: &Abbruch,
    rohstrom: &mut Option<ProviderRohstrom>,
    start: Instant,
    nachrichten: &mut Vec<Value>,
) -> Result<SchleifenEnde, ProviderFehler>
where
    L: LaufSpeicher + ?Sized,
    T: ChatTransport + Send + Sync + 'static,
    W: WerkzeugAusfuehrer + ?Sized,
{
    let url = anfrage_endpunkt(&spez.profil);
    // Stufe `none`: keine Werkzeuge im Request, auch keine der Erweiterung.
    // Tool-Definitionen bleiben ab Turn 1 eingefroren (stabiler Prompt-Cache-Prefix).
    let tools = baue_tools(spez);
    let mut spill_speicher = baue_spill_speicher(spez);
    let mut anzeige = baue_anzeige_strom(spez);
    let (mut ohne_usage_option, mut rettungen, mut ungueltige_json_runden) =
        (false, 0_usize, 0_usize);
    let (mut arbeitsplan, mut festfahr_waechter) =
        (Arbeitsplan::default(), FestfahrWaechter::default());
    let mut geschriebene_pfade: HashSet<String> = HashSet::new();
    let ziel_ausgaben = berechne_ziel_ausgaben(spez);
    let (mut ausgabe_korrekturen, mut anzahl_kompaktierungen, mut runde) =
        (0_usize, 0_usize, 0_usize);
    let frist_ende = berechne_frist_ende(start, spez.timeout)?;
    let erweiterungs_abbruch = frist_ende.map(|ende| abbruch.mit_frist(ende));
    while runde < spez.max_runden {
        restzeit(abbruch, frist_ende)?;

        // Kontext-Hygiene vor der Anfrage: zuerst Tier-1-Hysterese-Pruning,
        // danach bei >=85% (und >=6 Runden) strukturierte Tier-2-Kompaktierung.
        kontext_hygiene(
            spez,
            session_id,
            nachrichten,
            &arbeitsplan,
            runde,
            &mut anzahl_kompaktierungen,
        );

        let koerper = baue_anfrage_mit_log(spez, nachrichten, &tools, ohne_usage_option, rohstrom)?;
        let dauer_start = Instant::now();
        let Some(antwort) = sende_oder_kompaktiere(
            lauf,
            spez,
            session_id,
            &url,
            &koerper,
            transport,
            abbruch,
            frist_ende,
            anzeige.as_mut(),
            rohstrom,
            &mut ohne_usage_option,
            &arbeitsplan,
            nachrichten,
            runde,
            &mut anzahl_kompaktierungen,
            dauer_start,
        )?
        else {
            continue;
        };
        let (mut message, abgeschnitten) =
            pruefe_antwort_kopf(lauf, spez, &antwort.0, antwort.1, dauer_start, nachrichten)?;

        let (tool_calls, markup_grund) =
            text_aufrufe_retten(spez, &tools, runde, &mut message, &mut rettungen);
        if tool_calls.is_empty() {
            if let Some(ende) = text_runde_abschliessen(
                lauf,
                spez,
                session_id,
                &ziel_ausgaben,
                &geschriebene_pfade,
                werkzeug,
                nachrichten,
                &message,
                abgeschnitten,
                markup_grund,
                runde,
                rettungen,
                &mut ausgabe_korrekturen,
                abbruch,
                frist_ende,
            )? {
                return Ok(ende);
            }
            runde += 1;
            continue;
        }

        fuehre_werkzeug_runde_aus(
            lauf,
            spez,
            session_id,
            &tools,
            &tool_calls,
            &mut message,
            abgeschnitten,
            werkzeug,
            &mut arbeitsplan,
            &mut spill_speicher,
            &mut geschriebene_pfade,
            nachrichten,
            &mut festfahr_waechter,
            runde,
            &mut ungueltige_json_runden,
            start,
            abbruch,
            frist_ende,
            erweiterungs_abbruch.as_ref(),
        )?;
        runde += 1;
    }

    Err(ProviderFehler::MaxRunden)
}

fn berechne_ziel_ausgaben(spez: &ProviderLaufSpez) -> Vec<String> {
    if !spez.profil.kompakt_werkzeuge {
        return Vec::new();
    }
    let kandidaten = erwartete_ausgabedateien(&spez.prompt);
    snapshot_neue_ausgaben(&kandidaten, &spez.arbeitsverzeichnis, spez.zugriff)
}

#[allow(clippy::too_many_arguments)]
fn sende_oder_kompaktiere<L: LaufSpeicher + ?Sized, T: ChatTransport + Send + Sync + 'static>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    url: &str,
    koerper: &Value,
    transport: &Arc<T>,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    anzeige: Option<&mut AnzeigeStrom>,
    rohstrom: &mut Option<ProviderRohstrom>,
    ohne_usage_option: &mut bool,
    arbeitsplan: &Arbeitsplan,
    nachrichten: &mut Vec<Value>,
    runde: usize,
    anzahl_kompaktierungen: &mut usize,
    dauer_start: Instant,
) -> Result<Option<(crate::client::ApiAntwort, Option<ProviderFehler>)>, ProviderFehler> {
    let (ergebnis, strom_fehler) = anfrage_senden(
        lauf,
        spez,
        url,
        koerper,
        transport,
        abbruch,
        frist_ende,
        anzeige,
        rohstrom,
        ohne_usage_option,
        dauer_start,
    );
    match ergebnis {
        Ok(antwort) => Ok(Some((antwort, strom_fehler))),
        Err(fehler) => {
            if versuche_notfall_kompaktierung(
                spez,
                session_id,
                nachrichten,
                arbeitsplan,
                runde,
                &fehler,
                anzahl_kompaktierungen,
            ) {
                Ok(None)
            } else {
                Err(fehler)
            }
        }
    }
}

fn berechne_frist_ende(
    start: Instant,
    timeout: Option<Duration>,
) -> Result<Option<Instant>, ProviderFehler> {
    timeout
        .map(|timeout| {
            start
                .checked_add(timeout)
                .ok_or_else(|| ProviderFehler::Bedienung("timeout out of valid range".to_owned()))
        })
        .transpose()
}

fn baue_anfrage_mit_log(
    spez: &ProviderLaufSpez,
    nachrichten: &[Value],
    tools: &Value,
    ohne_usage_option: bool,
    rohstrom: &mut Option<ProviderRohstrom>,
) -> Result<Value, ProviderFehler> {
    let koerper = anfrage_koerper(
        &spez.profil,
        nachrichten,
        tools,
        spez.strom.then_some(!ohne_usage_option),
    );
    if let Some(rohstrom) = rohstrom {
        rohstrom.zeile(&json!({"direction":"request","content": koerper}))?;
    }
    Ok(koerper)
}

fn versuche_notfall_kompaktierung(
    spez: &ProviderLaufSpez,
    session_id: &str,
    nachrichten: &mut Vec<Value>,
    arbeitsplan: &Arbeitsplan,
    runde: usize,
    fehler: &ProviderFehler,
    anzahl_kompaktierungen: &mut usize,
) -> bool {
    if matches!(
        fehler,
        ProviderFehler::Http {
            klasse: FehlerKlasse::ContextLength,
            ..
        }
    ) && *anzahl_kompaktierungen < MAX_KOMPAKTIERUNGEN_PRO_LAUF
        && kompaktiere_verlauf(nachrichten, &spez.prompt, arbeitsplan, runde, true)
    {
        *anzahl_kompaktierungen += 1;
        let _ = speichere_sitzung(spez, session_id, nachrichten);
        true
    } else {
        false
    }
}

fn baue_spill_speicher(spez: &ProviderLaufSpez) -> SpillSpeicher {
    let spill_ordner = spez
        .daten_wurzel
        .as_ref()
        .map_or_else(
            || std::env::temp_dir().join("kalnor-spill"),
            |wurzel| wurzel.join("spill"),
        )
        .join(spez.run_id.as_str());
    SpillSpeicher::neu(spill_ordner)
}

fn baue_anzeige_strom(spez: &ProviderLaufSpez) -> Option<AnzeigeStrom> {
    spez.strom.then(|| {
        let live = spez
            .live_wurzel
            .as_deref()
            .and_then(|wurzel| LiveDatei::oeffnen(wurzel, &spez.run_id).ok());
        AnzeigeStrom::neu(
            live,
            spez.profil.text_toolcall_rettung && spez.zugriff != Zugriff::Kein,
        )
    })
}

fn kontext_hygiene(
    spez: &ProviderLaufSpez,
    session_id: &str,
    nachrichten: &mut Vec<Value>,
    arbeitsplan: &Arbeitsplan,
    runde: usize,
    anzahl_kompaktierungen: &mut usize,
) {
    let _ = kuerze_alte_werkzeugausgaben(nachrichten, spez.kontext_fenster_tokens);
    if braucht_proaktive_kompaktierung(
        nachrichten,
        spez.kontext_fenster_tokens,
        *anzahl_kompaktierungen,
    ) && kompaktiere_verlauf(nachrichten, &spez.prompt, arbeitsplan, runde, false)
    {
        *anzahl_kompaktierungen += 1;
        let _ = speichere_sitzung(spez, session_id, nachrichten);
    }
}

#[allow(clippy::too_many_arguments)]
fn fuehre_werkzeug_runde_aus<L, W>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    tools: &Value,
    tool_calls: &[Value],
    message: &mut Value,
    abgeschnitten: bool,
    werkzeug: &mut W,
    arbeitsplan: &mut Arbeitsplan,
    spill_speicher: &mut SpillSpeicher,
    geschriebene_pfade: &mut HashSet<String>,
    nachrichten: &mut Vec<Value>,
    festfahr_waechter: &mut FestfahrWaechter,
    runde: usize,
    ungueltige_json_runden: &mut usize,
    start: Instant,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    erweiterungs_abbruch: Option<&Abbruch>,
) -> Result<(), ProviderFehler>
where
    L: LaufSpeicher + ?Sized,
    W: WerkzeugAusfuehrer + ?Sized,
{
    let begleittext = inhalt_fuer_assistent_text(&spez.profil, message);
    if !begleittext.trim().is_empty() {
        haenge_an(
            lauf,
            &spez.run_id,
            &spez.actor_id,
            Payload::AssistantText(AssistentText {
                text: begleittext,
                partial: None,
            }),
        )?;
    }
    let (pruefungen, hat_ungueltiges_json, hat_gueltigen_aufruf) =
        pruefe_und_bereinige_tool_calls(tool_calls, message);
    nachrichten.push(assistent_nachricht(&spez.profil, message));
    let mut runden_ergebnisse: Vec<(String, Value, Option<String>)> = Vec::new();
    for (aufruf, pruefung) in tool_calls.iter().zip(&pruefungen) {
        let ergebnis = werkzeug_aufruf_ausfuehren(
            lauf,
            spez,
            tools,
            aufruf,
            pruefung,
            abgeschnitten,
            werkzeug,
            arbeitsplan,
            spill_speicher,
            geschriebene_pfade,
            nachrichten,
            start,
            abbruch,
            frist_ende,
            erweiterungs_abbruch,
        )?;
        runden_ergebnisse.push(ergebnis);
    }
    runde_nachbereiten(
        spez,
        session_id,
        nachrichten,
        &runden_ergebnisse,
        festfahr_waechter,
        runde,
        abgeschnitten,
        hat_ungueltiges_json,
        hat_gueltigen_aufruf,
        ungueltige_json_runden,
        abbruch,
        frist_ende,
    )
}

#[allow(clippy::too_many_arguments)]
fn runde_nachbereiten(
    spez: &ProviderLaufSpez,
    session_id: &str,
    nachrichten: &mut Vec<Value>,
    runden_ergebnisse: &[(String, Value, Option<String>)],
    festfahr_waechter: &mut FestfahrWaechter,
    runde: usize,
    abgeschnitten: bool,
    hat_ungueltiges_json: bool,
    hat_gueltigen_aufruf: bool,
    ungueltige_json_runden: &mut usize,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
) -> Result<(), ProviderFehler> {
    // Bereits ausgefuehrte Aufrufe behalten ihr echtes Ergebnis, auch
    // wenn der Abbruch genau mit dem Abschluss zusammenfaellt.
    restzeit(abbruch, frist_ende)?;
    let refs: Vec<(&str, &Value, Option<&str>)> = runden_ergebnisse
        .iter()
        .map(|(n, a, f)| (n.as_str(), a, f.as_deref()))
        .collect();
    if let Some(hinweis) = festfahr_waechter.runde_auswerten(&refs) {
        nachrichten.push(json!({"role": "user", "content": hinweis}));
    } else if spez.max_runden >= 4 && runde + 2 == spez.max_runden {
        nachrichten.push(json!({
            "role": "user",
            "content": "[HARNESS NOTE: Only 1 tool round remaining. Wrap up the current work or give a concise summary of progress and open items.]",
        }));
    }

    // Verlauf nach jeder Modellrunde sichern, damit ein Absturz oder
    // Abbruch in der naechsten Runde nichts davon verliert.
    speichere_sitzung(spez, session_id, nachrichten)?;
    if !abgeschnitten && hat_ungueltiges_json && !hat_gueltigen_aufruf {
        *ungueltige_json_runden += 1;
        if *ungueltige_json_runden >= 3 {
            return Err(ProviderFehler::Werkzeug(
                "ungueltiges_argument_json".to_owned(),
            ));
        }
    } else {
        *ungueltige_json_runden = 0;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn anfrage_senden<L, T>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    url: &str,
    koerper: &Value,
    transport: &Arc<T>,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    anzeige: Option<&mut AnzeigeStrom>,
    rohstrom: &mut Option<ProviderRohstrom>,
    ohne_usage_option: &mut bool,
    dauer_start: Instant,
) -> (
    Result<crate::client::ApiAntwort, ProviderFehler>,
    Option<ProviderFehler>,
)
where
    L: LaufSpeicher + ?Sized,
    T: ChatTransport + Send + Sync + 'static,
{
    if let Some(anzeige) = anzeige {
        anzeige.start();
        let mut strom_fehler = None;
        let ergebnis = match rufe_strom(
            transport.as_ref(),
            spez,
            url,
            koerper,
            abbruch,
            frist_ende,
            anzeige,
            rohstrom,
            ohne_usage_option,
        ) {
            Ok(abschluss) => {
                // `ende` steht vor `usage` und `assistant_text` im Ledger (und der Datei).
                let (grund, ende_text) = match &abschluss.ende {
                    StromEnde::Regulaer => ("fertig", "regulaer".to_owned()),
                    StromEnde::OhneDone => ("fertig", "ohne_done".to_owned()),
                    StromEnde::Fehler(fehler) => (strom_grund(fehler), fehler.detail()),
                };
                anzeige.ende(grund);
                if let Some(rohstrom) = rohstrom {
                    if let Some((text, ereignisse)) = anzeige.chunk_nehmen(true)
                        && let Err(e) = rohstrom
                            .zeile(&json!({"direction":"chunk","text": text,"events": ereignisse}))
                    {
                        return (Err(e), None);
                    }
                    let zeile =
                        if abschluss.rahmen == 0 && matches!(abschluss.ende, StromEnde::Regulaer) {
                            json!({"direction":"response","content": abschluss.antwort.koerper})
                        } else {
                            json!({
                                "direction":"response_stream",
                                "content": abschluss.antwort.koerper,
                                "chunks": abschluss.rahmen,
                                "ende": ende_text,
                                "erste_ms": abschluss.erste_ms,
                            })
                        };
                    if let Err(e) = rohstrom.zeile(&zeile).and_then(|()| rohstrom.leeren()) {
                        return (Err(e), None);
                    }
                }
                if let StromEnde::Fehler(fehler) = abschluss.ende {
                    strom_fehler = Some(fehler);
                }
                Ok(abschluss.antwort)
            }
            Err(fehler) => {
                anzeige.ende(strom_grund(&fehler));
                Err(fehler)
            }
        };
        return (ergebnis, strom_fehler);
    }

    // Antwortfrist oder abgerissene Antwort einer Anfrage ohne Strom (Anthropic): die
    // Generierung kann gelaufen und berechnet sein. Das Ledger bekommt dafuer ein
    // `usage` mit unbekannten Zaehlern (der Anbieter nennt nichts); der Fehler selbst
    // wird nach den Regeln der Klasse wiederholt, soweit die Restzeit es erlaubt.
    let mut fehlversuch = |fehler: &ProviderFehler| {
        if spez.profil.protokoll == Protokoll::AnthropicMessages
            && match fehler {
                ProviderFehler::Netzwerk(text) => !text.starts_with(crate::client::VERBINDUNG),
                ProviderFehler::Zeitueberschritten => true,
                _ => false,
            }
        {
            let ms = u64::try_from(dauer_start.elapsed().as_millis()).unwrap_or(u64::MAX);
            let _ = haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::Usage(unbekannte_nutzung(
                    &spez.profil,
                    ms,
                    json!({"antwort":"fehlt_moeglicherweise_berechnet"}),
                )),
            );
        }
    };
    let ergebnis = match rufe_mit_wiederholung(
        transport,
        spez,
        url,
        koerper,
        abbruch,
        frist_ende,
        &mut fehlversuch,
    ) {
        Ok(antwort) => {
            if let Some(rohstrom) = rohstrom
                && let Err(e) =
                    rohstrom.zeile(&json!({"direction":"response","content": antwort.koerper}))
            {
                Err(e)
            } else {
                Ok(antwort)
            }
        }
        Err(fehler) => Err(fehler),
    };
    (ergebnis, None)
}

/// Fehler oder Abbruch nach dem ersten Inhalt: `usage` mit unbekannten Zaehlern und
/// bekannter Dauer, der sichtbare Teiltext als `assistant_text` mit `partial: true`.
fn strom_fehler_verbuchen<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    antwort: &crate::client::ApiAntwort,
    duration_ms: u64,
    nachrichten: &mut Vec<Value>,
) -> Result<(), ProviderFehler> {
    let (message, _usage, modell, id) = zerlege_antwort(antwort);
    let zaehler = tokenzaehler(&spez.profil, &json!({}));
    let nutzung = Nutzung {
        input_tokens: zaehler.input_uncached,
        output_tokens: zaehler.output,
        cache_read_tokens: zaehler.cache_read,
        cache_write_tokens: zaehler.cache_write,
        reasoning_tokens: zaehler.reasoning,
        cost_micro_usd: Wert::Unbekannt,
        models: vec![modell],
        provider: spez.profil.name.clone(),
        provider_request_id: id,
        raw: json!({"strom":"abgebrochen"}),
        duration_ms: Some(Wert::Bekannt(duration_ms)),
    };
    haenge_an(lauf, &spez.run_id, &spez.actor_id, Payload::Usage(nutzung))?;
    let teil = message
        .as_ref()
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !teil.trim().is_empty() {
        let sichtbar =
            inhalt_fuer_assistent_text(&spez.profil, &json!({"role":"assistant","content": teil}));
        if !sichtbar.trim().is_empty() {
            haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::AssistantText(AssistentText {
                    text: sichtbar,
                    partial: Some(true),
                }),
            )?;
        }
        nachrichten.push(assistent_nachricht(
            &spez.profil,
            &json!({"role":"assistant","content": teil}),
        ));
    }
    Ok(())
}

fn verbuche_usage<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    usage: &Value,
    modell: String,
    id: Wert<String>,
    duration_ms: u64,
) -> Result<(), ProviderFehler> {
    let zaehler = tokenzaehler(&spez.profil, usage);
    let nutzung = Nutzung {
        input_tokens: zaehler.input_uncached,
        output_tokens: zaehler.output,
        cache_read_tokens: zaehler.cache_read,
        cache_write_tokens: zaehler.cache_write,
        reasoning_tokens: zaehler.reasoning,
        cost_micro_usd: Wert::Unbekannt,
        models: verbuchtes_modell(&spez.profil, modell),
        provider: spez.profil.name.clone(),
        provider_request_id: id,
        raw: usage.clone(),
        duration_ms: Some(Wert::Bekannt(duration_ms)),
    };
    // Kosten zuerst verbuchen: auch eine Antwort ohne Nachricht hat Tokens verbraucht.
    haenge_an(lauf, &spez.run_id, &spez.actor_id, Payload::Usage(nutzung))
}

fn text_aufrufe_retten(
    spez: &ProviderLaufSpez,
    tools: &Value,
    runde: usize,
    message: &mut Value,
    rettungen: &mut usize,
) -> (Vec<Value>, Option<String>) {
    let mut tool_calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut markup_grund = None;
    // Rettung nur ohne strukturierte tool_calls und nur, wenn Werkzeuge angeboten wurden.
    if tool_calls.is_empty() && spez.profil.text_toolcall_rettung && spez.zugriff != Zugriff::Kein {
        let text = inhalt_ohne_think(message);
        match textaufruf::auswerten(&text, tools) {
            Textaufrufe::Keine => {}
            Textaufrufe::Unbrauchbar { grund } => markup_grund = Some(grund),
            Textaufrufe::Aufrufe { aufrufe, text } => {
                tool_calls = aufrufe
                    .iter()
                    .enumerate()
                    .map(|(index, aufruf)| {
                        json!({
                            "id": format!("rettung_{runde}_{index}"),
                            "type": "function",
                            "function": {
                                "name": aufruf.name,
                                "arguments": aufruf.argumente.to_string(),
                            }
                        })
                    })
                    .collect();
                *rettungen += tool_calls.len();
                message["content"] = json!(text);
                message["tool_calls"] = Value::Array(tool_calls.clone());
            }
        }
    }
    (tool_calls, markup_grund)
}

#[allow(clippy::too_many_arguments)]
fn text_runde_abschliessen<L: LaufSpeicher + ?Sized, W: WerkzeugAusfuehrer + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    ziel_ausgaben: &[String],
    geschriebene_pfade: &HashSet<String>,
    werkzeug: &mut W,
    nachrichten: &mut Vec<Value>,
    message: &Value,
    abgeschnitten: bool,
    markup_grund: Option<String>,
    runde: usize,
    rettungen: usize,
    ausgabe_korrekturen: &mut usize,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
) -> Result<Option<SchleifenEnde>, ProviderFehler> {
    let warnung = pruefe_ausgabe_vertrag(
        spez,
        session_id,
        ziel_ausgaben,
        geschriebene_pfade,
        message,
        abgeschnitten,
        markup_grund.is_some(),
        werkzeug,
        nachrichten,
        runde,
        ausgabe_korrekturen,
        abbruch,
        frist_ende,
    )?;
    if warnung.1 == Some(true) {
        return Ok(None);
    }
    schliesse_textrunde(
        lauf,
        spez,
        session_id,
        nachrichten,
        message,
        abgeschnitten,
        markup_grund,
        runde,
        rettungen,
        warnung.0.as_deref(),
    )
    .map(Some)
}

#[allow(clippy::too_many_arguments)]
fn pruefe_ausgabe_vertrag<W: WerkzeugAusfuehrer + ?Sized>(
    spez: &ProviderLaufSpez,
    session_id: &str,
    ziel_ausgaben: &[String],
    geschriebene_pfade: &HashSet<String>,
    message: &Value,
    abgeschnitten: bool,
    hat_markup_fehler: bool,
    werkzeug: &mut W,
    nachrichten: &mut Vec<Value>,
    runde: usize,
    ausgabe_korrekturen: &mut usize,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
) -> Result<(Option<String>, Option<bool>), ProviderFehler> {
    if !spez.profil.kompakt_werkzeuge
        || abgeschnitten
        || hat_markup_fehler
        || !spez.zugriff.schreibt()
        || ziel_ausgaben.is_empty()
    {
        return Ok((None, None));
    }
    let frist = Duration::from_secs(5).min(restzeit(abbruch, frist_ende)?);
    let fehlend =
        pruefe_fehlende_ausgaben(ziel_ausgaben, geschriebene_pfade, werkzeug, frist, abbruch);
    if fehlend.is_empty() {
        return Ok((None, None));
    }
    let liste = fehlend.join(", ");
    if *ausgabe_korrekturen < 1 && runde + 1 < spez.max_runden {
        *ausgabe_korrekturen += 1;
        nachrichten.push(assistent_nachricht(&spez.profil, message));
        nachrichten.push(json!({
            "role": "user",
            "content": format!(
                "[HARNESS VERIFICATION: Requested output file(s) do not exist in the working copy yet: {liste}. Create them now using your available tools, or clearly explain why they cannot be created.]"
            ),
        }));
        speichere_sitzung(spez, session_id, nachrichten)?;
        return Ok((None, Some(true)));
    }
    Ok((
        Some(format!(
            "\n\n---\n[Kalnor verification warning: Requested output file(s) were not found in the working copy: {liste}.]"
        )),
        Some(false),
    ))
}

#[allow(clippy::too_many_arguments)]
fn schliesse_textrunde<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    session_id: &str,
    nachrichten: &mut Vec<Value>,
    message: &Value,
    abgeschnitten: bool,
    markup_grund: Option<String>,
    runde: usize,
    rettungen: usize,
    warnung: Option<&str>,
) -> Result<SchleifenEnde, ProviderFehler> {
    let mut text = inhalt_fuer_assistent_text(&spez.profil, message);
    if let Some(hinweis) = warnung {
        text.push_str(hinweis);
    }
    haenge_an(
        lauf,
        &spez.run_id,
        &spez.actor_id,
        Payload::AssistantText(AssistentText {
            text,
            partial: None,
        }),
    )?;
    nachrichten.push(assistent_nachricht(&spez.profil, message));
    speichere_sitzung(spez, session_id, nachrichten)?;
    // Abgeschnittene Schlussantwort: kein erfolgreicher Lauf.
    if abgeschnitten {
        return Err(ProviderFehler::AusgabeAbgeschnitten);
    }
    if let Some(grund) = markup_grund {
        return Ok(SchleifenEnde::MarkupUnbrauchbar {
            runden: runde + 1,
            rettungen,
            grund,
        });
    }
    Ok(SchleifenEnde::Fertig {
        runden: runde + 1,
        rettungen,
    })
}

fn pruefe_und_bereinige_tool_calls(
    tool_calls: &[Value],
    message: &mut Value,
) -> (Vec<Result<Value, String>>, bool, bool) {
    let pruefungen: Vec<Result<Value, String>> =
        tool_calls.iter().map(pruefe_werkzeug_argumente).collect();
    let mut hat_ungueltiges_json = false;
    let mut hat_gueltigen_aufruf = false;
    for (index, pruefung) in pruefungen.iter().enumerate() {
        match pruefung {
            Ok(_) => hat_gueltigen_aufruf = true,
            Err(_) => {
                hat_ungueltiges_json = true;
                // Ungueltiges oder abgeschnittenes Argument-JSON in der Assistenten-Nachricht
                // immer durch `"{}"` ersetzen, damit Folge-Requests syntaktisch gueltig bleiben.
                if let Some(liste) = message.get_mut("tool_calls").and_then(Value::as_array_mut)
                    && let Some(aufruf) = liste.get_mut(index)
                    && let Some(f) = aufruf.get_mut("function")
                {
                    f["arguments"] = json!("{}");
                }
            }
        }
    }
    // Auch im Anthropic-Messages-Pfad darf `tool_use.input` im Verlauf nie ein Nicht-Objekt
    // bleiben, da `anfrage_umsetzen` bevorzugt `anthropic_content` sendet.
    if let Some(bloecke) = message
        .get_mut("anthropic_content")
        .and_then(Value::as_array_mut)
    {
        for block in bloecke {
            if block.get("type").and_then(Value::as_str) == Some("tool_use")
                && !block.get("input").is_some_and(Value::is_object)
            {
                block["input"] = json!({});
            }
        }
    }
    (pruefungen, hat_ungueltiges_json, hat_gueltigen_aufruf)
}

fn pruefe_antwort_kopf<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    antwort: &crate::client::ApiAntwort,
    strom_fehler: Option<ProviderFehler>,
    dauer_start: Instant,
    nachrichten: &mut Vec<Value>,
) -> Result<(Value, bool), ProviderFehler> {
    let duration_ms = u64::try_from(dauer_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Some(fehler) = strom_fehler {
        strom_fehler_verbuchen(lauf, spez, antwort, duration_ms, nachrichten)?;
        return Err(fehler);
    }
    let (message, usage, modell, id) = zerlege_antwort(antwort);
    verbuche_usage(lauf, spez, &usage, modell, id, duration_ms)?;
    if ist_inhaltsfilter(antwort) {
        return Err(inhaltsfilter_fehler(antwort));
    }
    let finish = antwort
        .koerper
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if finish == "context_length_exceeded" {
        return Err(ProviderFehler::Http {
            status: antwort.status,
            code: Some("model_context_window_exceeded".to_owned()),
            detail: "model_context_window_exceeded".to_owned(),
            klasse: FehlerKlasse::ContextLength,
            retry_after: None,
        });
    }
    let abgeschnitten = finish == "length";
    let Some(message) = message else {
        return Err(ProviderFehler::Http {
            status: antwort.status,
            code: antwort.fehler_code.clone(),
            detail: "response missing choices[0].message".to_owned(),
            klasse: FehlerKlasse::Other,
            retry_after: None,
        });
    };
    Ok((message, abgeschnitten))
}

fn melde_ungueltiges_json<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    tools: &Value,
    call_id: &str,
    name: &str,
    json_fehler: &str,
    nachrichten: &mut Vec<Value>,
) -> Result<String, ProviderFehler> {
    let meldung = ungueltiges_json_meldung(tools, name, json_fehler);
    haenge_an(
        lauf,
        &spez.run_id,
        &spez.actor_id,
        Payload::ToolResult(EreignisWerkzeugErgebnis {
            call_id: call_id.to_owned(),
            output: meldung.clone(),
            is_error: Wert::Bekannt(true),
            exit_code: Wert::Unbekannt,
            images: Vec::new(),
        }),
    )?;
    nachrichten.push(werkzeug_nachricht(
        &spez.profil,
        call_id,
        name,
        &meldung,
        true,
    ));
    Ok(meldung)
}

#[allow(clippy::too_many_arguments)]
fn werkzeug_aufruf_ausfuehren<L, W>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    tools: &Value,
    aufruf: &Value,
    pruefung: &Result<Value, String>,
    abgeschnitten: bool,
    werkzeug: &mut W,
    arbeitsplan: &mut Arbeitsplan,
    spill_speicher: &mut SpillSpeicher,
    geschriebene_pfade: &mut HashSet<String>,
    nachrichten: &mut Vec<Value>,
    start: Instant,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    erweiterungs_abbruch: Option<&Abbruch>,
) -> Result<(String, Value, Option<String>), ProviderFehler>
where
    L: LaufSpeicher + ?Sized,
    W: WerkzeugAusfuehrer + ?Sized,
{
    restzeit(abbruch, frist_ende)?;
    let call_id = aufruf
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = aufruf
        .pointer("/function/name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let argumente = match pruefung {
        Ok(argumente) => argumente.clone(),
        Err(_) => json!({}),
    };
    haenge_an(
        lauf,
        &spez.run_id,
        &spez.actor_id,
        Payload::ToolCall(WerkzeugAufruf {
            call_id: call_id.clone(),
            name: name.clone(),
            input: argumente.clone(),
        }),
    )?;

    if !abgeschnitten && let Err(json_fehler) = pruefung {
        let meldung =
            melde_ungueltiges_json(lauf, spez, tools, &call_id, &name, json_fehler, nachrichten)?;
        return Ok((name, argumente, Some(meldung)));
    }

    // Auch nach dem Ledger-Schreiben vor lokalen Werkzeugen pruefen.
    restzeit(abbruch, frist_ende)?;
    let erweiterung = spez.erweiterung.as_ref().filter(|e| e.gehoert(&name));
    let mut ergebnis = werkzeug_ergebnis_ermitteln(
        lauf,
        spez,
        tools,
        &call_id,
        &name,
        &argumente,
        abgeschnitten,
        werkzeug,
        arbeitsplan,
        spill_speicher,
        erweiterung,
        start,
        abbruch,
        frist_ende,
        erweiterungs_abbruch,
    )?;
    if ergebnis.fehler.is_none()
        && matches!(name.as_str(), "write_file" | "replace_file")
        && let Some(pfad) = argumente.get("path").and_then(Value::as_str)
    {
        geschriebene_pfade.insert(normalisiere_relativ(pfad));
    }
    spill_auf_ergebnis_anwenden(spill_speicher, &name, erweiterung.is_some(), &mut ergebnis);
    let (is_error, exit_code, output) = match &ergebnis.fehler {
        Some(fehler) => (
            Wert::Bekannt(true),
            Wert::Bekannt(ergebnis.exit_code.unwrap_or(1)),
            fehler.clone(),
        ),
        None => (
            Wert::Bekannt(false),
            Wert::Bekannt(0_i64),
            ergebnis.inhalt.clone(),
        ),
    };
    let fuer_modell = match &ergebnis.fehler {
        Some(fehler) => format!("Error: {fehler}"),
        None => ergebnis.inhalt.clone(),
    };
    haenge_an(
        lauf,
        &spez.run_id,
        &spez.actor_id,
        Payload::ToolResult(EreignisWerkzeugErgebnis {
            call_id: call_id.clone(),
            output,
            is_error,
            exit_code,
            images: Vec::new(),
        }),
    )?;
    nachrichten.push(werkzeug_nachricht(
        &spez.profil,
        &call_id,
        &name,
        &fuer_modell,
        ergebnis.fehler.is_some(),
    ));
    Ok((name, argumente, ergebnis.fehler))
}

#[allow(clippy::too_many_arguments)]
fn werkzeug_ergebnis_ermitteln<L, W>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    tools: &Value,
    call_id: &str,
    name: &str,
    argumente: &Value,
    abgeschnitten: bool,
    werkzeug: &mut W,
    arbeitsplan: &mut Arbeitsplan,
    spill_speicher: &mut SpillSpeicher,
    erweiterung: Option<&Arc<dyn crate::erweiterung::LaufErweiterung>>,
    start: Instant,
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    erweiterungs_abbruch: Option<&Abbruch>,
) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler>
where
    L: LaufSpeicher + ?Sized,
    W: WerkzeugAusfuehrer + ?Sized,
{
    let spill_ergebnis = if !abgeschnitten
        && spez.zugriff != Zugriff::Kein
        && name == "read_file"
        && let Some(pfad) = argumente.get("path").and_then(Value::as_str)
    {
        spill_speicher.lese_datei(
            pfad,
            argumente.get("offset").and_then(Value::as_u64),
            argumente.get("limit").and_then(Value::as_u64),
            argumente.get("line_numbers").and_then(Value::as_bool),
        )
    } else {
        None
    };
    if abgeschnitten {
        return Ok(crate::werkzeug_kind::WerkzeugErgebnis {
            inhalt: String::new(),
            fehler: Some(ABGESCHNITTEN_ERGEBNIS.to_owned()),
            exit_code: None,
        });
    }
    if spez.zugriff == Zugriff::Kein {
        return Ok(crate::werkzeug_kind::WerkzeugErgebnis {
            inhalt: String::new(),
            fehler: Some("No tools available at this access level (none).".to_owned()),
            exit_code: None,
        });
    }
    if let Some(gelesen) = spill_ergebnis {
        return Ok(match gelesen {
            Ok(inhalt) => crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt,
                fehler: None,
                exit_code: None,
            },
            Err(fehler) => crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt: String::new(),
                fehler: Some(fehler),
                exit_code: Some(1),
            },
        });
    }
    if name == WERKZEUG_UPDATE_PLAN {
        return Ok(match arbeitsplan.aktualisieren(argumente) {
            Ok(ausgabe) => crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt: ausgabe,
                fehler: None,
                exit_code: None,
            },
            Err(fehler) => crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt: String::new(),
                fehler: Some(fehler),
                exit_code: Some(1),
            },
        });
    }
    if let Some(erweiterung) = erweiterung {
        let entscheidung = match erweiterung.freigabe_mit_argumenten(name, argumente) {
            Some((server, tool)) => {
                freigabe_einholen(
                    lauf, spez, start, abbruch, call_id, &server, &tool, argumente,
                )?
                .0
            }
            None => FreigabeEntscheidung::Allow,
        };
        restzeit(abbruch, frist_ende)?;
        return Ok(match entscheidung {
            FreigabeEntscheidung::Allow => {
                erweiterung.ausfuehren(name, argumente, erweiterungs_abbruch.unwrap_or(abbruch))
            }
            FreigabeEntscheidung::Deny => crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt: String::new(),
                fehler: Some("Approval denied: the call was not executed.".to_owned()),
                exit_code: None,
            },
        });
    }
    let erlaubte = erlaubte_werkzeug_namen(tools);
    if name != crate::werkzeug::DIAGNOSE_NETZ && !erlaubte.iter().any(|n| n == name) {
        return Ok(crate::werkzeug_kind::WerkzeugErgebnis {
            inhalt: String::new(),
            fehler: Some(unbekanntes_werkzeug_fehler(name, tools, spez.zugriff)),
            exit_code: Some(1),
        });
    }
    let frist = werkzeug_frist(name, argumente).min(restzeit(abbruch, frist_ende)?);
    werkzeug
        .ausfuehren(name, argumente, frist, abbruch)
        .map_err(|fehler| restzeit(abbruch, frist_ende).err().unwrap_or(fehler))
}

fn spill_auf_ergebnis_anwenden(
    spill_speicher: &mut SpillSpeicher,
    name: &str,
    ist_erweiterung: bool,
    ergebnis: &mut crate::werkzeug_kind::WerkzeugErgebnis,
) {
    if !ist_spill_werkzeug(name, ist_erweiterung) {
        return;
    }
    match &ergebnis.fehler {
        Some(fehler) => {
            if let Some(kompakt) =
                spill_speicher.verarbeite_ausgabe(name, fehler, ergebnis.exit_code)
            {
                ergebnis.fehler = Some(kompakt);
            }
        }
        None => {
            if let Some(kompakt) =
                spill_speicher.verarbeite_ausgabe(name, &ergebnis.inhalt, Some(0))
            {
                ergebnis.inhalt = kompakt;
            }
        }
    }
}

/// Haengt ein Ereignis an und wechselt in derselben Transaktion den Zustand.
fn uebergang_mit_ereignis<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    nach: &str,
    payload: Payload,
) -> Result<(), ProviderFehler> {
    let zustand = lauf.zustand(&spez.run_id)?;
    lauf.uebergang_mit_ereignis(
        &spez.run_id,
        nach,
        zustand.revision,
        spez.lease_epoche,
        &spez.owner,
        &NeuesEreignis {
            schema_version: 0,
            ts: jetzt_ts(),
            actor_id: spez.actor_id.clone(),
            payload,
        },
    )
    .map_err(|fehler| ProviderFehler::Ledger(fehler.to_string()))?;
    Ok(())
}

/// Speichert den Nachrichtenverlauf der Unterhaltung; ohne Verzeichnis
/// (Tests) ist der Aufruf ein No-Op.
fn speichere_sitzung(
    spez: &ProviderLaufSpez,
    session_id: &str,
    nachrichten: &[Value],
) -> Result<(), ProviderFehler> {
    let Some(verzeichnis) = &spez.sitzungs_verzeichnis else {
        return Ok(());
    };
    sitzung_speichern(
        verzeichnis,
        session_id,
        &SessionVerlauf {
            anbieter: spez.profil.name.clone(),
            modell: spez.profil.modell.clone(),
            nachrichten: nachrichten.to_vec(),
        },
    )
}

pub(super) fn haenge_an<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    run_id: &RunId,
    actor_id: &str,
    payload: Payload,
) -> Result<(), ProviderFehler> {
    lauf.anhaengen(
        run_id,
        &NeuesEreignis {
            schema_version: 0,
            ts: jetzt_ts(),
            actor_id: actor_id.to_owned(),
            payload,
        },
    )?;
    Ok(())
}

/// Aktueller Zeitstempel als RFC 3339 UTC.
#[must_use]
pub fn jetzt_ts() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_owned())
}

/// Hilfs-Erweiterung: waehlt den bekannten Wert, sonst den Ersatz.
pub(super) trait WertOder<T> {
    fn bekannt_or(self, ersatz: Wert<T>) -> Wert<T>;
}

impl<T> WertOder<T> for Wert<T> {
    fn bekannt_or(self, ersatz: Wert<T>) -> Wert<T> {
        if self.ist_bekannt() { self } else { ersatz }
    }
}
