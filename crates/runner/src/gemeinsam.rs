//! Gemeinsame Bausteine der Backend-Adapter (`claude`, `codex`): Hilfen fuer
//! Mapper und der Lauf-Kern ueber den Supervisor.

#[cfg(target_os = "linux")]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use std::ffi::OsString;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::mpsc::RecvTimeoutError;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use kalnor_ledger::{LaufErgebnis, LaufSpeicher, Lease, ZustandsFehler};
#[cfg(target_os = "linux")]
use kalnor_lifecycle::{Ablaeufe, LebenszyklusFehler};
#[cfg(target_os = "linux")]
use kalnor_protocol::ereignis::LaufBeendet;
use kalnor_protocol::ereignis::{EreignisTyp, LaufEndStatus, Unbekannt};
use kalnor_protocol::kanonisch::GENESIS_HASH;
use kalnor_protocol::vertrag::pruefe_vertrag;
#[cfg(target_os = "linux")]
use kalnor_protocol::{NeuesEreignis, RunId};
use kalnor_protocol::{Payload, Wert};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use time::OffsetDateTime;
#[cfg(target_os = "linux")]
use time::format_description::well_known::Rfc3339;

#[cfg(target_os = "linux")]
use crate::typen::{Abbruch, Kanal, Zeile, ZeilenZiel};
use crate::typen::{Abschlussergebnis, Beendigung, Grund};
#[cfg(target_os = "linux")]
use crate::{Supervisor, SupervisorFehler, SupervisorKonfiguration};

const PRUEF_RUN_ID: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PRUEF_TS: &str = "1970-01-01T00:00:00.000Z";

/// Standard-Obergrenze fuer die wieder zusammengesetzte Zeile.
#[cfg(target_os = "linux")]
pub const MAX_ZUSAMMENBAU_STANDARD: usize = 64 * 1024 * 1024;

// ---------- Hilfen fuer Mapper ----------

/// Baut ein `unknown`-Ereignis fuer ein Backend.
pub(crate) fn unbekannt(backend: &str, reason: &str, raw_line: &str) -> Payload {
    Payload::Unknown(Unbekannt {
        backend: backend.to_owned(),
        reason: reason.to_owned(),
        raw_line: raw_line.to_owned(),
    })
}

/// Prueft den Payload ueber einen synthetischen Umschlag; ein Verstoss wird
/// zu `unknown`, damit keine Zeile verloren geht.
pub(crate) fn geprueft(backend: &str, payload: Payload, line: &str) -> Payload {
    let typ = payload.typ();
    let mut umschlag = serde_json::Map::new();
    umschlag.insert("schema_version".to_owned(), json!(0));
    umschlag.insert("run_id".to_owned(), json!(PRUEF_RUN_ID));
    umschlag.insert("seq".to_owned(), json!(0));
    umschlag.insert("ts".to_owned(), json!(PRUEF_TS));
    umschlag.insert("type".to_owned(), json!(typ));
    umschlag.insert("actor_id".to_owned(), json!("pruefung"));
    match serde_json::to_value(&payload) {
        Ok(wert) => {
            umschlag.insert("payload".to_owned(), wert);
        }
        Err(_) => return unbekannt(backend, "invalid:serialisierung", line),
    }
    umschlag.insert("prev_hash".to_owned(), json!(GENESIS_HASH));
    match pruefe_vertrag("event", &Value::Object(umschlag)) {
        Ok(()) => payload,
        Err(_) => unbekannt(backend, &format!("invalid:{}", typ_name(typ)), line),
    }
}

fn typ_name(typ: EreignisTyp) -> String {
    serde_json::to_value(typ)
        .ok()
        .and_then(|wert| wert.as_str().map(str::to_owned))
        .unwrap_or_else(|| "ereignis".to_owned())
}

/// Nicht-leerer Text als bekannter Wert, sonst unbekannt.
pub(crate) fn text_wert(wert: Option<&Value>) -> Wert<String> {
    match wert {
        Some(Value::String(text)) if !text.is_empty() => Wert::Bekannt(text.clone()),
        _ => Wert::Unbekannt,
    }
}

/// Exitcode und Signal fuer `run_finished`; `killed`/`timeout` ohne echte
/// Beendigung erhalten ein synthetisches Signal.
pub(crate) fn exit_und_signal(
    ergebnis: &Abschlussergebnis,
    status: LaufEndStatus,
) -> (Option<i64>, Option<String>) {
    let exit = exit_code_aus(ergebnis);
    let mut signal = match ergebnis.beendigung {
        Some(Beendigung::Signal(signal)) => Some(signal_name(signal)),
        _ => None,
    };
    if exit.is_none() && signal.is_none() {
        match status {
            LaufEndStatus::Killed => signal = Some("SIGTERM".to_owned()),
            LaufEndStatus::Timeout => signal = Some("SIGKILL".to_owned()),
            _ => {}
        }
    }
    (exit, signal)
}

/// Echter Exitcode der Kindwurzel, falls es einen gab.
pub(crate) fn exit_code_aus(ergebnis: &Abschlussergebnis) -> Option<i64> {
    match ergebnis.beendigung {
        Some(Beendigung::ExitCode(code)) => Some(i64::from(code)),
        _ => None,
    }
}

fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP".to_owned(),
        2 => "SIGINT".to_owned(),
        3 => "SIGQUIT".to_owned(),
        4 => "SIGILL".to_owned(),
        6 => "SIGABRT".to_owned(),
        8 => "SIGFPE".to_owned(),
        9 => "SIGKILL".to_owned(),
        11 => "SIGSEGV".to_owned(),
        13 => "SIGPIPE".to_owned(),
        14 => "SIGALRM".to_owned(),
        15 => "SIGTERM".to_owned(),
        andere => format!("SIG{andere}"),
    }
}

/// Erster Teil der Abschlussentscheidung, der fuer jedes Backend gleich ist.
pub(crate) enum Vorentscheid {
    /// Status und Detail stehen schon fest.
    Fest(LaufEndStatus, Wert<String>),
    /// Der Lauf endete regulaer und vollstaendig; das Backend entscheidet
    /// anhand von Strom und Exitcode.
    Weiter(Option<i64>),
}

/// Abbruch, Timeout, Laufzeitfehler, Signal und unvollstaendige Ausgabe.
pub(crate) fn vorentscheidung(ergebnis: &Abschlussergebnis) -> Vorentscheid {
    match &ergebnis.grund {
        Grund::Abgebrochen => Vorentscheid::Fest(LaufEndStatus::Killed, Wert::Unbekannt),
        Grund::Timeout => Vorentscheid::Fest(LaufEndStatus::Timeout, Wert::Unbekannt),
        Grund::Fehler(text) => {
            Vorentscheid::Fest(LaufEndStatus::Error, Wert::Bekannt(text.clone()))
        }
        Grund::Beendet => {
            if ergebnis
                .beendigung
                .is_some_and(|wert| matches!(wert, Beendigung::Signal(_)))
            {
                Vorentscheid::Fest(LaufEndStatus::Crashed, Wert::Unbekannt)
            } else if !ergebnis.ausgabe_vollstaendig || ergebnis.ziel_blockiert {
                let detail = ergebnis
                    .ausgabe_detail
                    .clone()
                    .map(Wert::Bekannt)
                    .unwrap_or_else(|| Wert::Bekannt("ziel_blockiert".to_owned()));
                Vorentscheid::Fest(LaufEndStatus::Error, detail)
            } else {
                Vorentscheid::Weiter(exit_code_aus(ergebnis))
            }
        }
    }
}

/// Haengt Zaehler-Teile (`name:<n>`) mit `; ` an das `detail` an.
pub(crate) fn detail_anhaengen(detail: Wert<String>, teile: &[String]) -> Wert<String> {
    if teile.is_empty() {
        return detail;
    }
    let suffix = teile.join("; ");
    match detail {
        Wert::Bekannt(text) if !text.is_empty() => Wert::Bekannt(format!("{text}; {suffix}")),
        Wert::Bekannt(_) => Wert::Bekannt(suffix),
        Wert::Unbekannt => Wert::Bekannt(suffix),
    }
}

/// Bereinigt einen rohen Fehler-/Stderr-Text (entfernt ANSI-Sequenzen und
/// Steuerzeichen, kollabiert Whitespace zu einer Zeile) und kuerzt UTF-8-sicher.
#[must_use]
pub(crate) fn bereinige_fehlertext(raw: &str, max_bytes: usize) -> String {
    let mut ohne_ansi = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for nc in chars.by_ref() {
                    if ('@'..='~').contains(&nc) {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_control() {
            ohne_ansi.push(' ');
        } else {
            ohne_ansi.push(c);
        }
    }
    let kollabiert: String = ohne_ansi.split_whitespace().collect::<Vec<_>>().join(" ");
    if kollabiert.len() <= max_bytes {
        return kollabiert;
    }
    let mut ende = max_bytes;
    while ende > 0 && !kollabiert.is_char_boundary(ende) {
        ende -= 1;
    }
    kollabiert[..ende].to_owned()
}

/// Stores a sanitized `stderr` excerpt (max. 400 bytes) for `run_finished.detail`.
/// Earlier lines (usually the root cause) are preserved; later lines are appended
/// until the budget is exhausted.
pub(crate) fn merke_stderr_auszug(ziel: &mut Option<String>, text: &str) {
    const MAX_STDERR_AUSZUG_BYTES: usize = 400;
    let sauber = bereinige_fehlertext(text, MAX_STDERR_AUSZUG_BYTES);
    if sauber.is_empty() {
        return;
    }
    match ziel {
        None => *ziel = Some(sauber),
        Some(alt) => {
            if alt.len() >= MAX_STDERR_AUSZUG_BYTES {
                return;
            }
            let kombiniert = format!("{alt} | {sauber}");
            if kombiniert.len() <= MAX_STDERR_AUSZUG_BYTES {
                *alt = kombiniert;
            } else {
                let mut ende = MAX_STDERR_AUSZUG_BYTES;
                while ende > 0 && !kombiniert.is_char_boundary(ende) {
                    ende -= 1;
                }
                *alt = kombiniert[..ende].trim_end().to_owned();
            }
        }
    }
}

/// Leitet eine bekannte [`kalnor_protocol::FehlerKlasse`] aus einem Fehler- oder `stderr`-Text ab.
#[must_use]
pub(crate) fn klassifiziere_fehlertext(text: &str) -> Option<kalnor_protocol::FehlerKlasse> {
    use kalnor_protocol::FehlerKlasse;
    let lower = text.to_ascii_lowercase();
    let enthaelt = |muster: &[&str]| muster.iter().any(|m| lower.contains(m));

    if enthaelt(&[
        "context length",
        "context window",
        "prompt is too long",
        "too many tokens",
        "maximum context",
        "token limit",
        "exceeds the maximum",
    ]) {
        return Some(FehlerKlasse::ContextLength);
    }
    if enthaelt(&[
        "unauthorized",
        "unauthenticated",
        "not logged in",
        "authentication",
        "invalid api key",
        "login required",
        "token expired",
        "permission denied",
        "401",
        "403",
        "forbidden",
    ]) {
        return Some(FehlerKlasse::Auth);
    }
    if enthaelt(&[
        "insufficient_quota",
        "billing",
        "credit balance",
        "payment required",
        "402",
    ]) {
        return Some(FehlerKlasse::Billing);
    }
    if enthaelt(&[
        "rate limit",
        "rate_limit",
        "too many requests",
        "429",
        "resource_exhausted",
    ]) {
        return Some(FehlerKlasse::RateLimited);
    }
    if enthaelt(&[
        "quota",
        "usage limit",
        "limit reached",
        "resets at",
        "resets in",
    ]) {
        return Some(FehlerKlasse::QuotaWindow);
    }
    if enthaelt(&[
        "overloaded",
        "over capacity",
        "model capacity",
        "503",
        "529",
        "unavailable",
        "connection reset",
        "stream closed",
        "internal error",
        "500",
        "timed out",
        "timeout",
        "bad gateway",
        "502",
        "504",
    ]) {
        return Some(FehlerKlasse::Overloaded);
    }
    if enthaelt(&[
        "unknown model",
        "invalid model",
        "model not found",
        "unsupported model",
        "invalid argument",
        "invalid_request",
        "unknown flag",
        "invalid flag",
        "flag provided but not defined",
        "400",
    ]) {
        return Some(FehlerKlasse::InvalidRequest);
    }
    if enthaelt(&[
        "content policy",
        "safety",
        "refused by policy",
        "blocked by",
    ]) {
        return Some(FehlerKlasse::Policy);
    }
    None
}

// ---------- Lauf-Kern ----------

/// Mapper-Schnittstelle, die der Lauf-Kern braucht.
#[cfg(target_os = "linux")]
pub(crate) trait StromAbbilder {
    /// Bildet eine vollstaendige stdout-Zeile auf Payloads ab.
    fn zeile(&mut self, line: &str) -> Vec<Payload>;
    /// Zaehlt eine stderr-Zeile.
    fn stderr_zeile(&mut self, bytes: usize);
    /// Nimmt eine rohe stderr-Zeile zur Fehlerdiagnose entgegen (Standard: ignorieren).
    fn stderr_text(&mut self, _text: &str) {}
    /// Bildet eine verworfene, zu lange Zeile ab.
    fn zeile_zu_lang(&self, raw_line: &str) -> Payload;
    /// Baut `run_finished` und liefert zuvor offene Payloads.
    fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>);
    /// Fluechtige Anzeige-Aktionen fuer die Live-Datei (Textdeltas), seit dem letzten Aufruf.
    /// Standard: keine (Adapter ohne Deltas).
    fn live_aktionen(&mut self) -> Vec<LiveAktion> {
        Vec::new()
    }
}

/// Anzeige-Aktion eines Adapters fuer die Live-Datei (Paket R23). Der Text ist bereits durch
/// den Geheimnisfilter gelaufen.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveAktion {
    /// Beginn eines Segments (einer Modellnachricht).
    Start,
    /// Sichtbarer Text des laufenden Segments.
    Text(String),
    /// Ende des Segments: `fertig`, `abbruch` oder `fehler`.
    Ende(&'static str),
}

/// Schreiber der Live-Datei eines CLI-Laufs; gemeinsam fuer Zeilenziel und Abschluss.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub(crate) struct LiveSchreiber {
    datei: Option<crate::live::LiveDatei>,
    seg: u64,
    offen: bool,
}

#[cfg(target_os = "linux")]
impl LiveSchreiber {
    fn oeffnen(wurzel: Option<&std::path::Path>, run_id: &RunId) -> Self {
        LiveSchreiber {
            datei: wurzel.and_then(|w| crate::live::LiveDatei::oeffnen(w, run_id).ok()),
            seg: 0,
            offen: false,
        }
    }

    fn anwenden(&mut self, aktionen: Vec<LiveAktion>) {
        let Some(datei) = &mut self.datei else {
            return;
        };
        for aktion in aktionen {
            match aktion {
                LiveAktion::Start => {
                    if self.offen {
                        datei.ende(self.seg, "fertig");
                        self.seg += 1;
                    }
                    datei.start(self.seg);
                    self.offen = true;
                }
                LiveAktion::Text(text) if self.offen => datei.text(self.seg, &text),
                LiveAktion::Text(_) => {}
                LiveAktion::Ende(grund) if self.offen => {
                    datei.ende(self.seg, grund);
                    self.seg += 1;
                    self.offen = false;
                }
                LiveAktion::Ende(_) => {}
            }
        }
        datei.takt();
    }
}

/// Ein Eingabebild, das dem Modell uebergeben wird.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BildDaten {
    /// MIME-Typ des Bildes (z. B. `image/png`).
    pub mime: String,
    /// Rohe Bildbytes.
    pub daten: Vec<u8>,
}

/// Spezifikation fuer den Lauf-Kern; die Adapter fuellen sie aus ihrer
/// eigenen Spezifikation.
#[derive(Debug, Clone)]
#[cfg(target_os = "linux")]
pub(crate) struct KernSpez {
    pub run_id: RunId,
    pub owner: String,
    pub lease_ms: u64,
    pub actor_id: String,
    pub programm: PathBuf,
    pub argumente: Vec<OsString>,
    pub env_erlaubt: BTreeSet<String>,
    pub env_explizit: BTreeMap<String, String>,
    pub trampolin: PathBuf,
    pub cgroup_wurzel: PathBuf,
    pub arbeitsverzeichnis: PathBuf,
    pub timeout: Option<Duration>,
    pub pid_datei: Option<PathBuf>,
    pub rohstrom_verzeichnis: Option<PathBuf>,
    pub beitritt_frist: Duration,
    pub term_frist: Duration,
    pub kill_frist: Duration,
    pub ausgabe_nachlauf_frist: Duration,
    pub max_zeilenlaenge: usize,
    pub max_zusammenbau: usize,
    /// Freigabe-Ereignisse des Brokers (In-Prozess-Kanal); der Lauf schreibt sie ins Ledger.
    pub freigaben: Option<crate::gateway::FreigabeEmpfaenger>,
    /// Optionale Daten fuer stdin des Kindes (werden geschrieben und mit EOF geschlossen).
    pub stdin_daten: Option<Vec<u8>>,
    /// Optionaler Streaming-Kanal fuer fortlaufende stdin-Nachrichten.
    pub stdin_kanal: Option<crate::typen::StdinKanal>,
    /// Datenordner fuer die Live-Datei (`<daten>/live/<run_id>.jsonl`); `None` ohne Deltas.
    pub live_wurzel: Option<PathBuf>,
}

/// Traegt den Loopback-Egress-Proxy und NO_PROXY in `env_explizit` ein.
#[cfg(target_os = "linux")]
pub(crate) fn setze_egress_proxy_env(env: &mut BTreeMap<String, String>, proxy_url: Option<&str>) {
    let Some(url) = proxy_url.filter(|u| !u.is_empty()) else {
        return;
    };
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
    ] {
        env.insert(var.to_owned(), url.to_owned());
    }
    env.insert("NO_PROXY".to_owned(), "127.0.0.1,localhost".to_owned());
    env.insert("no_proxy".to_owned(), "127.0.0.1,localhost".to_owned());
}

/// Prueft gesetzte Proxy-Variablen: zulaessig ist ausschliesslich `http://127.0.0.1:<port>`
/// mit gueltigem Port > 0, ohne Pfad/Query/Userinfo.
#[cfg(target_os = "linux")]
pub(crate) fn pruefe_egress_proxy_env(env: &BTreeMap<String, String>) -> Vec<String> {
    let mut verstoesse = Vec::new();
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
    ] {
        if let Some(wert) = env.get(var) {
            let port_ok = wert
                .strip_prefix("http://127.0.0.1:")
                .and_then(|rest| rest.parse::<u16>().ok())
                .is_some_and(|p| p > 0);
            if !port_ok && !verstoesse.contains(&"egress_proxy".to_owned()) {
                verstoesse.push("egress_proxy".to_owned());
            }
        }
    }
    verstoesse
}

/// Ergebnis des Lauf-Kerns.
#[cfg(target_os = "linux")]
pub(crate) struct KernErgebnis {
    pub abschluss: Abschlussergebnis,
    pub beendet: LaufBeendet,
    pub lauf_ergebnis: LaufErgebnis,
}

/// Legt den Lauf an, startet den Supervisor, haengt Ereignisse an und
/// schliesst atomar ab. Policy und Argumente sind vorher geprueft.
#[cfg(target_os = "linux")]
pub(crate) fn lauf_kern<L, M, E>(
    lauf: &Arc<L>,
    spez: &KernSpez,
    mapper: M,
    abbruch: &Abbruch,
) -> Result<KernErgebnis, E>
where
    L: LaufSpeicher + Sync + Send + 'static + ?Sized,
    M: StromAbbilder + Send + 'static,
    E: From<ZustandsFehler> + From<LebenszyklusFehler>,
{
    lauf.anlegen(&spez.run_id)?;
    let lease = lauf.lease_nehmen(&spez.run_id, &spez.owner, spez.lease_ms)?;
    lauf.uebergang(&spez.run_id, "starting", 0, lease.epoche, &spez.owner)?;
    lauf.uebergang(&spez.run_id, "running", 1, lease.epoche, &spez.owner)?;

    let seccomp_wrap = match crate::huelle::bwrap_seccomp_vorbereiten(
        &spez.programm,
        &spez.argumente,
        spez.pid_datei.as_deref(),
        spez.run_id.as_str(),
    ) {
        Ok(wrap) => wrap,
        Err(fehler) => {
            return schliesse_fehler(lauf.as_ref(), spez, &lease, &format!("seccomp: {fehler}"));
        }
    };
    let (_seccomp_guard, programm, argumente) = match seccomp_wrap {
        Some((datei, starter, starter_args)) => (Some(datei), starter, starter_args),
        None => (None, spez.programm.clone(), spez.argumente.clone()),
    };

    let konfiguration = baue_supervisor_konfiguration(spez, programm, argumente);
    let mapper = Arc::new(Mutex::new(mapper));
    let anhaeng_fehler = Arc::new(Mutex::new(None::<String>));
    let live = Arc::new(Mutex::new(LiveSchreiber::oeffnen(
        spez.live_wurzel.as_deref(),
        &spez.run_id,
    )));
    let ziel = AbbilderZiel {
        lauf: Arc::clone(lauf),
        run_id: spez.run_id.clone(),
        mapper: Arc::clone(&mapper),
        anhaeng_fehler: Arc::clone(&anhaeng_fehler),
        abbruch: abbruch.clone(),
        actor_id: spez.actor_id.clone(),
        max_zusammenbau: spez.max_zusammenbau,
        stdout_puffer: Vec::new(),
        verwirft_zeile: false,
        live: Arc::clone(&live),
    };

    let erneuerung_verloren = Arc::new(Mutex::new(false));
    let lauf_ergebnis = supervisor_mit_begleitthreads(
        lauf,
        spez,
        lease.epoche,
        konfiguration,
        ziel,
        abbruch,
        &anhaeng_fehler,
        &erneuerung_verloren,
    );

    let abschluss = match lauf_ergebnis {
        Ok(abschluss) => abschluss,
        Err(fehler) => {
            return schliesse_fehler(lauf.as_ref(), spez, &lease, &supervisor_text(&fehler));
        }
    };

    if let Some(detail) = pruefe_lauf_fehler(&abschluss, &anhaeng_fehler, &erneuerung_verloren) {
        return schliesse_fehler(lauf.as_ref(), spez, &lease, &detail);
    }

    schliesse_erfolgreich(lauf.as_ref(), spez, &lease, abschluss, &mapper, &live)
}

#[cfg(target_os = "linux")]
fn baue_supervisor_konfiguration(
    spez: &KernSpez,
    programm: PathBuf,
    argumente: Vec<OsString>,
) -> SupervisorKonfiguration {
    let mut konfiguration =
        SupervisorKonfiguration::neu(programm, spez.trampolin.clone(), spez.run_id.clone());
    konfiguration.argumente = argumente;
    konfiguration.arbeitsverzeichnis = spez.arbeitsverzeichnis.clone();
    konfiguration.cgroup_wurzel = spez.cgroup_wurzel.clone();
    konfiguration.env_erlaubt = spez.env_erlaubt.clone();
    konfiguration.env_explizit = spez.env_explizit.clone();
    konfiguration.timeout = spez.timeout;
    konfiguration.pid_datei = spez.pid_datei.clone();
    konfiguration.rohstrom_verzeichnis = spez.rohstrom_verzeichnis.clone();
    konfiguration.stdin_daten = spez.stdin_daten.clone();
    konfiguration.stdin_kanal = spez.stdin_kanal.clone();
    konfiguration.beitritt_frist = spez.beitritt_frist;
    konfiguration.term_frist = spez.term_frist;
    konfiguration.kill_frist = spez.kill_frist;
    konfiguration.ausgabe_nachlauf_frist = spez.ausgabe_nachlauf_frist;
    konfiguration.max_zeilenlaenge = spez.max_zeilenlaenge;
    // Testhaken nur in Debug-Builds; ein Release-Binary ignoriert die Variable.
    if cfg!(debug_assertions) {
        konfiguration.testhaken_nach_wurzelende =
            std::env::var_os("KALNOR_TEST_SUPERVISOR_NACH_WURZELENDE").map(PathBuf::from);
    }
    konfiguration
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn supervisor_mit_begleitthreads<L, M>(
    lauf: &Arc<L>,
    spez: &KernSpez,
    epoche: u64,
    konfiguration: SupervisorKonfiguration,
    ziel: AbbilderZiel<L, M>,
    abbruch: &Abbruch,
    anhaeng_fehler: &Arc<Mutex<Option<String>>>,
    erneuerung_verloren: &Arc<Mutex<bool>>,
) -> Result<Abschlussergebnis, crate::fehler::SupervisorFehler>
where
    L: LaufSpeicher + Sync + Send + 'static + ?Sized,
    M: StromAbbilder + Send + 'static,
{
    let supervisor = Supervisor::neu(konfiguration);
    let erneuerer_intervall = Duration::from_millis((spez.lease_ms / 3).max(1));
    let (stop_sender, stop_empfaenger) = std::sync::mpsc::sync_channel::<()>(1);
    let run_id = spez.run_id.clone();
    let owner = spez.owner.clone();
    let lease_ms = spez.lease_ms;

    std::thread::scope(|scope| {
        let lauf_thread = Arc::clone(lauf);
        let abbruch_thread = abbruch.clone();
        let verloren_thread = Arc::clone(erneuerung_verloren);
        let erneuerer = scope.spawn(move || {
            loop {
                match stop_empfaenger.recv_timeout(erneuerer_intervall) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let ablauf = Ablaeufe::neu(lauf_thread.as_ref());
                if ablauf
                    .lease_erneuern(&run_id, &owner, epoche, lease_ms)
                    .is_err()
                {
                    abbruch_thread.ausloesen();
                    if let Ok(mut wert) = verloren_thread.lock() {
                        *wert = true;
                    }
                    break;
                }
            }
        });

        let seiten_fertig = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seiten = spez.freigaben.clone().map(|empfaenger| {
            let lauf_seiten = Arc::clone(lauf);
            let fertig = Arc::clone(&seiten_fertig);
            let fehler = Arc::clone(anhaeng_fehler);
            let spez_seiten = spez;
            scope.spawn(move || {
                seitenstrom_einlesen(
                    lauf_seiten.as_ref(),
                    spez_seiten,
                    epoche,
                    &empfaenger,
                    &fertig,
                    &fehler,
                );
            })
        });

        let ergebnis = supervisor.laufen(ziel, abbruch);

        // Nach dem Laufende ein letztes Mal lesen, dann beenden.
        seiten_fertig.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(seiten) = seiten {
            let _ = seiten.join();
        }
        drop(stop_sender);
        let _ = erneuerer.join();

        ergebnis
    })
}

#[cfg(target_os = "linux")]
fn pruefe_lauf_fehler(
    abschluss: &Abschlussergebnis,
    anhaeng_fehler: &Arc<Mutex<Option<String>>>,
    erneuerung_verloren: &Arc<Mutex<bool>>,
) -> Option<String> {
    if let Some(detail) = anhaeng_fehler
        .lock()
        .map(|wert| wert.clone())
        .unwrap_or_else(|_| Some("anhaeng_fehler verriegelt".to_owned()))
    {
        return Some(detail);
    }
    if abschluss.ziel_blockiert {
        return Some("ziel_blockiert".to_owned());
    }
    if erneuerung_verloren
        .lock()
        .map(|wert| *wert)
        .unwrap_or(false)
    {
        return Some("lease_verloren".to_owned());
    }
    bereinigungs_fehler(abschluss)
}

#[cfg(target_os = "linux")]
fn schliesse_erfolgreich<L, M, E>(
    lauf: &L,
    spez: &KernSpez,
    lease: &kalnor_ledger::Lease,
    abschluss: Abschlussergebnis,
    mapper: &Arc<Mutex<M>>,
    live: &Arc<Mutex<LiveSchreiber>>,
) -> Result<KernErgebnis, E>
where
    L: LaufSpeicher + ?Sized,
    M: StromAbbilder,
    E: From<ZustandsFehler> + From<LebenszyklusFehler>,
{
    let (mut beendet, offene) = {
        let mut mapper = match mapper.lock() {
            Ok(mapper) => mapper,
            Err(_) => return schliesse_fehler(lauf, spez, lease, "mapper lock poisoned"),
        };
        let ergebnis = mapper.abschluss(&abschluss);
        let aktionen = mapper.live_aktionen();
        if let Ok(mut live) = live.lock() {
            live.anwenden(aktionen);
        }
        ergebnis
    };
    beendet.detail = detail_mit_diagnose(beendet.detail, &abschluss);

    for payload in offene {
        if let Err(fehler) = lauf.anhaengen(&spez.run_id, &neues_ereignis(&spez.actor_id, payload))
        {
            return schliesse_fehler(lauf, spez, lease, &format!("finalize: {fehler}"));
        }
    }

    let ablauf = Ablaeufe::neu(lauf);
    let lauf_ergebnis = ablauf.abschliessen(
        &spez.run_id,
        &spez.owner,
        lease.epoche,
        &spez.actor_id,
        &jetzt_ts(),
        beendet.clone(),
    )?;

    Ok(KernErgebnis {
        abschluss,
        beendet,
        lauf_ergebnis,
    })
}

/// Uebernimmt die Ereignisse des Brokers ins Ledger; der Lauf bleibt der einzige
/// Schreiber. Eine Anfrage bringt den Lauf nach `waiting_input`, die Entscheidung
/// der letzten offenen Anfrage zurueck nach `running`. Jedes Ereignis wird erst
/// quittiert, wenn die Ledger-Transaktion erfolgreich war; der Broker fuehrt erst
/// danach aus.
#[cfg(target_os = "linux")]
fn seitenstrom_einlesen<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &KernSpez,
    epoche: u64,
    empfaenger: &crate::gateway::FreigabeEmpfaenger,
    fertig: &std::sync::atomic::AtomicBool,
    fehler: &Mutex<Option<String>>,
) {
    use crate::gateway::SeitenEreignis;
    let mut offen: BTreeSet<String> = BTreeSet::new();
    loop {
        let letzte_runde = fertig.load(std::sync::atomic::Ordering::SeqCst);
        loop {
            let anfrage = match empfaenger.lock() {
                Ok(rx) => rx.recv_timeout(Duration::from_millis(50)),
                Err(_) => return,
            };
            let Ok(anfrage) = anfrage else {
                break;
            };
            let ergebnis: Result<(), String> = (|| {
                // Testhaken: Persistenzfehler bei Freigabe-Ereignissen erzwingen.
                if matches!(
                    anfrage.ereignis,
                    SeitenEreignis::Angefragt(_) | SeitenEreignis::Entschieden(_)
                ) && std::env::var_os("KALNOR_TEST_PERSIST_FAIL").is_some()
                {
                    return Err("Ledger not writable (test hook)".to_owned());
                }
                let (payload, nach) = match anfrage.ereignis.clone() {
                    SeitenEreignis::Aufruf(a) => (Payload::ToolCall(a), ""),
                    SeitenEreignis::Ergebnis(r) => (Payload::ToolResult(r), ""),
                    SeitenEreignis::Angefragt(a) => {
                        let id = a.approval_id.clone();
                        (Payload::ApprovalRequested(a), {
                            offen.insert(id);
                            "waiting_input"
                        })
                    }
                    SeitenEreignis::Entschieden(e) => {
                        if !offen.remove(&e.approval_id) {
                            return Err("No open request for this approval".to_owned());
                        }
                        let nach = if offen.is_empty() {
                            "running"
                        } else {
                            "waiting_input"
                        };
                        (Payload::ApprovalDecided(e), nach)
                    }
                };
                seiten_ereignis_anhaengen(lauf, spez, epoche, nach, payload)
            })();
            // Nur Persistenzfehler machen den Lauf zum Fehler; eine unpassende Entscheidung
            // (ohne offene Anfrage) wird lediglich nicht quittiert.
            if let Err(text) = &ergebnis
                && !text.starts_with("No open request")
                && let Ok(mut f) = fehler.lock()
            {
                f.get_or_insert(format!("broker_ereignis: {text}"));
            }
            let _ = anfrage.quittung.send(ergebnis);
        }
        if letzte_runde {
            break;
        }
        // Ist der Sender weg, kehrt `recv_timeout` sofort zurueck.
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Haengt ein Ereignis an und wechselt, wenn der Zustand dazu passt, in
/// derselben Transaktion nach `nach`.
#[cfg(target_os = "linux")]
fn seiten_ereignis_anhaengen<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &KernSpez,
    epoche: u64,
    nach: &str,
    payload: Payload,
) -> Result<(), String> {
    let ereignis = neues_ereignis(&spez.actor_id, payload);
    for _ in 0..3 {
        let zustand = lauf.zustand(&spez.run_id).map_err(|f| f.to_string())?;
        let gueltig = matches!(
            (zustand.zustand.as_str(), nach),
            ("running", "waiting_input") | ("waiting_input", "running")
        );
        let ergebnis = if gueltig {
            lauf.uebergang_mit_ereignis(
                &spez.run_id,
                nach,
                zustand.revision,
                epoche,
                &spez.owner,
                &ereignis,
            )
            .map(|_| ())
            .map_err(|f| f.to_string())
        } else {
            lauf.anhaengen(&spez.run_id, &ereignis)
                .map(|_| ())
                .map_err(|f| f.to_string())
        };
        match ergebnis {
            Ok(()) => return Ok(()),
            Err(text) if !gueltig => return Err(text),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    Err("Transition failed after multiple attempts".to_owned())
}

#[cfg(target_os = "linux")]
fn supervisor_text(fehler: &SupervisorFehler) -> String {
    format!("supervisor: {fehler}")
}

/// Baut einen Abschlussfehler, wenn nach dem Lauf Prozesse ueberlebt haben,
/// das Aufraeumen fehlschlug oder die Lauf-cgroup nicht entfernt wurde.
#[cfg(any(test, target_os = "linux"))]
fn bereinigungs_fehler(abschluss: &Abschlussergebnis) -> Option<String> {
    let mut teile = Vec::new();
    if !abschluss.ueberlebende.is_empty() {
        teile.push(format!("ueberlebende:{}", abschluss.ueberlebende.len()));
    }
    if let Some(fehler) = &abschluss.aufraeum_fehler {
        teile.push(format!("aufraeumen:{fehler}"));
    }
    if !abschluss.cgroup_entfernt {
        teile.push("cgroup_nicht_entfernt".to_owned());
    }
    if teile.is_empty() {
        None
    } else {
        Some(teile.join("; "))
    }
}

/// Haengt die Nachlauf-Diagnose an das `detail` von `run_finished` an.
#[cfg(target_os = "linux")]
fn detail_mit_diagnose(detail: Wert<String>, abschluss: &Abschlussergebnis) -> Wert<String> {
    detail_anhaengen(detail, &[diagnose_detail(abschluss)])
}

/// Baut den kompakten Diagnosetext aus den Nachlauf-Feldern.
#[cfg(target_os = "linux")]
fn diagnose_detail(abschluss: &Abschlussergebnis) -> String {
    if abschluss.rest_nach_wurzel.is_empty() {
        return format!("nachlauf_ms:{}", abschluss.nachlauf_ms);
    }
    let namen: Vec<String> = abschluss
        .rest_nach_wurzel
        .iter()
        .map(|prozess| prozess.comm.clone())
        .collect();
    format!(
        "rest_nach_wurzel:{}[{}]; nachlauf_ms:{}; cgroup_kill:{}",
        abschluss.rest_nach_wurzel.len(),
        namen.join(","),
        abschluss.nachlauf_ms,
        abschluss.cgroup_kill,
    )
}

/// Aktueller Zeitstempel als RFC 3339 UTC.
#[cfg(target_os = "linux")]
pub(crate) fn jetzt_ts() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_owned())
}

/// Schliesst einen Lauf nach einem Laufzeitfehler atomar als `error` ab und
/// gibt den gehaltenen Lease frei. Der Lauf bleibt nie `running`.
#[cfg(target_os = "linux")]
fn schliesse_fehler<L, E>(
    lauf: &L,
    spez: &KernSpez,
    lease: &Lease,
    detail: &str,
) -> Result<KernErgebnis, E>
where
    L: LaufSpeicher + ?Sized,
    E: From<ZustandsFehler> + From<LebenszyklusFehler>,
{
    let beendet = LaufBeendet {
        status: LaufEndStatus::Error,
        exit_code: None,
        signal: None,
        detail: Wert::Bekannt(detail.to_owned()),
        reported_cost_micro_usd: None,
        failure: None,
    };
    let abschluss = Abschlussergebnis {
        beendigung: None,
        grund: Grund::Fehler(detail.to_owned()),
        ausgabe_vollstaendig: false,
        ausgabe_detail: Some(detail.to_owned()),
        dauer_ms: 0,
        ueberlebende: Vec::new(),
        ziel_blockiert: false,
        aufraeum_fehler: None,
        cgroup_entfernt: false,
        rest_nach_wurzel: Vec::new(),
        nachlauf_ms: 0,
        cgroup_kill: false,
    };
    let ablauf = Ablaeufe::neu(lauf);
    let lauf_ergebnis = match ablauf.abschliessen(
        &spez.run_id,
        &spez.owner,
        lease.epoche,
        &spez.actor_id,
        &jetzt_ts(),
        beendet.clone(),
    ) {
        Ok(ergebnis) => ergebnis,
        Err(LebenszyklusFehler::Zustand(
            ZustandsFehler::LeaseBelegt { .. } | ZustandsFehler::VeralteteEpoche { .. },
        )) => {
            let neuer_lease = lauf.lease_uebernehmen(&spez.run_id, &spez.owner, spez.lease_ms)?;
            ablauf.abschliessen(
                &spez.run_id,
                &spez.owner,
                neuer_lease.epoche,
                &spez.actor_id,
                &jetzt_ts(),
                beendet.clone(),
            )?
        }
        Err(fehler) => return Err(fehler.into()),
    };
    Ok(KernErgebnis {
        abschluss,
        beendet,
        lauf_ergebnis,
    })
}

#[cfg(target_os = "linux")]
fn neues_ereignis(actor_id: &str, payload: Payload) -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: jetzt_ts(),
        actor_id: actor_id.to_owned(),
        payload,
    }
}

/// ZeilenZiel-Adapter, der Zeilen mappt und die entstehenden Ereignisse sofort
/// an den Lauf-Speicher anhaengt. Ein Anhaengefehler loest das Abbruch-Handle
/// aus und wird nach Laufende als Abschlussfehler gemeldet.
#[cfg(target_os = "linux")]
struct AbbilderZiel<L: LaufSpeicher + ?Sized, M: StromAbbilder> {
    lauf: Arc<L>,
    run_id: RunId,
    mapper: Arc<Mutex<M>>,
    anhaeng_fehler: Arc<Mutex<Option<String>>>,
    abbruch: Abbruch,
    actor_id: String,
    max_zusammenbau: usize,
    stdout_puffer: Vec<u8>,
    verwirft_zeile: bool,
    live: Arc<Mutex<LiveSchreiber>>,
}

#[cfg(target_os = "linux")]
impl<L: LaufSpeicher + ?Sized, M: StromAbbilder> ZeilenZiel for AbbilderZiel<L, M> {
    fn zeile(&mut self, zeile: Zeile) {
        if zeile.kanal == Kanal::Stderr {
            let text = String::from_utf8_lossy(&zeile.inhalt);
            if let Ok(mut mapper) = self.mapper.lock() {
                mapper.stderr_zeile(zeile.inhalt.len());
                mapper.stderr_text(&text);
            }
            return;
        }

        if self.verwirft_zeile {
            if zeile.zeile_endet {
                self.verwirft_zeile = false;
            }
            return;
        }

        self.stdout_puffer.extend_from_slice(&zeile.inhalt);
        if self.stdout_puffer.len() > self.max_zusammenbau {
            let mut roh = self.stdout_puffer.clone();
            roh.truncate(self.max_zusammenbau);
            self.stdout_puffer.clear();
            let text = String::from_utf8_lossy(&roh).into_owned();
            let payload = {
                let Ok(mapper) = self.mapper.lock() else {
                    self.verwirft_zeile = true;
                    return;
                };
                mapper.zeile_zu_lang(&text)
            };
            self.mappe_payloads(vec![payload]);
            self.verwirft_zeile = true;
            return;
        }

        if zeile.zeile_endet {
            let inhalt = std::mem::take(&mut self.stdout_puffer);
            let text = String::from_utf8_lossy(&inhalt).into_owned();
            let Ok(mut mapper) = self.mapper.lock() else {
                return;
            };
            let payloads = mapper.zeile(&text);
            let aktionen = mapper.live_aktionen();
            drop(mapper);
            if !aktionen.is_empty()
                && let Ok(mut live) = self.live.lock()
            {
                live.anwenden(aktionen);
            }
            self.mappe_payloads(payloads);
        }
    }
}

#[cfg(target_os = "linux")]
impl<L: LaufSpeicher + ?Sized, M: StromAbbilder> AbbilderZiel<L, M> {
    fn mappe_payloads(&mut self, payloads: Vec<Payload>) {
        for payload in payloads {
            if self.anhaeng_gescheitert() {
                return;
            }
            let ereignis = neues_ereignis(&self.actor_id, payload);
            if let Err(fehler) = self.lauf.anhaengen(&self.run_id, &ereignis) {
                self.abbruch.ausloesen();
                if let Ok(mut wert) = self.anhaeng_fehler.lock() {
                    wert.get_or_insert_with(|| format!("events: {fehler}"));
                }
                return;
            }
        }
    }

    fn anhaeng_gescheitert(&self) -> bool {
        self.anhaeng_fehler
            .lock()
            .map(|wert| wert.is_some())
            .unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::{Vorentscheid, bereinigungs_fehler, vorentscheidung};
    use crate::typen::{Abschlussergebnis, Beendigung, Grund, Ueberlebender};
    use kalnor_protocol::ereignis::LaufEndStatus;

    fn ergebnis() -> Abschlussergebnis {
        Abschlussergebnis {
            beendigung: Some(Beendigung::ExitCode(0)),
            grund: Grund::Beendet,
            ausgabe_vollstaendig: true,
            ausgabe_detail: None,
            dauer_ms: 0,
            ueberlebende: Vec::new(),
            ziel_blockiert: false,
            aufraeum_fehler: None,
            cgroup_entfernt: true,
            rest_nach_wurzel: Vec::new(),
            nachlauf_ms: 0,
            cgroup_kill: false,
        }
    }

    #[test]
    fn sauberes_ergebnis_hat_keinen_bereinigungsfehler() {
        assert_eq!(bereinigungs_fehler(&ergebnis()), None);
    }

    #[test]
    fn ueberlebende_erzwingen_fehler_detail() {
        let mut wert = ergebnis();
        wert.ueberlebende = vec![Ueberlebender {
            pid: 42,
            startzeit: 7,
            ist_wurzel: false,
        }];
        assert_eq!(
            bereinigungs_fehler(&wert),
            Some("ueberlebende:1".to_owned())
        );
    }

    #[test]
    fn aufraeumfehler_erzwingt_fehler_detail() {
        let mut wert = ergebnis();
        wert.aufraeum_fehler = Some("rmdir fehlgeschlagen".to_owned());
        assert_eq!(
            bereinigungs_fehler(&wert),
            Some("aufraeumen:rmdir fehlgeschlagen".to_owned())
        );
    }

    #[test]
    fn nicht_entfernte_cgroup_erzwingt_fehler_detail() {
        let mut wert = ergebnis();
        wert.cgroup_entfernt = false;
        assert_eq!(
            bereinigungs_fehler(&wert),
            Some("cgroup_nicht_entfernt".to_owned())
        );
    }

    #[test]
    fn mehrere_ursachen_werden_im_detail_vereint() {
        let mut wert = ergebnis();
        wert.ueberlebende = vec![Ueberlebender {
            pid: 1,
            startzeit: 2,
            ist_wurzel: true,
        }];
        wert.cgroup_entfernt = false;
        assert_eq!(
            bereinigungs_fehler(&wert),
            Some("ueberlebende:1; cgroup_nicht_entfernt".to_owned())
        );
    }

    #[test]
    fn vorentscheidung_trennt_feste_und_regulaere_enden() {
        assert!(matches!(
            vorentscheidung(&ergebnis()),
            Vorentscheid::Weiter(Some(0))
        ));
        let mut wert = ergebnis();
        wert.beendigung = Some(Beendigung::Signal(9));
        assert!(matches!(
            vorentscheidung(&wert),
            Vorentscheid::Fest(LaufEndStatus::Crashed, _)
        ));
        let mut wert = ergebnis();
        wert.grund = Grund::Timeout;
        assert!(matches!(
            vorentscheidung(&wert),
            Vorentscheid::Fest(LaufEndStatus::Timeout, _)
        ));
        let mut wert = ergebnis();
        wert.ausgabe_vollstaendig = false;
        assert!(matches!(
            vorentscheidung(&wert),
            Vorentscheid::Fest(LaufEndStatus::Error, _)
        ));
    }

    #[test]
    fn bereinigt_und_klassifiziert_fehlertexte_zuverlaessig() {
        let sauber =
            super::bereinige_fehlertext("\x1b[31mError:\x1b[0m\tcontext\nwindow   exceeded!", 300);
        assert_eq!(sauber, "Error: context window exceeded!");
        assert_eq!(
            super::klassifiziere_fehlertext(&sauber),
            Some(kalnor_protocol::FehlerKlasse::ContextLength)
        );
        assert_eq!(
            super::klassifiziere_fehlertext("HTTP 401 unauthorized: invalid api key"),
            Some(kalnor_protocol::FehlerKlasse::Auth)
        );
        assert_eq!(
            super::klassifiziere_fehlertext("429 too many requests"),
            Some(kalnor_protocol::FehlerKlasse::RateLimited)
        );
        assert_eq!(
            super::klassifiziere_fehlertext("503 service overloaded"),
            Some(kalnor_protocol::FehlerKlasse::Overloaded)
        );
        assert_eq!(
            super::klassifiziere_fehlertext("unknown model: foo-bar"),
            Some(kalnor_protocol::FehlerKlasse::InvalidRequest)
        );
        let mut auszug = None;
        super::merke_stderr_auszug(
            &mut auszug,
            "Error: API call failed (429 RESOURCE_EXHAUSTED): quota exceeded for claude-opus-5-5-high",
        );
        super::merke_stderr_auszug(&mut auszug, &"x".repeat(380));
        super::merke_stderr_auszug(&mut auszug, "see log file for details");
        let gemerkt = auszug.unwrap();
        assert!(
            gemerkt.starts_with("Error: API call failed (429 RESOURCE_EXHAUSTED)"),
            "{gemerkt}"
        );
        assert!(gemerkt.len() <= 400, "len={}", gemerkt.len());
    }
}
