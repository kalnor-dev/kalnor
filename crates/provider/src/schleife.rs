//! Werkzeugschleife und Lauf-Ablauf des Provider-Adapters.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use kalnor_lebenszyklus::Ablaeufe;
use kalnor_ledger::{LaufErgebnis, LaufSpeicher};
use kalnor_protokoll::FreigabeEntscheidung;
use kalnor_protokoll::ereignis::{
    AssistentText, FreigabeAngefragt, FreigabeEntschieden, LaufBeendet, LaufEndStatus,
    LaufGestartet, Nutzung, WerkzeugAufruf, WerkzeugErgebnis as EreignisWerkzeugErgebnis,
};
use kalnor_protokoll::{FehlerKlasse, NeuesEreignis, Payload, RunId, Wert};
use kalnor_runner::Abbruch;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::anzeige::AnzeigeStrom;
use crate::client::{ApiAntwort, ChatTransport, StromAbschluss, StromEnde, StromEreignis};
use crate::erweiterung::LaufErweiterung;
use crate::fehler::ProviderFehler;
use crate::fehlerklasse;
use crate::freigabe::{self, FreigabeModus};
use crate::groesse::OBEN_GRENZE;
use crate::kontext::{
    Arbeitsplan, FestfahrWaechter, MAX_KOMPAKTIERUNGEN_PRO_LAUF, STANDARD_KONTEXT_FENSTER_TOKENS,
    SpillSpeicher, WERKZEUG_UPDATE_PLAN, braucht_proaktive_kompaktierung, kompaktiere_verlauf,
    kuerze_alte_werkzeugausgaben,
};
use crate::live::{self, LiveDatei};
use crate::profil::{
    AnbieterProfil, NAME_LOKAL, Protokoll, ReasoningRegel, TokenGrenzFeld, ToolMessageForm,
    UsageArt, Zugriff, anfrage_endpunkt,
};
use crate::rohstrom::ProviderRohstrom;
use crate::sitzung::{SessionVerlauf, session_id_neu, sitzung_speichern};
use crate::textaufruf::{self, Textaufrufe};
use crate::werkzeug::{ANTWORT_RESERVE_S, befehl_timeout_s};
use base64::Engine as _;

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
    pub mcp: Vec<String>,
    pub mcp_write: Vec<String>,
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
    pub mime: String,
    pub daten: Vec<u8>,
}

/// Spezifikation eines Provider-Laufs.
#[derive(Clone)]
pub struct ProviderLaufSpez {
    pub run_id: RunId,
    pub owner: String,
    pub lease_ms: u64,
    pub actor_id: String,
    pub prompt: String,
    pub profil: AnbieterProfil,
    pub schluessel: String,
    /// Das eigene kalnor-Binary; dient als Trampolin und Werkzeug-Ziel.
    pub programm: PathBuf,
    pub cgroup_wurzel: PathBuf,
    pub arbeitsverzeichnis: PathBuf,
    pub timeout: Option<Duration>,
    pub max_runden: usize,
    pub pid_datei: Option<PathBuf>,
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
            freigabe_frist: freigabe::FRIST_STANDARD,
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
        }
    }
}

/// Ergebnis eines abgeschlossenen Provider-Laufs.
#[derive(Debug, Clone)]
pub struct ProviderLaufErgebnis {
    pub beendet: LaufBeendet,
    pub lauf_ergebnis: LaufErgebnis,
}

/// Ein ausgefuehrtes Werkzeug; Implementierungen brauchen keine Sandbox
/// (Tests koennen eine Attrappe einsetzen).
pub trait WerkzeugAusfuehrer {
    /// Fuehrt ein Werkzeug aus und wartet hoechstens `frist`; ein gesetztes
    /// `abbruch` beendet das Warten mit `Abgebrochen`.
    fn ausfuehren(
        &mut self,
        name: &str,
        argumente: &Value,
        frist: Duration,
        abbruch: &Abbruch,
    ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler>;

    /// Beendet das Kind und raeumt auf; idempotent.
    fn beenden(&mut self, frist: Duration) -> Result<(), ProviderFehler>;

    /// Lauf-cgroup, der zusaetzliche Prozesse beitreten sollen; `None` ohne.
    fn cgroup_pfad(&self) -> Option<PathBuf> {
        None
    }
}

fn http_fehler(profil: &AnbieterProfil, antwort: &ApiAntwort) -> ProviderFehler {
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
fn modell_fehlt_antwort(profil: &AnbieterProfil, antwort: &ApiAntwort) -> bool {
    profil.name == NAME_LOKAL
        && (antwort.status == 404
            || antwort
                .fehler_text
                .to_ascii_lowercase()
                .contains("not found"))
}

/// Bewertung einer Antwort fuer die Wiederholung.
enum Bewertung {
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
fn bewerte_antwort(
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
fn restzeit(abbruch: &Abbruch, ende: Option<Instant>) -> Result<Duration, ProviderFehler> {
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
fn vor_anfrage(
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
fn rufe_mit_wiederholung<T>(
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
fn ist_wiederholbar(fehler: &ProviderFehler) -> bool {
    matches!(
        fehlerklasse::klasse_von(fehler),
        Some(FehlerKlasse::Overloaded | FehlerKlasse::RateLimited)
    ) && !matches!(fehler, ProviderFehler::Strom(grund) if grund == "ungueltig" || grund == "zu_gross")
}

/// Wiederholungsschleife fuer beliebige Anfragearten; `antwort_von` liefert die HTTP-Antwort
/// zur Bewertung. Ein Strom, der nach dem ersten Inhalt scheitert, kommt als `Ok` zurueck und
/// wird damit nie wiederholt.
fn wiederhole<R>(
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
fn strom_grund(fehler: &ProviderFehler) -> &'static str {
    match fehler {
        ProviderFehler::Abgebrochen | ProviderFehler::Zeitueberschritten => "abbruch",
        _ => "fehler",
    }
}

/// Antwort 400 oder 422 auf eine Anfrage mit `stream_options`: genau ein Versuch ohne das
/// Feld, unabhaengig vom Meldungstext (nicht jeder Server nennt das Feld; ein echter
/// Anfragefehler kostet so nur einen zweiten, ebenfalls abgelehnten Versuch).
fn lehnt_stream_options_ab(antwort: &ApiAntwort) -> bool {
    matches!(antwort.status, 400 | 422)
}

/// Sendet die Anfrage als Strom, mit denselben Wiederholungsregeln wie die fertige Antwort,
/// solange noch kein Inhalt kam. Ein Server, der `stream_options` ablehnt, bekommt genau
/// einen zweiten Versuch ohne das Feld (und fuer den Rest des Laufs keins mehr).
#[allow(clippy::too_many_arguments)]
fn rufe_strom<T>(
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
fn frage_unterbrechbar<T>(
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
                    "Transportfaden ohne Antwort beendet".to_owned(),
                ));
            }
        }
    }
}

/// Laenge der Pause vor Versuch `index + 2`: Basispause, durch `Retry-After` bis zur Grenze
/// des Profils verlaengert.
fn pause_dauer(index: usize, retry_after: Option<u64>, profil: &AnbieterProfil) -> Duration {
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
fn warte_pause(warte: Duration, abbruch: &Abbruch) -> bool {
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

/// Fuehrt einen Provider-Lauf aus: Lauf starten, Werkzeugschleife, atomar
/// abschliessen.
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
    // Eine gesetzte Ueberschreibung `KALNOR_PROVIDER_BASE_URL` gilt nur mit Loopback (E7).
    crate::profil::basis_url_ueberschreibung_pruefen()
        .map_err(|e| ProviderFehler::Bedienung(e.to_string()))?;
    // Sicherheitsgrenze: Klasse local geht nur an Loopback; vor jedem Lauf.
    if spez.profil.klasse == kalnor_sandbox::Vertraulichkeitsklasse::LocalOnly {
        crate::profil::loopback_url_pruefen(&spez.profil.base_url)
            .map_err(|e| ProviderFehler::NichtLoopback(e.to_string()))?;
    } else {
        // S1 auch vor dem Start: kein Lauf gegen eine Adresse, an die kein Schluessel darf.
        crate::profil::externe_url_pruefen(
            &spez.profil.base_url,
            spez.profil.auth.mit_schluessel(),
        )
        .map_err(|grund| ProviderFehler::Bedienung(format!("Anbieter-Adresse {grund}")))?;
    }
    let ablauf = Ablaeufe::neu(lauf.as_ref());
    let session_id = match &spez.sitzung {
        Some(sitzung) => sitzung.clone(),
        None => session_id_neu()?,
    };
    let mut spez_mit_session = spez.clone();
    spez_mit_session.session_id_aktuell = Some(session_id.clone());
    let spez = &spez_mit_session;
    let gestartet = LaufGestartet {
        backend: spez.profil.name.clone(),
        session_id: Wert::Bekannt(session_id.clone()),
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
    };
    let lease = ablauf.starten(
        &spez.run_id,
        &spez.owner,
        spez.lease_ms,
        &spez.actor_id,
        &jetzt_ts(),
        gestartet,
    )?;
    let mut spez_mit_session = spez_mit_session;
    spez_mit_session.lease_epoche = lease.epoche;
    let spez = &spez_mit_session;

    let renewer_lauf = Arc::clone(lauf);
    let (stop_sender, stop_empfaenger) = std::sync::mpsc::sync_channel::<()>(1);
    let erneuerer_intervall = Duration::from_millis((spez.lease_ms / 3).max(1));
    let verloren = Arc::new(AtomicBool::new(false));
    let renewer_abbruch = abbruch.clone();
    let renewer_verloren = Arc::clone(&verloren);
    let renewer_run_id = spez.run_id.clone();
    let renewer_owner = spez.owner.clone();
    let renewer_epoche = lease.epoche;
    let renewer_lease_ms = spez.lease_ms;
    let renewer = std::thread::spawn(move || {
        loop {
            match stop_empfaenger.recv_timeout(erneuerer_intervall) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let ablauf = Ablaeufe::neu(renewer_lauf.as_ref());
            if ablauf
                .lease_erneuern(
                    &renewer_run_id,
                    &renewer_owner,
                    renewer_epoche,
                    renewer_lease_ms,
                )
                .is_err()
            {
                renewer_verloren.store(true, Ordering::Relaxed);
                renewer_abbruch.ausloesen();
                break;
            }
        }
    });

    let start = Instant::now();
    let mut werkzeug = werkzeug_fabrik(spez);
    // Nach dem Start muss auch ein Eroeffnungsfehler den gemeinsamen
    // Aufraeum- und Abschlussweg durchlaufen, damit keine Lease offen bleibt.
    let mut rohstrom = spez
        .rohstrom_verzeichnis
        .as_deref()
        .map(|verzeichnis| ProviderRohstrom::oeffnen(verzeichnis, &spez.run_id))
        .transpose();

    let ende = match (&mut werkzeug, &mut rohstrom) {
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
                    lauf.as_ref(),
                    spez,
                    &session_id,
                    &transport,
                    werkzeug,
                    abbruch,
                    rohstrom,
                    start,
                ),
                Err(fehler) => Err(fehler),
            }
        }
        (Err(fehler), _) => Err(fehler.clone()),
        (_, Err(fehler)) => Err(ProviderFehler::Rohstrom(fehler.to_string())),
    };
    // Die Live-Datei ist fluechtig: der Text steht im Ledger.
    if let Some(wurzel) = &spez.live_wurzel {
        live::loeschen(wurzel, &spez.run_id);
    }
    // MCP-Server vor dem Werkzeug-Kind beenden: sie liegen in derselben
    // Lauf-cgroup, die das Kind am Ende entfernt.
    let erweiterung_beenden = match &spez.erweiterung {
        Some(erweiterung) => erweiterung.beenden(),
        None => Ok(()),
    };

    let beenden = match &mut werkzeug {
        Ok(werkzeug) => werkzeug.beenden(BEENDEN_FRIST),
        Err(_) => Ok(()),
    }
    .and(erweiterung_beenden);

    drop(stop_sender);
    let _ = renewer.join();
    if let Ok(Some(mut rohstrom)) = rohstrom {
        let _ = rohstrom.abschliessen();
    }

    if verloren.load(Ordering::Relaxed) {
        let beendet = laufbeendet_fehler(
            &ProviderFehler::Ledger("lease_verloren".to_owned()),
            &spez.profil,
        );
        let lauf_ergebnis = ablauf.abschliessen(
            &spez.run_id,
            &spez.owner,
            lease.epoche,
            &spez.actor_id,
            &jetzt_ts(),
            beendet.clone(),
        )?;
        return Ok(ProviderLaufErgebnis {
            beendet,
            lauf_ergebnis,
        });
    }

    let beendet = match ende {
        Ok(ende) => match beenden {
            Ok(()) => laufbeendet_erfolg(ende, &spez.profil),
            Err(fehler) => laufbeendet_fehler(&fehler, &spez.profil),
        },
        Err(fehler) => match beenden {
            Ok(()) => laufbeendet_fehler(&fehler, &spez.profil),
            // Auch nach einem Fehler: scheitert das Aufraeumen, muss es sichtbar sein.
            Err(aufraeumen) => {
                let mut ende = laufbeendet_fehler(&fehler, &spez.profil);
                let bisher = match &ende.detail {
                    Wert::Bekannt(text) => text.clone(),
                    _ => fehler.to_string(),
                };
                ende.detail =
                    Wert::Bekannt(format!("{bisher}; Aufräumen fehlgeschlagen: {aufraeumen}"));
                ende
            }
        },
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
    let ui_fuer_system = spez.ui_profil_in_system && !spez.prompt.contains("<<<BEGIN UI_PROFILE ");
    let mut system = system_nachricht(
        &spez.arbeitsverzeichnis,
        spez.zugriff,
        standards_fuer_system,
        ui_fuer_system,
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

fn user_nachricht(prompt: &str, bilder: &[BildEingabe]) -> Value {
    if bilder.is_empty() {
        return json!({"role": "user", "content": prompt});
    }
    let mut teile = Vec::with_capacity(bilder.len() + 1);
    for bild in bilder {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bild.daten);
        let url = format!("data:{};base64,{b64}", bild.mime);
        teile.push(json!({
            "type": "image_url",
            "image_url": {"url": url},
        }));
    }
    teile.push(json!({"type": "text", "text": prompt}));
    json!({"role": "user", "content": teile})
}

/// Maskierte Bild-Eintraege (`[bild:...]`) aus einer geladenen Session duerfen in einem
/// Folgeauftrag nicht als `image_url` an das Modell gehen, sondern als Text-Hinweis.
fn verlauf_maskierte_bilder_als_text(verlauf: &mut [Value]) {
    for nachricht in verlauf {
        let Some(teile) = nachricht.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for teil in teile {
            if teil.get("type").and_then(Value::as_str) == Some("image_url")
                && let Some(url) = teil.pointer("/image_url/url").and_then(Value::as_str)
                && !url.starts_with("data:")
            {
                let hinweis = url.to_owned();
                *teil = json!({"type": "text", "text": hinweis});
            }
        }
    }
}

/// Fehlertext fuer einen Werkzeugaufruf, dessen Antwort an der Ausgabegrenze abgeschnitten wurde.
const ABGESCHNITTEN_ERGEBNIS: &str = "Ausgabe abgeschnitten, bitte kürzer antworten";

/// Text, mit dem ein nie beantworteter Werkzeugaufruf im Verlauf abgeschlossen wird.
const ABGEBROCHEN_ERGEBNIS: &str =
    "abgebrochen: Der Lauf endete, bevor das Werkzeug ein Ergebnis lieferte.";

/// Schliesst Werkzeugaufrufe der letzten Assistenten-Nachricht ohne Ergebnis
/// mit einem Ergebnis "abgebrochen" ab; die API der Anbieter lehnt einen
/// Verlauf mit offenen Aufrufen sonst ab.
fn schliesse_offene_aufrufe(profil: &AnbieterProfil, nachrichten: &mut Vec<Value>) {
    let Some(index) = nachrichten
        .iter()
        .rposition(|nachricht| nachricht.get("role").and_then(Value::as_str) == Some("assistant"))
    else {
        return;
    };
    let aufrufe = nachrichten[index]
        .get("tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let beantwortet: Vec<String> = nachrichten[index + 1..]
        .iter()
        .filter(|nachricht| nachricht.get("role").and_then(Value::as_str) == Some("tool"))
        .filter_map(|nachricht| nachricht.get("tool_call_id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    for aufruf in &aufrufe {
        let call_id = aufruf.get("id").and_then(Value::as_str).unwrap_or_default();
        if beantwortet.iter().any(|id| id == call_id) {
            continue;
        }
        let name = aufruf
            .pointer("/function/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        nachrichten.push(werkzeug_nachricht(
            profil,
            call_id,
            name,
            ABGEBROCHEN_ERGEBNIS,
            true,
        ));
    }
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
    let spill_ordner = spez
        .daten_wurzel
        .as_ref()
        .map_or_else(
            || std::env::temp_dir().join("kalnor-spill"),
            |wurzel| wurzel.join("spill"),
        )
        .join(spez.run_id.as_str());
    let mut spill_speicher = SpillSpeicher::neu(spill_ordner);

    // Strom: Anzeige-Pfad (Live-Datei, Filter, Rohstrom-Diagnose) nur fuer Stromlaeufe.
    let mut anzeige = spez.strom.then(|| {
        let live = spez
            .live_wurzel
            .as_deref()
            .and_then(|wurzel| LiveDatei::oeffnen(wurzel, &spez.run_id).ok());
        AnzeigeStrom::neu(
            live,
            spez.profil.text_toolcall_rettung && spez.zugriff != Zugriff::Kein,
        )
    });
    let mut ohne_usage_option = false;
    let mut rettungen = 0_usize;
    let mut ungueltige_json_runden = 0_usize;
    let mut arbeitsplan = Arbeitsplan::default();
    let mut festfahr_waechter = FestfahrWaechter::default();
    let mut anzahl_kompaktierungen = 0_usize;
    let mut runde = 0_usize;
    let frist_ende = spez
        .timeout
        .map(|timeout| {
            start.checked_add(timeout).ok_or_else(|| {
                ProviderFehler::Bedienung("Zeitlimit außerhalb des gültigen Bereichs".to_owned())
            })
        })
        .transpose()?;
    let erweiterungs_abbruch = frist_ende.map(|ende| abbruch.mit_frist(ende));
    while runde < spez.max_runden {
        restzeit(abbruch, frist_ende)?;

        // Kontext-Hygiene vor der Anfrage: zuerst Tier-1-Hysterese-Pruning
        // (High-Watermark 75% -> Batch-Prune auf Low-Watermark 50% des effektiven Budgets),
        // danach bei >=85% (und >=6 Runden) strukturierte Tier-2-Kompaktierung.
        let _ = kuerze_alte_werkzeugausgaben(nachrichten, spez.kontext_fenster_tokens);
        if braucht_proaktive_kompaktierung(
            nachrichten,
            spez.kontext_fenster_tokens,
            anzahl_kompaktierungen,
        ) && kompaktiere_verlauf(nachrichten, &spez.prompt, &arbeitsplan, runde, false)
        {
            anzahl_kompaktierungen += 1;
            let _ = speichere_sitzung(spez, session_id, nachrichten);
        }

        let koerper = anfrage_koerper(
            &spez.profil,
            nachrichten,
            &tools,
            spez.strom.then_some(!ohne_usage_option),
        );
        if let Some(rohstrom) = rohstrom {
            rohstrom.zeile(&json!({"direction":"request","content": koerper}))?;
        }
        let dauer_start = Instant::now();
        let mut strom_fehler: Option<ProviderFehler> = None;
        let anfrage_ergebnis = if let Some(anzeige) = anzeige.as_mut() {
            anzeige.start();
            match rufe_strom(
                transport.as_ref(),
                spez,
                &url,
                &koerper,
                abbruch,
                frist_ende,
                anzeige,
                rohstrom,
                &mut ohne_usage_option,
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
                        if let Some((text, ereignisse)) = anzeige.chunk_nehmen(true) {
                            rohstrom.zeile(
                                &json!({"direction":"chunk","text": text,"events": ereignisse}),
                            )?;
                        }
                        let zeile = if abschluss.rahmen == 0
                            && matches!(abschluss.ende, StromEnde::Regulaer)
                        {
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
                        rohstrom.zeile(&zeile)?;
                        rohstrom.leeren()?;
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
            }
        } else {
            // Antwortfrist oder abgerissene Antwort einer Anfrage ohne Strom (Anthropic): die
            // Generierung kann gelaufen und berechnet sein. Das Ledger bekommt dafuer ein
            // `usage` mit unbekannten Zaehlern (der Anbieter nennt nichts); der Fehler selbst
            // wird nach den Regeln der Klasse wiederholt, soweit die Restzeit es erlaubt.
            let mut fehlversuch = |fehler: &ProviderFehler| {
                if spez.profil.protokoll == Protokoll::AnthropicMessages
                    && match fehler {
                        ProviderFehler::Netzwerk(text) => {
                            !text.starts_with(crate::client::VERBINDUNG)
                        }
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
            match rufe_mit_wiederholung(
                transport,
                spez,
                &url,
                &koerper,
                abbruch,
                frist_ende,
                &mut fehlversuch,
            ) {
                Ok(antwort) => {
                    if let Some(rohstrom) = rohstrom {
                        rohstrom
                            .zeile(&json!({"direction":"response","content": antwort.koerper}))?;
                    }
                    Ok(antwort)
                }
                Err(fehler) => Err(fehler),
            }
        };
        let antwort = match anfrage_ergebnis {
            Ok(antwort) => antwort,
            Err(fehler) => {
                if matches!(
                    &fehler,
                    ProviderFehler::Http {
                        klasse: FehlerKlasse::ContextLength,
                        ..
                    }
                ) && anzahl_kompaktierungen < MAX_KOMPAKTIERUNGEN_PRO_LAUF
                    && kompaktiere_verlauf(nachrichten, &spez.prompt, &arbeitsplan, runde, true)
                {
                    anzahl_kompaktierungen += 1;
                    let _ = speichere_sitzung(spez, session_id, nachrichten);
                    continue;
                }
                return Err(fehler);
            }
        };
        let duration_ms = u64::try_from(dauer_start.elapsed().as_millis()).unwrap_or(u64::MAX);

        // Fehler oder Abbruch nach dem ersten Inhalt: `usage` mit unbekannten Zaehlern und
        // bekannter Dauer, der sichtbare Teiltext als `assistant_text` mit `partial: true`
        // (contract 0.25.0; das Ledger schwaerzt Geheimnisse beim Anhaengen) und in die
        // Sitzungsdatei; angefangene Werkzeugaufrufe werden verworfen.
        if let Some(fehler) = strom_fehler {
            let (message, _usage, modell, id) = zerlege_antwort(&antwort);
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
                let sichtbar = inhalt_fuer_assistent_text(
                    &spez.profil,
                    &json!({"role":"assistant","content": teil}),
                );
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
            return Err(fehler);
        }

        let (message, usage, modell, id) = zerlege_antwort(&antwort);
        let zaehler = tokenzaehler(&spez.profil, &usage);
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
            raw: usage,
            duration_ms: Some(Wert::Bekannt(duration_ms)),
        };
        // Kosten zuerst verbuchen: auch eine Antwort ohne Nachricht hat Tokens verbraucht.
        haenge_an(lauf, &spez.run_id, &spez.actor_id, Payload::Usage(nutzung))?;
        if ist_inhaltsfilter(&antwort) {
            return Err(inhaltsfilter_fehler(&antwort));
        }
        let finish = antwort
            .koerper
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // Der Anbieter meldet, dass die Antwort das Kontextfenster gefuellt hat.
        if finish == "context_length_exceeded" {
            return Err(ProviderFehler::Http {
                status: antwort.status,
                code: Some("model_context_window_exceeded".to_owned()),
                detail: "model_context_window_exceeded".to_owned(),
                klasse: FehlerKlasse::ContextLength,
                retry_after: None,
            });
        }
        // `length`: die Ausgabegrenze hat die Antwort abgeschnitten (beide Protokolle).
        let abgeschnitten = finish == "length";
        let Some(mut message) = message else {
            return Err(ProviderFehler::Http {
                status: antwort.status,
                code: antwort.fehler_code.clone(),
                detail: "Antwort ohne choices[0].message".to_owned(),
                klasse: FehlerKlasse::Other,
                retry_after: None,
            });
        };

        let mut tool_calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut markup_grund = None;
        // Rettung nur ohne strukturierte tool_calls und nur, wenn Werkzeuge angeboten wurden.
        if tool_calls.is_empty()
            && spez.profil.text_toolcall_rettung
            && spez.zugriff != Zugriff::Kein
        {
            let text = inhalt_ohne_think(&message);
            match textaufruf::auswerten(&text, &tools) {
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
                    rettungen += tool_calls.len();
                    message["content"] = json!(text);
                    message["tool_calls"] = Value::Array(tool_calls.clone());
                }
            }
        }
        if tool_calls.is_empty() {
            let text = inhalt_fuer_assistent_text(&spez.profil, &message);
            haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::AssistantText(AssistentText {
                    text,
                    partial: None,
                }),
            )?;
            nachrichten.push(assistent_nachricht(&spez.profil, &message));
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
            return Ok(SchleifenEnde::Fertig {
                runden: runde + 1,
                rettungen,
            });
        }

        // Begleittext einer Werkzeugrunde ("Ich lese jetzt ...") gehoert ins
        // Ledger, und zwar vor die zugehoerigen tool_call-Ereignisse.
        let begleittext = inhalt_fuer_assistent_text(&spez.profil, &message);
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
        nachrichten.push(assistent_nachricht(&spez.profil, &message));
        let mut runden_ergebnisse: Vec<(String, Value, Option<String>)> = Vec::new();
        for (aufruf, pruefung) in tool_calls.iter().zip(&pruefungen) {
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
                let meldung = ungueltiges_json_meldung(&tools, &name, json_fehler);
                haenge_an(
                    lauf,
                    &spez.run_id,
                    &spez.actor_id,
                    Payload::ToolResult(EreignisWerkzeugErgebnis {
                        call_id: call_id.clone(),
                        output: meldung.clone(),
                        is_error: Wert::Bekannt(true),
                        exit_code: Wert::Unbekannt,
                        images: Vec::new(),
                    }),
                )?;
                nachrichten.push(werkzeug_nachricht(
                    &spez.profil,
                    &call_id,
                    &name,
                    &meldung,
                    true,
                ));
                runden_ergebnisse.push((name, argumente, Some(meldung)));
                continue;
            }

            // Auch nach dem Ledger-Schreiben vor lokalen Werkzeugen pruefen.
            restzeit(abbruch, frist_ende)?;
            let erweiterung = spez.erweiterung.as_ref().filter(|e| e.gehoert(&name));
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
            let ergebnis = if abgeschnitten {
                // Der Aufruf kam abgeschnitten an und wird nicht ausgefuehrt; das Modell
                // bekommt ein Fehlerergebnis und die Runde geht weiter (append-only).
                crate::werkzeug_kind::WerkzeugErgebnis {
                    inhalt: String::new(),
                    fehler: Some(ABGESCHNITTEN_ERGEBNIS.to_owned()),
                    exit_code: None,
                }
            } else if spez.zugriff == Zugriff::Kein {
                // Das Modell darf hier keine Werkzeuge aufrufen; ein erfundener Aufruf
                // wird abgewiesen, ohne etwas zu starten.
                crate::werkzeug_kind::WerkzeugErgebnis {
                    inhalt: String::new(),
                    fehler: Some("Keine Werkzeuge in dieser Zugriffsstufe (none).".to_owned()),
                    exit_code: None,
                }
            } else if let Some(gelesen) = spill_ergebnis {
                match gelesen {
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
                }
            } else if name == WERKZEUG_UPDATE_PLAN {
                match arbeitsplan.aktualisieren(&argumente) {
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
                }
            } else if let Some(erweiterung) = erweiterung {
                let entscheidung = match erweiterung.freigabe_mit_argumenten(&name, &argumente) {
                    Some((server, tool)) => {
                        freigabe_einholen(
                            lauf, spez, start, abbruch, &call_id, &server, &tool, &argumente,
                        )?
                        .0
                    }
                    None => FreigabeEntscheidung::Allow,
                };
                restzeit(abbruch, frist_ende)?;
                match entscheidung {
                    FreigabeEntscheidung::Allow => erweiterung.ausfuehren(
                        &name,
                        &argumente,
                        erweiterungs_abbruch.as_ref().unwrap_or(abbruch),
                    ),
                    FreigabeEntscheidung::Deny => crate::werkzeug_kind::WerkzeugErgebnis {
                        inhalt: String::new(),
                        fehler: Some(
                            "Freigabe abgelehnt: der Aufruf wurde nicht ausgeführt.".to_owned(),
                        ),
                        exit_code: None,
                    },
                }
            } else {
                let frist = werkzeug_frist(&name, &argumente).min(restzeit(abbruch, frist_ende)?);
                werkzeug
                    .ausfuehren(&name, &argumente, frist, abbruch)
                    .map_err(|fehler| {
                        // Die kuerzere Laufgrenze hat Vorrang vor einer fehlenden Kind-Antwort.
                        restzeit(abbruch, frist_ende).err().unwrap_or(fehler)
                    })?
            };
            let soll_spillen = ist_spill_werkzeug(&name, erweiterung.is_some());
            let mut ergebnis = ergebnis;
            if soll_spillen {
                match &ergebnis.fehler {
                    Some(fehler) => {
                        if let Some(kompakt) =
                            spill_speicher.verarbeite_ausgabe(&name, fehler, ergebnis.exit_code)
                        {
                            ergebnis.fehler = Some(kompakt);
                        }
                    }
                    None => {
                        if let Some(kompakt) =
                            spill_speicher.verarbeite_ausgabe(&name, &ergebnis.inhalt, Some(0))
                        {
                            ergebnis.inhalt = kompakt;
                        }
                    }
                }
            }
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
            // Das Modell bekommt denselben Text wie das Ledger. Bei einem
            // Fehler ist das die Fehlermeldung (mit Kennzeichnung), sonst
            // koennte es den Fehlschlag nicht erkennen und korrigieren.
            let fuer_modell = match &ergebnis.fehler {
                Some(fehler) => format!("Fehler: {fehler}"),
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
            runden_ergebnisse.push((name, argumente, ergebnis.fehler));
        }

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
                "content": "[HARNESS-HINWEIS: Nur noch 1 Werkzeug-Runde verbleibend. Schließe die laufende Arbeit ab oder gib eine knappe Zusammenfassung des erreichten Stands und offener Punkte.]",
            }));
        }

        // Verlauf nach jeder Modellrunde sichern, damit ein Absturz oder
        // Abbruch in der naechsten Runde nichts davon verliert.
        speichere_sitzung(spez, session_id, nachrichten)?;
        if !abgeschnitten && hat_ungueltiges_json && !hat_gueltigen_aufruf {
            ungueltige_json_runden += 1;
            if ungueltige_json_runden >= 3 {
                return Err(ProviderFehler::Werkzeug(
                    "ungueltiges_argument_json".to_owned(),
                ));
            }
        } else {
            ungueltige_json_runden = 0;
        }
        runde += 1;
    }

    Err(ProviderFehler::MaxRunden)
}

/// Rendert die vollstaendige TTY-Anfrage als sichere JSON-Zeilen. Auch Namen
/// kommen vom Server. Externe Entscheider lesen die Argumente aus dem Ledger.
fn freigabe_text(
    run_id: &RunId,
    approval_id: &str,
    server: &str,
    tool: &str,
    argumente: Option<&Value>,
) -> Result<String, ProviderFehler> {
    let server = freigabe::json_zeile(server)?;
    let tool = freigabe::json_zeile(tool)?;
    let kopf = format!(
        "approval: {run_id} {approval_id} {server} {tool}\nFreigabe nötig: {server} / {tool}"
    );
    let befehl = format!("kalnor approve {run_id} {approval_id} --allow|--deny");
    match argumente {
        Some(wert) => {
            let json = freigabe::json_zeile(wert)?;
            Ok(format!(
                "{kopf}\nArgumente: {json}\nErlauben? [j/N] (oder: {befehl})"
            ))
        }
        None => Ok(format!("{kopf}; entscheiden mit: {befehl}")),
    }
}

/// Holt die Freigabe fuer einen Aufruf ein: `approval_requested` mit dem
/// Uebergang nach `waiting_input`, Warten auf die Entscheidung (Terminal oder
/// extern, Frist), dann `approval_decided` mit dem Uebergang zurueck nach
/// `running`. Nach Fristablauf gilt der Aufruf als abgelehnt. Abbruch und
/// Laufzeitgrenze beenden das Warten mit dem jeweiligen Fehler.
#[allow(clippy::too_many_arguments)]
fn freigabe_einholen<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    start: Instant,
    abbruch: &Abbruch,
    call_id: &str,
    server: &str,
    tool: &str,
    argumente: &Value,
) -> Result<(FreigabeEntscheidung, String), ProviderFehler> {
    let approval_id = freigabe::neue_id()?;
    let angefragt = FreigabeAngefragt {
        approval_id: approval_id.clone(),
        call_id: call_id.to_owned(),
        server: server.to_owned(),
        tool: tool.to_owned(),
        input: argumente.clone(),
    };
    let entschieden = |entscheidung, von: &str| FreigabeEntschieden {
        approval_id: approval_id.clone(),
        decision: entscheidung,
        decided_by: von.to_owned(),
    };
    let daten = match (&spez.daten_wurzel, spez.freigabe_modus) {
        (Some(daten), FreigabeModus::Terminal | FreigabeModus::Extern) => daten.clone(),
        _ => {
            // Kein Entscheider erreichbar: nachvollziehbar ablehnen.
            haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::ApprovalRequested(angefragt),
            )?;
            haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::ApprovalDecided(entschieden(FreigabeEntscheidung::Deny, "policy")),
            )?;
            return Ok((FreigabeEntscheidung::Deny, "policy".to_owned()));
        }
    };
    let ablauf_ms = freigabe::jetzt_ms()
        .saturating_add(u64::try_from(spez.freigabe_frist.as_millis()).unwrap_or(u64::MAX));
    freigabe::anfrage_ablegen(&daten, &spez.run_id, &approval_id, ablauf_ms)
        .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    uebergang_mit_ereignis(
        lauf,
        spez,
        "waiting_input",
        Payload::ApprovalRequested(angefragt),
    )?;
    let terminal = spez.freigabe_modus == FreigabeModus::Terminal;
    let anzeige = freigabe_text(
        &spez.run_id,
        &approval_id,
        server,
        tool,
        terminal.then_some(argumente),
    )?;
    // Offene Argumente muessen vollstaendig sichtbar sein. Eine Umleitung
    // von stderr darf die ungeschwaerzten Werte nicht in eine Logdatei kopieren.
    use std::io::{IsTerminal as _, Write as _};
    if terminal && !std::io::stderr().is_terminal() {
        let mut tty = std::fs::OpenOptions::new().write(true).open("/dev/tty")?;
        writeln!(tty, "{anzeige}")?;
    } else {
        writeln!(std::io::stderr().lock(), "{anzeige}")?;
    }
    let (entscheidung, von) = freigabe::abwarten(
        &daten,
        &spez.run_id,
        &approval_id,
        ablauf_ms,
        abbruch,
        &mut || {
            if let Some(timeout) = spez.timeout
                && start.elapsed() >= timeout
            {
                return Err(ProviderFehler::Zeitueberschritten);
            }
            if terminal && stdin_bereit(POLL_INTERVALL * 2) {
                let mut zeile = String::new();
                let gelesen = std::io::stdin().read_line(&mut zeile).unwrap_or(0);
                let antwort = zeile.trim().to_lowercase();
                let erlaubt = matches!(antwort.as_str(), "j" | "ja" | "y" | "yes");
                // EOF oder andere Eingabe zaehlt als Ablehnung.
                let _ = freigabe::entscheiden(
                    &daten,
                    &spez.run_id,
                    &approval_id,
                    if gelesen > 0 && erlaubt {
                        FreigabeEntscheidung::Allow
                    } else {
                        FreigabeEntscheidung::Deny
                    },
                    "terminal",
                );
            } else if !terminal {
                std::thread::sleep(POLL_INTERVALL);
            }
            Ok(())
        },
    )?;
    uebergang_mit_ereignis(
        lauf,
        spez,
        "running",
        Payload::ApprovalDecided(entschieden(entscheidung, &von)),
    )?;
    Ok((entscheidung, von))
}

/// Wartet bis zu `frist`, ob auf stdin etwas lesbar ist.
fn stdin_bereit(frist: Duration) -> bool {
    use rustix::event::Timespec;
    use rustix::event::{PollFd, PollFlags, poll};
    let stdin = std::io::stdin();
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    let zeit = Timespec {
        tv_sec: i64::try_from(frist.as_secs()).unwrap_or(0),
        tv_nsec: i64::from(frist.subsec_nanos()),
    };
    matches!(poll(&mut fds, Some(&zeit)), Ok(n) if n > 0)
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

fn json_wert_typ(wert: &Value) -> &'static str {
    match wert {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn pruefe_werkzeug_argumente(aufruf: &Value) -> Result<Value, String> {
    match aufruf.pointer("/function/arguments") {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(Value::String(text)) => {
            if text.trim().is_empty() {
                return Ok(Value::Object(Map::new()));
            }
            match serde_json::from_str::<Value>(text) {
                Ok(wert @ Value::Object(_)) => Ok(wert),
                Ok(anderer) => Err(format!(
                    "erwartet wurde ein JSON-Objekt, erhalten: {}",
                    json_wert_typ(&anderer)
                )),
                Err(fehler) => Err(fehler.to_string()),
            }
        }
        Some(anderer) => Err(format!(
            "erwartet wurde ein JSON-String mit Objekt, erhalten: {}",
            json_wert_typ(anderer)
        )),
    }
}

fn parameter_hinweis(tools: &Value, name: &str) -> Option<String> {
    let liste = tools.as_array()?;
    let werkzeug = liste
        .iter()
        .find(|eintrag| eintrag.pointer("/function/name").and_then(Value::as_str) == Some(name))?;
    let params = werkzeug.pointer("/function/parameters");
    let required: Vec<&str> = params
        .and_then(|p| p.get("required"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = params
        .and_then(|p| p.get("properties"))
        .and_then(Value::as_object)
    else {
        return Some("keine Parameter ({})".to_owned());
    };
    if props.is_empty() {
        return Some("keine Parameter ({})".to_owned());
    }
    let felder: Vec<String> = props
        .keys()
        .map(|schluessel| {
            if required.contains(&schluessel.as_str()) {
                format!("{schluessel} (required)")
            } else {
                schluessel.clone()
            }
        })
        .collect();
    Some(felder.join(", "))
}

fn ungueltiges_json_meldung(tools: &Value, name: &str, fehler: &str) -> String {
    match parameter_hinweis(tools, name) {
        Some(hinweis) => format!(
            "Ungueltiges Argument-JSON fuer Werkzeug '{name}': {fehler}. \
             Erwartetes JSON-Objekt mit Parametern: {hinweis}. \
             Bitte rufe '{name}' erneut mit gueltigem JSON-Objekt auf."
        ),
        None => format!(
            "Ungueltiges Argument-JSON fuer Werkzeug '{name}': {fehler}. \
             Werkzeug '{name}' ist unbekannt. \
             Bitte rufe ein bekanntes Werkzeug erneut mit gueltigem JSON-Objekt auf."
        ),
    }
}

fn assistent_nachricht(profil: &AnbieterProfil, message: &Value) -> Value {
    match profil.reasoning {
        ReasoningRegel::NachrichtUnveraendert => message.clone(),
        ReasoningRegel::ReasoningContentMitsenden => {
            let mut nachricht = Map::new();
            nachricht.insert("role".to_owned(), json!("assistant"));
            nachricht.insert(
                "content".to_owned(),
                message.get("content").cloned().unwrap_or(Value::Null),
            );
            if let Some(reasoning) = message.get("reasoning_content") {
                nachricht.insert("reasoning_content".to_owned(), reasoning.clone());
            }
            nachricht.insert(
                "tool_calls".to_owned(),
                message.get("tool_calls").cloned().unwrap_or(Value::Null),
            );
            Value::Object(nachricht)
        }
        ReasoningRegel::NichtAusgeben => {
            let mut nachricht = Map::new();
            nachricht.insert("role".to_owned(), json!("assistant"));
            nachricht.insert("content".to_owned(), json!(inhalt_ohne_think(message)));
            nachricht.insert(
                "tool_calls".to_owned(),
                message.get("tool_calls").cloned().unwrap_or(Value::Null),
            );
            Value::Object(nachricht)
        }
    }
}

/// Text einer Antwort fuer `assistant_text`; beim lokalen Profil wird
/// `<think>...</think>` defensiv aus `content` entfernt.
fn inhalt_fuer_assistent_text(profil: &AnbieterProfil, message: &Value) -> String {
    if matches!(profil.reasoning, ReasoningRegel::NichtAusgeben) {
        inhalt_ohne_think(message)
    } else {
        message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }
}

/// `content` ohne `<think>...</think>`-Bloecke.
fn inhalt_ohne_think(message: &Value) -> String {
    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    think_entfernen(text)
}

/// Entfernt alle `<think>...</think>`-Bloecke; ein ungeschlossenes
/// `<think>` verwirft den Rest.
fn think_entfernen(text: &str) -> String {
    let mut ergebnis = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        ergebnis.push_str(&rest[..start]);
        let nach_start = &rest[start + "<think>".len()..];
        match nach_start.find("</think>") {
            Some(ende) => rest = &nach_start[ende + "</think>".len()..],
            None => return ergebnis,
        }
    }
    ergebnis.push_str(rest);
    ergebnis
}

fn werkzeug_nachricht(
    profil: &AnbieterProfil,
    call_id: &str,
    name: &str,
    inhalt: &str,
    fehler: bool,
) -> Value {
    let mut nachricht = Map::new();
    nachricht.insert("role".to_owned(), json!("tool"));
    // Nur `anthropic_messages` kennt `is_error`; `openai_chat`-Bodies bleiben unveraendert.
    if profil.protokoll == Protokoll::AnthropicMessages {
        nachricht.insert("is_error".to_owned(), json!(fehler));
    }
    nachricht.insert("tool_call_id".to_owned(), json!(call_id));
    if matches!(profil.tool_message_form, ToolMessageForm::NameUndToolCallId) {
        nachricht.insert("name".to_owned(), json!(name));
    }
    nachricht.insert("content".to_owned(), json!(inhalt));
    Value::Object(nachricht)
}

/// `strom`: `Some(include_usage)` fragt einen Strom an (`stream:true`, optional mit
/// `stream_options.include_usage`), `None` die fertige Antwort.
fn anfrage_koerper(
    profil: &AnbieterProfil,
    nachrichten: &[Value],
    tools: &Value,
    strom: Option<bool>,
) -> Value {
    let mut koerper = Map::new();
    koerper.insert("model".to_owned(), json!(profil.modell));
    koerper.insert("messages".to_owned(), json!(nachrichten));
    if tools.as_array().is_none_or(|liste| !liste.is_empty()) {
        koerper.insert("tools".to_owned(), tools.clone());
        koerper.insert("tool_choice".to_owned(), json!("auto"));
    }
    koerper.insert("stream".to_owned(), json!(strom.is_some()));
    if strom == Some(true) && profil.protokoll != Protokoll::AnthropicMessages {
        koerper.insert("stream_options".to_owned(), json!({"include_usage": true}));
    }
    if let Some(stufe) = &profil.reasoning_effort {
        koerper.insert("reasoning_effort".to_owned(), json!(stufe));
    }
    match profil.token_grenzfeld {
        TokenGrenzFeld::Kein => {}
        TokenGrenzFeld::MaxTokens => {
            koerper.insert("max_tokens".to_owned(), Value::Null);
        }
        TokenGrenzFeld::MaxCompletionTokens => {
            koerper.insert("max_completion_tokens".to_owned(), Value::Null);
        }
    }
    Value::Object(koerper)
}

fn zerlege_antwort(antwort: &ApiAntwort) -> (Option<Value>, Value, String, Wert<String>) {
    let id = antwort
        .koerper
        .get("id")
        .and_then(Value::as_str)
        .filter(|wert| !wert.is_empty())
        .map(|wert| Wert::Bekannt(wert.to_owned()))
        .unwrap_or(Wert::Unbekannt);
    let modell = antwort
        .koerper
        .get("model")
        .and_then(Value::as_str)
        .filter(|wert| !wert.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "unknown".to_owned());
    let usage = antwort
        .koerper
        .get("usage")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = antwort.koerper.pointer("/choices/0/message").cloned();
    (message, usage, modell, id)
}

/// `finish_reason: content_filter`: der Anbieter hat die Antwort wegen einer Inhaltsregel
/// abgebrochen.
fn ist_inhaltsfilter(antwort: &ApiAntwort) -> bool {
    antwort
        .koerper
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        == Some("content_filter")
}

/// Fehler fuer eine Antwort mit Inhaltsfilter; die Kosten stehen bereits im Ledger. Bei
/// `anthropic_messages` (`stop_reason: refusal`) steht die Kategorie aus `stop_details` im
/// Code (`refusal:<kategorie>`), nur wenn sie aus `[a-z0-9_-]` besteht (kein Freitext aus der Antwort).
fn inhaltsfilter_fehler(antwort: &ApiAntwort) -> ProviderFehler {
    let refusal = antwort.koerper.get("stop_reason").and_then(Value::as_str) == Some("refusal");
    let kategorie = antwort
        .koerper
        .pointer("/stop_details/category")
        .and_then(Value::as_str)
        .filter(|k| {
            !k.is_empty()
                && k.len() <= 40
                && k.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        });
    let code = if refusal {
        kategorie.map_or_else(|| "refusal".to_owned(), |k| format!("refusal:{k}"))
    } else {
        "content_filter".to_owned()
    };
    let detail = code.clone();
    ProviderFehler::Http {
        status: antwort.status,
        code: Some(code),
        detail,
        klasse: FehlerKlasse::Policy,
        retry_after: None,
    }
}

/// `usage` mit unbekannten Zaehlern fuer eine Anfrage, deren Antwort fehlt (Zeitueberschreitung
/// nach dem Senden): moeglicherweise berechnet, Kosten unbekannt.
fn unbekannte_nutzung(profil: &AnbieterProfil, duration_ms: u64, raw: Value) -> Nutzung {
    let zaehler = tokenzaehler(profil, &json!({}));
    Nutzung {
        input_tokens: zaehler.input_uncached,
        output_tokens: zaehler.output,
        cache_read_tokens: zaehler.cache_read,
        cache_write_tokens: zaehler.cache_write,
        reasoning_tokens: zaehler.reasoning,
        cost_micro_usd: Wert::Unbekannt,
        models: vec![profil.modell.clone()],
        provider: profil.name.clone(),
        provider_request_id: Wert::Unbekannt,
        raw,
        duration_ms: Some(Wert::Bekannt(duration_ms)),
    }
}

/// Das teurere von zwei Modellen nach der eingebetteten Preistabelle (Summe der groessten
/// Preise von Eingabe, Cache-Schreiben und Ausgabe ueber alle Fenster); `None`, wenn eines der
/// beiden fehlt.
fn teureres_modell(provider: &str, a: &str, b: &str) -> Option<String> {
    let tabelle = kalnor_ledger::preise::PreisTabelle::eingebettet().ok()?;
    let gewicht = |name: &str| -> Option<u128> {
        let eintrag = tabelle.finde_eintrag(provider, name)?;
        eintrag
            .fenster
            .iter()
            .map(|f| {
                let preis = |wert: &Wert<u64>| wert.bekannt().copied();
                Some(
                    u128::from(preis(&f.input_uncached_micro_usd_per_mtok)?)
                        + u128::from(preis(&f.cache_write_micro_usd_per_mtok)?)
                        + u128::from(preis(&f.output_micro_usd_per_mtok)?),
                )
            })
            .try_fold(0_u128, |max, w| Some(max.max(w?)))
    };
    Some(if gewicht(a)? >= gewicht(b)? { a } else { b }.to_owned())
}

/// Modell, mit dem eine Antwort verbucht wird: weicht das gemeldete Modell vom angefragten ab
/// (Alias, Umleitung), gilt bei `anthropic_messages` das teurere der beiden; fehlt der Preis
/// eines der beiden, bleiben beide stehen (Kosten dann unbekannt).
fn verbuchtes_modell(profil: &AnbieterProfil, gemeldet: String) -> Vec<String> {
    if profil.protokoll != Protokoll::AnthropicMessages
        || gemeldet == "unknown"
        || gemeldet == profil.modell
    {
        return vec![gemeldet];
    }
    match teureres_modell("anthropic", &gemeldet, &profil.modell) {
        Some(modell) => vec![modell],
        None => vec![gemeldet, profil.modell.clone()],
    }
}

fn haenge_an<L: LaufSpeicher + ?Sized>(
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

const AGENTS_GUIDE_MAX_BYTES: usize = 8 * 1024;

fn lade_datei_begrenzt(pfad: &std::path::Path, bezeichnung: &str) -> Option<String> {
    let meta = std::fs::symlink_metadata(pfad).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let roh = std::fs::read_to_string(pfad).ok()?;
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return None;
    }
    let (ausschnitt, gekuerzt) = if getrimmt.len() > AGENTS_GUIDE_MAX_BYTES {
        let mut schnitt = AGENTS_GUIDE_MAX_BYTES;
        while schnitt > 0 && !getrimmt.is_char_boundary(schnitt) {
            schnitt -= 1;
        }
        (&getrimmt[..schnitt], true)
    } else {
        (getrimmt, false)
    };
    let mut gefiltert = kalnor_geheimnis::filtern(ausschnitt).trim().to_owned();
    if gefiltert.is_empty() {
        return None;
    }
    if gekuerzt {
        gefiltert.push_str(&format!("\n[... {bezeichnung} bei 8 KiB gekürzt]"));
    }
    Some(gefiltert)
}

fn lade_projekt_guide(cwd: &std::path::Path) -> Option<String> {
    lade_datei_begrenzt(&cwd.join("AGENTS.md"), "AGENTS.md")
}

fn lade_ui_profil_guide(cwd: &std::path::Path) -> Option<String> {
    lade_datei_begrenzt(&cwd.join(".kalnor/ui-profile.json"), "ui-profile.json")
}

/// Prueft, ob grosse Ausgaben dieses Werkzeugs beim Entstehen auf Platte ausgelagert
/// werden sollen (Shell-Befehle sowie MCP-Werkzeugaufrufe, nicht aber `mcp_schema`/Skills/Wissen).
fn ist_spill_werkzeug(name: &str, ist_erweiterung: bool) -> bool {
    if name == "execute_command" {
        return true;
    }
    ist_erweiterung && (name == "mcp_call" || name.starts_with("mcp__"))
}

fn system_nachricht(
    cwd: &std::path::Path,
    zugriff: Zugriff,
    standards_guide: Option<&str>,
    ui_profil_einbinden: bool,
) -> String {
    if zugriff == Zugriff::Kein {
        return "Du bist ein hilfreicher Assistent in einem reinen Gespräch. Du hast keine \
                Werkzeuge und keinen Zugriff auf Dateien oder Befehle. Antworte knapp."
            .to_owned();
    }
    let werkzeuge = match zugriff {
        Zugriff::Kein | Zugriff::Lesen => {
            "read_file, list_directory, find_files, repo_map, search und update_plan"
        }
        Zugriff::Schreiben => {
            "read_file, list_directory, find_files, repo_map, search, update_plan, write_file und replace_file"
        }
        Zugriff::Ausfuehren => {
            "read_file, list_directory, find_files, repo_map, search, update_plan, write_file, replace_file und execute_command"
        }
    };
    let netz_hinweis = if zugriff.fuehrt_aus() {
        " Du hast kein Netz, nur der Arbeitsordner ist beschreibbar; Git-Commits werden nicht übernommen."
    } else {
        ""
    };
    let arbeitsweise = if zugriff.fuehrt_aus() {
        " Orientiere dich zuerst gezielt mit find_files oder search und prüfe relevante Stellen mit read_file(line_numbers=true), bevor du etwas änderst. \
          Pflege bei mehrschrittigen Aufgaben zu Beginn und nach Meilensteinen einen kurzen Plan mit update_plan. \
          Verifiziere geänderten Code mit execute_command (Tests/Build/Linter), bevor du fertig meldest, und berichte Fehlschläge oder Lücken ehrlich."
    } else {
        " Orientiere dich zuerst gezielt mit find_files oder search und prüfe relevante Stellen mit read_file(line_numbers=true). \
          Pflege bei mehrschrittigen Aufgaben zu Beginn und nach Meilensteinen einen kurzen Plan mit update_plan. \
          Melde Lücken oder Unsicherheiten ehrlich."
    };
    // Statisches Prefix ohne laufspezifische Pfade (`cwd` steht im ersten User-Turn),
    // damit der KV-/Prompt-Cache ueber Worktrees und Runden stabil bleibt.
    let mut text = format!(
        "Du bist ein Codier-Agent. Nutze nur die Werkzeuge {werkzeuge}. \
         Alle Pfade sind relativ zum Arbeitsverzeichnis.{netz_hinweis}{arbeitsweise} Antworte knapp."
    );
    if let Some(standards) = standards_guide {
        let gefiltert = kalnor_geheimnis::filtern(standards).trim().to_owned();
        if !gefiltert.is_empty() {
            text.push_str("\n\nEntwicklungsstandards:\n");
            text.push_str(&gefiltert);
        }
    }
    if let Some(guide) = lade_projekt_guide(cwd) {
        text.push_str("\n\nProjekt-Hinweise (AGENTS.md):\n");
        text.push_str(&guide);
    }
    if ui_profil_einbinden && let Some(ui_profil) = lade_ui_profil_guide(cwd) {
        text.push_str(
            "\n\nUI- & Sprach-Vertrag (.kalnor/ui-profile.json) — halte Tokens, Primitives, \
             Anredeform und Verbotslisten strikt ein; nutze bei Werkzeug-/App-Oberflächen die \
             volle Breite (Master-Detail, breite Tabellen, Neben-Panels; keine zentrierten \
             50-%-Container wie `max-w-4xl mx-auto`) und begrenze nur Fließtext/Formulare innen \
             auf 60–75 ch; 4px/8px-Spacing-Raster, `tabular-nums` für Zahlen/Tabellen, `min-width: 0` gegen Überlauf und Tabellenköpfe/-zellen nicht mitten im Wort umbrechen (`overflow-wrap: normal`, horizontaler Scroll bei Bedarf); Dark Mode in abgestuftem Schiefer-/Graphitgrau ohne \
             Rein-Schwarz (`#000000`) oder Schlammbraun, Elevation über Helligkeit + feine Hairlines, \
             weiches Off-White für Text, gedämpfte Akzent-/Auswahlflächen (keine grellen weißen \
             Blöcke) und >= 4,5:1 Kontrast in Hell und Dunkel; alle UI-Zustände (Leer mit Aktion, \
             Laden ohne Sprung, Fehler mit Wiederholen, `disabled` beim Senden, Undo/Bestätigung) \
             ausbauen; semantische `<button>`/`<a>`, echte `<label>` (Placeholder ersetzt kein \
             Label), `:focus-visible`, `Esc`-Schließen, `prefers-reduced-motion` sowie >= 44 px \
             Touch-Ziele beachten; keine KI-Floskeln und keine Entwickler-/Design-Begründungen \
             in UI-Texten:\n",
        );
        text.push_str(&ui_profil);
    }
    text
}

fn baue_tools(spez: &ProviderLaufSpez) -> Value {
    let mut tools = if spez.zugriff == Zugriff::Kein {
        json!([])
    } else {
        werkzeug_definitionen(spez.zugriff)
    };
    if spez.zugriff != Zugriff::Kein
        && let (Some(erweiterung), Some(liste)) = (&spez.erweiterung, tools.as_array_mut())
    {
        liste.extend(erweiterung.definitionen());
    }
    tools
}

fn werkzeug_definitionen(zugriff: Zugriff) -> Value {
    let mut werkzeuge = vec![
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Liest eine Textdatei relativ zum Arbeitsverzeichnis (Standard: höchstens 250 Zeilen, max. 2000 Zeilen, bis 256 KiB).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Pfad relativ zum Arbeitsverzeichnis"},
                        "offset": {"type": "integer", "description": "Anzahl Zeilen, die am Anfang übersprungen werden (Standard 0)"},
                        "limit": {"type": "integer", "description": "Höchstens so viele Zeilen lesen (Standard 250, max. 2000)"},
                        "line_numbers": {"type": "boolean", "description": "Zeilennummern voranstellen (hilfreich vor replace_file); Standard false"}
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_directory",
                "description": "Listet ein Verzeichnis relativ zum Arbeitsverzeichnis.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "find_files",
                "description": "Findet Dateipfade unter einem Pfad relativ zum Arbeitsverzeichnis (ignoriert standardmäßig .git, target, node_modules usw., höchstens 200 Treffer).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Startverzeichnis relativ zum Arbeitsverzeichnis (z. B. '.')"},
                        "pattern": {"type": "string", "description": "Optionales Glob-Muster (z. B. '*.rs' oder 'crates/**/*.toml')"}
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "repo_map",
                "description": "Erzeugt eine deterministische Struktur- und Symbolkarte (Dateibaum + Top-Level-Signaturen für Rust, TypeScript/JS, Python, C#, Go), ignoriert .git/target/node_modules/geschützte Ordner und kappt auf max_chars (Standard 12288).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Startverzeichnis relativ zum Arbeitsverzeichnis (Standard '.')"},
                        "max_chars": {"type": "integer", "description": "Zeichenbudget (Standard 12288, Bereich 512..65536)"},
                        "max_depth": {"type": "integer", "description": "Maximale Verzeichnistiefe (Standard 12, Bereich 1..32)"}
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search",
                "description": "Durchsucht Textdateien unter einem Pfad relativ zum Arbeitsverzeichnis (ignoriert .git, target, node_modules usw.).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string", "description": "Gesuchte Teilzeichenkette oder regulärer Ausdruck (mit regex=true)"},
                        "path": {"type": "string", "description": "Startpfad relativ zum Arbeitsverzeichnis"},
                        "case_insensitive": {"type": "boolean", "description": "Groß-/Kleinschreibung ignorieren (Standard false)"},
                        "regex": {"type": "boolean", "description": "Muster als regulären Ausdruck auswerten (Standard false)"},
                        "file_glob": {"type": "string", "description": "Optionaler Dateifilter (z. B. '*.rs' oder 'src/**/*.ts')"}
                    },
                    "required": ["pattern", "path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "update_plan",
                "description": "Pflegt einen kurzen strukturierten Arbeitsplan bei mehrschrittigen Aufgaben (bleibt bei langer Laufzeit und Kontext-Kompaktierung erhalten).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "steps": {
                            "type": "array",
                            "description": "Geordnete Arbeitsschritte (höchstens 16)",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "title": {"type": "string", "description": "Kurzer Schritttitel (max. 120 Zeichen)"},
                                    "status": {"type": "string", "enum": ["pending", "in_progress", "done", "blocked"]}
                                },
                                "required": ["title", "status"]
                            }
                        },
                        "notes": {"type": "string", "description": "Optionale knappe Notizen zu Entscheidungen oder Blockern"}
                    },
                    "required": ["steps"]
                }
            }
        }),
    ];
    if zugriff.schreibt() {
        werkzeuge.push(json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Legt eine Datei relativ zum Arbeitsverzeichnis an oder überschreibt sie; Elternordner werden angelegt. Der Inhalt ist auf 1 MiB begrenzt.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Pfad relativ zum Arbeitsverzeichnis"},
                        "content": {"type": "string", "description": "Vollständiger neuer Dateiinhalt"}
                    },
                    "required": ["path", "content"]
                }
            }
        }));
        werkzeuge.push(json!({
            "type": "function",
            "function": {
                "name": "replace_file",
                "description": "Ersetzt alt durch neu in einer Datei relativ zum Arbeitsverzeichnis; alt muss genau einmal vorkommen.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Pfad relativ zum Arbeitsverzeichnis"},
                        "old": {"type": "string", "description": "Text, der ersetzt wird"},
                        "new": {"type": "string", "description": "Neuer Text"}
                    },
                    "required": ["path", "old", "new"]
                }
            }
        }));
    }
    if zugriff.fuehrt_aus() {
        werkzeuge.push(json!({
            "type": "function",
            "function": {
                "name": "execute_command",
                "description": "Führt einen Shell-Befehl im Arbeitsordner ohne Netz aus; Frist in Sekunden (Standard 120, höchstens 900).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": {"type": "string", "description": "Auszuführender Shell-Befehl"},
                        "timeout_s": {"type": "integer", "description": "Frist in Sekunden (Standard 120, höchstens 900)"}
                    },
                    "required": ["command"]
                }
            }
        }));
    }
    Value::Array(werkzeuge)
}

/// Leitet die Token-Zaehler aus dem Usage-Objekt eines Anbieters ab.
#[must_use]
pub fn tokenzaehler(profil: &AnbieterProfil, usage: &Value) -> crate::TokenZaehler {
    match profil.usage {
        UsageArt::DeepSeek => deepseek_zaehler(usage),
        UsageArt::Kimi => kimi_zaehler(usage),
        UsageArt::Lokal => lokal_zaehler(usage),
        UsageArt::OpenAi => openai_zaehler(usage),
        UsageArt::Anthropic => anthropic_zaehler(usage),
    }
}

/// Usage nach OpenAI-Muster (OpenRouter, Mistral, Groq, vLLM, LiteLLM): `prompt_tokens` enthaelt
/// die gecachten Tokens (`prompt_tokens_details.cached_tokens`, bei DeepSeek-kompatiblen
/// Proxys `prompt_cache_hit_tokens`). Meldet der Anbieter nichts, gilt nichts als gecacht:
/// das ueberschaetzt die Kosten hoechstens, nie darunter.
fn openai_zaehler(usage: &Value) -> crate::TokenZaehler {
    let prompt = zaehler(usage, "prompt_tokens");
    let cached = zaehler_nested(usage, "prompt_tokens_details/cached_tokens")
        .bekannt_or(zaehler(usage, "prompt_cache_hit_tokens"))
        .bekannt_or(Wert::Bekannt(0));
    let completion = zaehler(usage, "completion_tokens");
    let reasoning = zaehler_nested(usage, "completion_tokens_details/reasoning_tokens");
    let (output, reasoning) = output_und_reasoning(completion, reasoning);
    crate::TokenZaehler {
        input_uncached: subtrahiere(&prompt, &cached),
        cache_read: cached,
        cache_write: Wert::Bekannt(0),
        output,
        reasoning,
    }
}

/// Usage der Messages API: `input_tokens` zaehlt nur Tokens nach dem letzten Haltepunkt
/// (ohne Cache), Cache-Lesen und -Schreiben stehen in eigenen Feldern, `output_tokens`
/// enthaelt das Thinking (`output_tokens_details.thinking_tokens` ist der "davon"-Anteil).
/// Geschriebener Cache gilt als 1-Stunden-Tarif (`dialect.cache_ttl: 1h`, `prices.v3.json`);
/// ein Schreibzaehler fuer 5 Minuten wuerde so hoechstens zu hoch geschaetzt. Fehlen die
/// Cache-Felder bei bekanntem `input_tokens`, gilt nichts als gecacht.
fn anthropic_zaehler(usage: &Value) -> crate::TokenZaehler {
    let input = zaehler(usage, "input_tokens");
    let bekannt = matches!(input, Wert::Bekannt(_));
    let cache = |name: &str| {
        let wert = zaehler(usage, name);
        if bekannt {
            wert.bekannt_or(Wert::Bekannt(0))
        } else {
            wert
        }
    };
    let output = zaehler(usage, "output_tokens");
    let reasoning = zaehler_nested(usage, "output_tokens_details/thinking_tokens");
    let (output, reasoning) = output_und_reasoning(output, reasoning);
    crate::TokenZaehler {
        input_uncached: input,
        cache_read: cache("cache_read_input_tokens"),
        cache_write: cache("cache_creation_input_tokens"),
        output,
        reasoning,
    }
}

fn deepseek_zaehler(usage: &Value) -> crate::TokenZaehler {
    let prompt = zaehler(usage, "prompt_tokens");
    let hit = zaehler(usage, "prompt_cache_hit_tokens")
        .bekannt_or(zaehler_nested(usage, "prompt_tokens_details/cached_tokens"));
    let miss = zaehler(usage, "prompt_cache_miss_tokens");
    let input_uncached = miss.bekannt_or(subtrahiere(&prompt, &hit));
    let completion = zaehler(usage, "completion_tokens");
    let reasoning = zaehler_nested(usage, "completion_tokens_details/reasoning_tokens");
    let (output, reasoning) = output_und_reasoning(completion, reasoning);
    crate::TokenZaehler {
        input_uncached,
        cache_read: hit,
        cache_write: Wert::Bekannt(0),
        output,
        reasoning,
    }
}

fn lokal_zaehler(usage: &Value) -> crate::TokenZaehler {
    // Ollama meldet nur prompt_tokens, completion_tokens und
    // prompt_tokens_details.cached_tokens. Ein Cache-Write-Zaehler existiert
    // nicht (dokumentiert in docs/provider.md), Reasoning-Tokens werden nicht
    // gemeldet.
    let prompt = zaehler(usage, "prompt_tokens");
    let completion = zaehler(usage, "completion_tokens");
    let details_da = usage
        .get("prompt_tokens_details")
        .is_some_and(Value::is_object);
    let cached = if details_da {
        zaehler_nested(usage, "prompt_tokens_details/cached_tokens").bekannt_or(Wert::Bekannt(0))
    } else {
        Wert::Unbekannt
    };
    let input_uncached = subtrahiere(&prompt, &cached);
    crate::TokenZaehler {
        input_uncached,
        cache_read: cached,
        cache_write: Wert::Bekannt(0),
        output: completion,
        reasoning: Wert::Unbekannt,
    }
}

fn kimi_zaehler(usage: &Value) -> crate::TokenZaehler {
    let prompt = zaehler(usage, "prompt_tokens");
    // Live beobachtet (2026-11-11): Kimi laesst einen Unterzaehler in
    // prompt_tokens_details weg, wenn er 0 ist. Fehlt das ganze Objekt, bleibt
    // der Wert unbekannt.
    let details_da = usage
        .get("prompt_tokens_details")
        .is_some_and(Value::is_object);
    let unterzaehler = |name: &str| {
        let wert = zaehler_nested(usage, &format!("prompt_tokens_details/{name}"));
        if details_da {
            wert.bekannt_or(Wert::Bekannt(0))
        } else {
            wert
        }
    };
    let cached = unterzaehler("cached_tokens");
    let cache_write = unterzaehler("cache_write_tokens");
    let input_uncached = subtrahiere(&subtrahiere(&prompt, &cached), &cache_write);
    let completion = zaehler(usage, "completion_tokens");
    let reasoning = zaehler_nested(usage, "completion_tokens_details/reasoning_tokens");
    let (output, reasoning) = output_und_reasoning(completion, reasoning);
    crate::TokenZaehler {
        input_uncached,
        cache_read: cached,
        cache_write,
        output,
        reasoning,
    }
}

fn zaehler(usage: &Value, name: &str) -> Wert<u64> {
    usage
        .get(name)
        .and_then(Value::as_u64)
        .map(Wert::Bekannt)
        .unwrap_or(Wert::Unbekannt)
}

fn zaehler_nested(usage: &Value, pfad: &str) -> Wert<u64> {
    usage
        .pointer(&format!("/{pfad}"))
        .and_then(Value::as_u64)
        .map(Wert::Bekannt)
        .unwrap_or(Wert::Unbekannt)
}

fn subtrahiere(a: &Wert<u64>, b: &Wert<u64>) -> Wert<u64> {
    match (a, b) {
        (Wert::Bekannt(a), Wert::Bekannt(b)) => Wert::Bekannt(a.saturating_sub(*b)),
        _ => Wert::Unbekannt,
    }
}

/// `completion_tokens` enthaelt die Reasoning-Tokens bereits; `output` bleibt
/// daher unveraendert, `reasoning` ist der "davon"-Anteil (ohne Meldung 0).
fn output_und_reasoning(completion: Wert<u64>, reasoning: Wert<u64>) -> (Wert<u64>, Wert<u64>) {
    match reasoning {
        Wert::Bekannt(_) => (completion, reasoning),
        Wert::Unbekannt => match completion {
            Wert::Bekannt(_) => (completion, Wert::Bekannt(0)),
            Wert::Unbekannt => (Wert::Unbekannt, Wert::Unbekannt),
        },
    }
}

/// Aktueller Zeitstempel als RFC 3339 UTC.
#[must_use]
pub fn jetzt_ts() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_owned())
}

/// Hilfs-Erweiterung: waehlt den bekannten Wert, sonst den Ersatz.
trait WertOder<T> {
    fn bekannt_or(self, ersatz: Wert<T>) -> Wert<T>;
}

impl<T> WertOder<T> for Wert<T> {
    fn bekannt_or(self, ersatz: Wert<T>) -> Wert<T> {
        if self.ist_bekannt() { self } else { ersatz }
    }
}

#[cfg(test)]
mod tests {
    use super::{output_und_reasoning, subtrahiere, tokenzaehler};
    use crate::profil::AnbieterProfil;
    use kalnor_protokoll::Wert;

    #[test]
    fn terminal_freigabe_zeigt_alle_argumente_ohne_steuerzeichen() {
        let run = kalnor_protokoll::RunId::neu().unwrap();
        let anzeigen = |ende: &str| {
            let argumente = serde_json::json!({
                "content": format!("{}\n\x1b]52;c;x\x07\u{9b}2J\u{202e}\u{2028}{ende}", "ü".repeat(4096)),
                "token": "synthetisch12345",
                "path": "ziel"
            });
            let text = super::freigabe_text(
                &run,
                "apr_0000000000000000",
                "srv\n",
                "w\u{2066}",
                Some(&argumente),
            )
            .unwrap();
            assert_eq!(text.lines().count(), 4);
            assert!(!text.chars().any(|c| (c.is_control() && c != '\n')
                || crate::freigabe::ist_bidi(c)
                || c == '\u{2028}'));
            let json = text
                .lines()
                .nth(2)
                .unwrap()
                .strip_prefix("Argumente: ")
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(json).unwrap(),
                argumente
            );
            text
        };
        assert_ne!(anzeigen("A"), anzeigen("B"));
    }

    #[test]
    fn anthropic_usage_trennt_cache_lesen_schreiben_und_thinking() {
        use crate::profil::UsageArt;
        let mut profil = AnbieterProfil::deepseek("m".to_owned());
        profil.usage = UsageArt::Anthropic;
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"input_tokens": 100, "output_tokens": 300,
                "cache_read_input_tokens": 2000, "cache_creation_input_tokens": 500,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 500},
                "output_tokens_details": {"thinking_tokens": 120}}),
        );
        assert_eq!(z.input_uncached, Wert::Bekannt(100));
        assert_eq!(z.cache_read, Wert::Bekannt(2000));
        assert_eq!(z.cache_write, Wert::Bekannt(500));
        assert_eq!(z.output, Wert::Bekannt(300));
        assert_eq!(z.reasoning, Wert::Bekannt(120));
        // Ohne Cache-Felder (aber bekanntem input_tokens) gilt nichts als gecacht.
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"input_tokens": 10, "output_tokens": 5}),
        );
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.cache_write, Wert::Bekannt(0));
        assert_eq!(z.reasoning, Wert::Bekannt(0));
        // Ohne usage ist alles unbekannt.
        let z = tokenzaehler(&profil, &serde_json::json!({}));
        assert_eq!(z.input_uncached, Wert::Unbekannt);
        assert_eq!(z.cache_read, Wert::Unbekannt);
        assert_eq!(z.output, Wert::Unbekannt);
    }

    #[test]
    fn openai_usage_zieht_gecachte_tokens_ab_und_nimmt_ohne_angabe_keinen_cache_an() {
        use crate::profil::UsageArt;
        let mut profil = AnbieterProfil::deepseek("m".to_owned());
        profil.usage = UsageArt::OpenAi;
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"prompt_tokens": 1000, "completion_tokens": 200,
                "prompt_tokens_details": {"cached_tokens": 400},
                "completion_tokens_details": {"reasoning_tokens": 50}}),
        );
        assert_eq!(z.input_uncached, Wert::Bekannt(600));
        assert_eq!(z.cache_read, Wert::Bekannt(400));
        assert_eq!(z.output, Wert::Bekannt(200));
        assert_eq!(z.reasoning, Wert::Bekannt(50));
        let z = tokenzaehler(
            &profil,
            &serde_json::json!({"prompt_tokens": 1000, "completion_tokens": 200}),
        );
        assert_eq!(z.input_uncached, Wert::Bekannt(1000));
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.reasoning, Wert::Bekannt(0));
        let z = tokenzaehler(&profil, &serde_json::json!({}));
        assert_eq!(z.input_uncached, Wert::Unbekannt);
    }

    #[test]
    fn subtrahiert_nur_bekannte_werte() {
        assert_eq!(
            subtrahiere(&Wert::Bekannt(10_u64), &Wert::Bekannt(3)),
            Wert::Bekannt(7)
        );
        assert_eq!(
            subtrahiere(&Wert::Bekannt(3_u64), &Wert::Bekannt(10)),
            Wert::Bekannt(0)
        );
        assert_eq!(
            subtrahiere(&Wert::Unbekannt, &Wert::Bekannt(3)),
            Wert::Unbekannt
        );
    }

    #[test]
    fn output_und_reasoning_reasoning_ist_anteil_von_output() {
        assert_eq!(
            output_und_reasoning(Wert::Bekannt(100_u64), Wert::Bekannt(30)),
            (Wert::Bekannt(100), Wert::Bekannt(30))
        );
        assert_eq!(
            output_und_reasoning(Wert::Bekannt(100_u64), Wert::Unbekannt),
            (Wert::Bekannt(100), Wert::Bekannt(0))
        );
        assert_eq!(
            output_und_reasoning(Wert::Unbekannt, Wert::Bekannt(30)),
            (Wert::Unbekannt, Wert::Bekannt(30))
        );
    }

    #[test]
    fn deepseek_zaehler_leitet_korrekt_ab() {
        let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
        let usage = serde_json::json!({
            "prompt_tokens": 1000,
            "prompt_cache_hit_tokens": 400,
            "prompt_cache_miss_tokens": 600,
            "completion_tokens": 200,
            "completion_tokens_details": {"reasoning_tokens": 50}
        });
        let zaehler = tokenzaehler(&profil, &usage);
        assert_eq!(zaehler.input_uncached, Wert::Bekannt(600));
        assert_eq!(zaehler.cache_read, Wert::Bekannt(400));
        assert_eq!(zaehler.cache_write, Wert::Bekannt(0));
        assert_eq!(zaehler.output, Wert::Bekannt(200));
        assert_eq!(zaehler.reasoning, Wert::Bekannt(50));
    }

    #[test]
    fn kimi_zaehler_leitet_korrekt_ab() {
        let profil = AnbieterProfil::kimi("kimi-k3.1-pro".to_owned());
        let usage = serde_json::json!({
            "prompt_tokens": 1000,
            "prompt_tokens_details": {"cached_tokens": 400, "cache_write_tokens": 100},
            "completion_tokens": 200,
            "completion_tokens_details": {"reasoning_tokens": 50}
        });
        let zaehler = tokenzaehler(&profil, &usage);
        assert_eq!(zaehler.input_uncached, Wert::Bekannt(500));
        assert_eq!(zaehler.cache_read, Wert::Bekannt(400));
        assert_eq!(zaehler.cache_write, Wert::Bekannt(100));
        assert_eq!(zaehler.output, Wert::Bekannt(200));
        assert_eq!(zaehler.reasoning, Wert::Bekannt(50));
    }
}

#[cfg(test)]
mod kimi_zaehler_tests {
    use super::kimi_zaehler;
    use kalnor_protokoll::Wert;
    use serde_json::json;

    #[test]
    fn fehlender_unterzaehler_in_vorhandenen_details_ist_null() {
        let usage = json!({
            "prompt_tokens": 396,
            "completion_tokens": 127,
            "completion_tokens_details": {"reasoning_tokens": 71},
            "prompt_tokens_details": {"cache_write_tokens": 256}
        });
        let z = kimi_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.cache_write, Wert::Bekannt(256));
        assert_eq!(z.input_uncached, Wert::Bekannt(140));
    }

    #[test]
    fn fehlende_details_bleiben_unbekannt() {
        let usage = json!({"prompt_tokens": 100, "completion_tokens": 5});
        let z = kimi_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Unbekannt);
        assert_eq!(z.input_uncached, Wert::Unbekannt);
    }
}

#[cfg(test)]
mod lokal_zaehler_tests {
    use super::lokal_zaehler;
    use kalnor_protokoll::Wert;
    use serde_json::json;

    #[test]
    fn cached_tokens_werden_als_cache_read_gezaehlt() {
        let usage = json!({
            "prompt_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 40},
            "completion_tokens": 50,
            "total_tokens": 150
        });
        let z = lokal_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Bekannt(40));
        assert_eq!(z.cache_write, Wert::Bekannt(0));
        assert_eq!(z.input_uncached, Wert::Bekannt(60));
        assert_eq!(z.output, Wert::Bekannt(50));
        assert_eq!(z.reasoning, Wert::Unbekannt);
    }

    #[test]
    fn fehlendes_details_objekt_bleibt_unbekannt() {
        let usage = json!({"prompt_tokens": 100, "completion_tokens": 50});
        let z = lokal_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Unbekannt);
        assert_eq!(z.input_uncached, Wert::Unbekannt);
        assert_eq!(z.cache_write, Wert::Bekannt(0));
        assert_eq!(z.reasoning, Wert::Unbekannt);
    }

    #[test]
    fn vorhandenes_details_objekt_mit_fehlendem_cached_ist_null() {
        let usage = json!({
            "prompt_tokens": 100,
            "prompt_tokens_details": {},
            "completion_tokens": 50
        });
        let z = lokal_zaehler(&usage);
        assert_eq!(z.cache_read, Wert::Bekannt(0));
        assert_eq!(z.input_uncached, Wert::Bekannt(100));
    }
}

#[cfg(test)]
mod bild_tests {
    use super::*;
    use crate::client::ApiAntwort;
    use crate::profil::AnbieterProfil;
    use kalnor_ledger::SqliteLedger;
    use std::sync::Mutex;

    #[test]
    fn user_nachricht_baut_content_array_mit_data_uris_und_text() {
        assert_eq!(
            user_nachricht("nur text", &[]),
            json!({"role": "user", "content": "nur text"})
        );
        let bilder = vec![
            BildEingabe {
                mime: "image/png".to_owned(),
                daten: b"\x89PNG\r\n\x1a\n".to_vec(),
            },
            BildEingabe {
                mime: "image/jpeg".to_owned(),
                daten: b"\xff\xd8\xff".to_vec(),
            },
        ];
        let msg = user_nachricht("Was ist darauf?", &bilder);
        assert_eq!(msg["role"], "user");
        let teile = msg["content"].as_array().unwrap();
        assert_eq!(teile.len(), 3);
        assert_eq!(teile[0]["type"], "image_url");
        assert_eq!(
            teile[0]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
        assert_eq!(teile[1]["type"], "image_url");
        assert_eq!(teile[1]["image_url"]["url"], "data:image/jpeg;base64,/9j/");
        assert_eq!(teile[2], json!({"type": "text", "text": "Was ist darauf?"}));
    }

    #[test]
    fn rohstrom_und_session_maskieren_base64_bilder() {
        let daten = b"\x89PNG\r\n\x1a\ntestbild".to_vec();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&daten);
        let maskiert = crate::rohstrom::maskiere_bilder_wert(&json!({
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}},
                {"type": "text", "text": "beschreibe"}
            ]
        }));
        let url = maskiert["content"][0]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("[bild:image/png,16B,sha256:"), "{url}");
        assert_eq!(url.len(), "[bild:image/png,16B,sha256:00000000]".len());
        assert!(!maskiert.to_string().contains(&b64));

        // End-to-End im Provider-Lauf mit Fake-Transport: Transport bekommt echtes Data-URI,
        // Rohstrom und Session-Datei nur die kompakte Kennung.
        struct FakeTransport(Mutex<Vec<Value>>);
        impl ChatTransport for FakeTransport {
            fn post_json(
                &self,
                _url: &str,
                _profil: &AnbieterProfil,
                _schluessel: &str,
                koerper: &Value,
            ) -> Result<ApiAntwort, ProviderFehler> {
                self.0.lock().unwrap().push(koerper.clone());
                Ok(ApiAntwort {
                    status: 200,
                    koerper: json!({
                        "id": "resp_1",
                        "model": "deepseek-flash",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 2}
                    }),
                    fehler_code: None,
                    fehler_text: String::new(),
                    retry_after: None,
                })
            }
        }
        struct KeinWerkzeug;
        impl WerkzeugAusfuehrer for KeinWerkzeug {
            fn ausfuehren(
                &mut self,
                _name: &str,
                _argumente: &Value,
                _frist: Duration,
                _abbruch: &Abbruch,
            ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler> {
                unreachable!()
            }
            fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
                Ok(())
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ledger = Arc::new(SqliteLedger::oeffnen(tmp.path().join("ledger.sqlite")).unwrap());
        let run_id = RunId::parse("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        let mut spez = ProviderLaufSpez::neu(
            run_id.clone(),
            tmp.path().join("kalnor"),
            "Was siehst du?".to_owned(),
            AnbieterProfil::deepseek("deepseek-flash".to_owned()),
            "sk-test".to_owned(),
            tmp.path().to_path_buf(),
        );
        spez.zugriff = Zugriff::Kein;
        spez.rohstrom_verzeichnis = Some(tmp.path().join("roh"));
        spez.sitzungs_verzeichnis = Some(tmp.path().join("sessions"));
        spez.bilder = vec![BildEingabe {
            mime: "image/png".to_owned(),
            daten: daten.clone(),
        }];

        let transport = Arc::new(FakeTransport(Mutex::new(Vec::new())));
        let abbruch = Abbruch::neu();
        let _ergebnis = provider_lauf(
            &ledger,
            &spez,
            transport.clone(),
            |_| Ok(KeinWerkzeug),
            &abbruch,
        )
        .unwrap();

        // Request an Transport enthaelt die volle Base64-Data-URI.
        let reqs = transport.0.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0]["messages"][1]["content"][0]["image_url"]["url"],
            format!("data:image/png;base64,{b64}")
        );

        // Session-Datei enthaelt kein Base64, sondern die kompakte Kennung.
        let sess_dateien: Vec<_> = std::fs::read_dir(tmp.path().join("sessions"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(sess_dateien.len(), 1);
        let sess_text = std::fs::read_to_string(&sess_dateien[0]).unwrap();
        assert!(!sess_text.contains(&b64), "{sess_text}");
        assert!(
            sess_text.contains("[bild:image/png,16B,sha256:"),
            "{sess_text}"
        );

        // Rohstrom enthaelt kein Base64, sondern die kompakte Kennung.
        let roh_bytes = std::fs::read(
            tmp.path()
                .join("roh")
                .join(format!("{run_id}.provider.zst")),
        )
        .unwrap();
        let roh_text = String::from_utf8(zstd::decode_all(&roh_bytes[..]).unwrap()).unwrap();
        assert!(!roh_text.contains(&b64), "{roh_text}");
        assert!(
            roh_text.contains("[bild:image/png,16B,sha256:"),
            "{roh_text}"
        );
    }
}
