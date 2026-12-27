//! Synchroner HTTP-Client auf Basis von `ureq`.

use std::io::{self, Read as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use kalnor_runner::Abbruch;
use serde_json::{Value, json};

use crate::anthropic;
use crate::fehler::ProviderFehler;
use crate::fehlerklasse;
use crate::sse::{Aggregat, Rahmen, SseLeser, StromFehler, ThinkFilter};
use kalnor_sandbox::Vertraulichkeitsklasse;

use crate::profil::{
    AnbieterProfil, AuthArt, NAME_LOKAL, Protokoll, ReasoningRegel, externe_url_pruefen,
    loopback_url_pruefen,
};

/// Standard-Timeout fuer Verbindung und Antwort (300 s).
pub const TIMEOUT_STANDARD: Duration = Duration::from_secs(300);

/// Eine empfangene HTTP-Antwort, unabhaengig vom Status.
#[derive(Debug, Clone)]
pub struct ApiAntwort {
    /// HTTP-Statuscode der Antwort.
    pub status: u16,
    /// Geparster JSON-Antwortkoerper (oder `Null` bei nicht-JSON).
    pub koerper: Value,
    /// Optionaler Fehlercode aus der API-Antwort.
    pub fehler_code: Option<String>,
    /// Redigierter Fehlertext aus der Antwort.
    pub fehler_text: String,
    /// Wert des `Retry-After`-Headers in Sekunden.
    pub retry_after: Option<u64>,
}

/// Leerlauffrist eines Stroms: so lange darf kein Byte (auch kein Keep-Alive-Kommentar)
/// ankommen, danach endet der Strom mit `stromfehler:leerlauf`.
pub const STROM_LEERLAUF: Duration = Duration::from_secs(60);

/// Leerlauffrist; in Tests ueber `KALNOR_TEST_STREAM_IDLE_MS` verkuerzbar (nur Debug-Builds).
#[must_use]
pub fn strom_leerlauf() -> Duration {
    if cfg!(debug_assertions)
        && let Ok(wert) = std::env::var("KALNOR_TEST_STREAM_IDLE_MS")
        && let Ok(ms) = wert.parse::<u64>()
    {
        return Duration::from_millis(ms);
    }
    STROM_LEERLAUF
}

/// Ereignis eines laufenden Stroms fuer die Anzeige.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StromEreignis {
    /// Sichtbarer Text (ohne `<think>`-Bloecke bei Profil `NichtAusgeben`).
    Text(String),
    /// Takt des Transports (alle 50 ms ohne Daten): Gelegenheit zum Schreiben.
    Takt,
}

/// Wie ein Strom endete.
#[derive(Debug, Clone, PartialEq)]
pub enum StromEnde {
    /// `[DONE]` bzw. eine vollstaendige JSON-Antwort.
    Regulaer,
    /// Verbindung zu Ende ohne `[DONE]`, aber mit `finish_reason`.
    OhneDone,
    /// Fehler oder Abbruch nach dem ersten Inhalt; das Aggregat haelt den Teil.
    Fehler(ProviderFehler),
}

/// Ergebnis eines Stroms: das Aggregat in der Form des JSON-Bodys.
#[derive(Debug)]
pub struct StromAbschluss {
    /// Aggregierte Antwort in der Form eines regulaeren JSON-Bodys.
    pub antwort: ApiAntwort,
    /// Abschlussart des Stroms.
    pub ende: StromEnde,
    /// Zeit bis zum ersten Inhalt in Millisekunden.
    pub erste_ms: Option<u64>,
    /// Anzahl der `data`-Rahmen.
    pub rahmen: u64,
}

/// Sichtbarer Text einer fertigen Antwort (fuer den Fallback ohne Strom).
#[must_use]
pub fn sichtbarer_text(profil: &AnbieterProfil, koerper: &Value) -> String {
    let text = koerper
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if matches!(profil.reasoning, ReasoningRegel::NichtAusgeben) {
        let mut filter = ThinkFilter::neu();
        let mut aus = filter.push(text);
        aus.push_str(&filter.ende());
        aus
    } else {
        text.to_owned()
    }
}

/// Transport fuer Chat-Completions-Anfragen; Tests koennen eine Attrappe
/// einsetzen, ohne echte Sockets zu oeffnen. Das Profil entscheidet ueber den
/// Authorization-Header und die Fehlerabbildung.
pub trait ChatTransport {
    /// Sendet einen JSON-POST; der Schluessel geht nur als Authorization-Header
    /// (`AuthArt::Bearer`) bzw. `x-api-key` (`AuthArt::XApiKey`) mit.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler` bei ungueltiger Konfiguration, Netzwerk- oder
    /// Transportfehlern.
    fn post_json(
        &self,
        url: &str,
        profil: &AnbieterProfil,
        schluessel: &str,
        koerper: &Value,
    ) -> Result<ApiAntwort, ProviderFehler>;

    /// Sendet einen JSON-POST mit `stream:true` und meldet sichtbaren Text laufend an
    /// `ereignis`. Die Standardimplementierung nutzt `post_json` und meldet den fertigen
    /// Inhalt als ein einziges `Text` (Attrappen und Server ohne SSE). Fehler vor dem
    /// ersten Inhalt sind `Err`; danach steht der Fehler in `StromAbschluss::ende`.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler` bei Abbruch, Zeitueberschreitung, Leerlauf,
    /// ungueltigen Stromrahmen oder Transportfehlern vor dem ersten Inhalt.
    #[allow(clippy::too_many_arguments)]
    fn post_stream(
        &self,
        url: &str,
        profil: &AnbieterProfil,
        schluessel: &str,
        koerper: &Value,
        ereignis: &mut dyn FnMut(StromEreignis),
        _abbruch: &Abbruch,
        _frist_ende: Option<Instant>,
    ) -> Result<StromAbschluss, ProviderFehler> {
        let antwort = self.post_json(url, profil, schluessel, koerper)?;
        let text = sichtbarer_text(profil, &antwort.koerper);
        if (200..300).contains(&antwort.status) && !text.is_empty() {
            ereignis(StromEreignis::Text(text));
        }
        Ok(StromAbschluss {
            antwort,
            ende: StromEnde::Regulaer,
            erste_ms: None,
            rahmen: 0,
        })
    }
}

/// Einfacher POST-Client mit konfigurierbaren Timeouts.
pub struct HttpClient {
    /// Agent fuer externe Anbieter, ohne Weiterleitungen.
    agent: ureq::Agent,
    /// Agent fuer die Klasse `local`, ebenfalls ohne Weiterleitungen.
    agent_lokal: ureq::Agent,
    /// Wie `agent` fuer Stroeme: ohne Frist fuer den ganzen Body (Leerlauf und Laufzeit
    /// begrenzt der Aufrufer).
    agent_strom: ureq::Agent,
    /// Wie `agent_lokal` fuer Stroeme.
    agent_strom_lokal: ureq::Agent,
}

impl HttpClient {
    /// Baut den Client mit Verbindungs- und Antwort-Timeout.
    #[must_use]
    pub fn neu(verbindung: Duration, antwort: Duration) -> HttpClient {
        // Keine Weiterleitungen, auch nicht fuer externe Anbieter: ein Schluessel
        // darf nie an einen anderen Host gehen als den konfigurierten (S4).
        // ureq 3.5.1 sendet Authorization bei einer Weiterleitung zwar nie mit
        // (`RedirectAuthHeaders::Never`, Standard), die Grenze gilt aber
        // unabhaengig davon.
        let bauen = || -> ureq::Agent {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(verbindung))
                .timeout_recv_body(Some(antwort))
                .max_redirects(0)
                .build()
                .into()
        };
        let bauen_strom = || -> ureq::Agent {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(verbindung))
                .timeout_recv_response(Some(antwort))
                .timeout_recv_body(None)
                .max_redirects(0)
                .build()
                .into()
        };
        HttpClient {
            agent: bauen(),
            agent_lokal: bauen(),
            agent_strom: bauen_strom(),
            agent_strom_lokal: bauen_strom(),
        }
    }

    /// Pruefungen vor jeder Anfrage; liefert `true` fuer die Klasse `local`.
    fn pruefen(
        &self,
        url: &str,
        profil: &AnbieterProfil,
        schluessel: &str,
    ) -> Result<bool, ProviderFehler> {
        // Sicherheitsgrenze: Klasse local geht nur an Loopback, ohne Umleitung.
        let lokal = profil.klasse == Vertraulichkeitsklasse::LocalOnly;
        if lokal {
            loopback_url_pruefen(url).map_err(|e| ProviderFehler::NichtLoopback(e.to_string()))?;
        } else {
            // S1 vor jeder Anfrage: https ausser Loopback und, ohne Schluessel, privaten
            // Adressliteralen; ein Schluessel geht nie im Klartext ueber ein Netz.
            externe_url_pruefen(url, profil.auth.mit_schluessel())
                .map_err(|grund| ProviderFehler::Bedienung(format!("provider address {grund}")))?;
        }
        // Ein Schluessel mit Steuerzeichen waere ein ungueltiger Header; die Meldung nennt
        // den Wert nicht.
        if schluessel.chars().any(char::is_control) {
            return Err(ProviderFehler::Bedienung(
                "Key contains control characters or newlines".to_owned(),
            ));
        }
        Ok(lokal)
    }

    /// Sendet einen JSON-POST. Der Schluessel wird nie protokolliert; nur
    /// dieser Aufruf haelt ihn kurz.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler` bei ungueltiger Konfiguration, Netzwerk- oder
    /// Transportfehlern.
    pub fn post(
        &self,
        url: &str,
        profil: &AnbieterProfil,
        schluessel: &str,
        koerper: &Value,
    ) -> Result<ApiAntwort, ProviderFehler> {
        self.post_json(url, profil, schluessel, koerper)
    }
}

impl ChatTransport for HttpClient {
    fn post_json(
        &self,
        url: &str,
        profil: &AnbieterProfil,
        schluessel: &str,
        koerper: &Value,
    ) -> Result<ApiAntwort, ProviderFehler> {
        let anthropic = profil.protokoll == Protokoll::AnthropicMessages;
        let text = if anthropic {
            serde_json::to_string(&anthropic::anfrage_umsetzen(profil, koerper))?
        } else {
            serde_json::to_string(koerper)?
        };
        let agent = if self.pruefen(url, profil, schluessel)? {
            &self.agent_lokal
        } else {
            &self.agent
        };
        let mut response = senden(agent, url, profil, schluessel, &text)?;

        let status = response.status().as_u16();
        let retry_after = retry_after(&response);
        let body_text = response
            .body_mut()
            .read_to_string()
            .map_err(|fehler| ProviderFehler::Netzwerk(fehler.to_string()))?;
        let (mut koerper, fehler_code, fehler_text) = zerlege_koerper(&body_text);
        if anthropic && (200..300).contains(&status) && !anthropic::antwort_umsetzen(&mut koerper) {
            // Eine 2xx-Antwort ohne `content`-Liste (auch eine OpenAI-foermige) ist keine
            // Messages-Antwort: kein stilles Weiterreichen.
            return Err(ProviderFehler::Http {
                status,
                code: Some("invalid_response".to_owned()),
                detail: "Response missing content list (not a Messages API response)".to_owned(),
                klasse: kalnor_protocol::FehlerKlasse::Other,
                retry_after: None,
            });
        }
        Ok(ApiAntwort {
            status,
            koerper,
            fehler_code,
            fehler_text,
            retry_after,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn post_stream(
        &self,
        url: &str,
        profil: &AnbieterProfil,
        schluessel: &str,
        koerper: &Value,
        ereignis: &mut dyn FnMut(StromEreignis),
        abbruch: &Abbruch,
        frist_ende: Option<Instant>,
    ) -> Result<StromAbschluss, ProviderFehler> {
        let anthropic = profil.protokoll == Protokoll::AnthropicMessages;
        let text = if anthropic {
            serde_json::to_string(&anthropic::anfrage_umsetzen(profil, koerper))?
        } else {
            serde_json::to_string(koerper)?
        };
        let agent = if self.pruefen(url, profil, schluessel)? {
            self.agent_strom_lokal.clone()
        } else {
            self.agent_strom.clone()
        };
        // Der Arbeitsfaden sendet die Anfrage und liest den Body; dieser Faden wertet aus,
        // damit Abbruch, Zeitlimit und Leerlauf auch bei blockiertem Lesen greifen. Ein
        // blockierter Lesefaden bleibt bei Abbruch als Waise zurueck und endet mit der
        // Verbindung bzw. dem Prozess.
        let (sender, empfaenger) = channel::<Roh>();
        let stopp = Arc::new(AtomicBool::new(false));
        {
            let stopp = Arc::clone(&stopp);
            let profil = profil.clone();
            let url = url.to_owned();
            let schluessel = schluessel.to_owned();
            std::thread::spawn(move || {
                lese_strom(&agent, &url, &profil, &schluessel, &text, &sender, &stopp);
            });
        }
        let ergebnis = werte_strom_aus(
            profil,
            &empfaenger,
            ereignis,
            abbruch,
            frist_ende,
            strom_leerlauf(),
        );
        stopp.store(true, Ordering::Relaxed);
        ergebnis
    }
}

/// Sendet die Anfrage; gemeinsam fuer JSON und Strom.
fn senden(
    agent: &ureq::Agent,
    url: &str,
    profil: &AnbieterProfil,
    schluessel: &str,
    text: &str,
) -> Result<ureq::http::Response<ureq::Body>, ProviderFehler> {
    let mut request = agent.post(url).header("Content-Type", "application/json");
    if !schluessel.is_empty() {
        match profil.auth {
            AuthArt::Bearer => {
                request = request.header("Authorization", format!("Bearer {schluessel}"));
            }
            AuthArt::XApiKey => request = request.header("x-api-key", schluessel),
            AuthArt::Kein => {}
        }
    }
    if profil.protokoll == Protokoll::AnthropicMessages && !profil.anthropic_version.is_empty() {
        request = request.header("anthropic-version", profil.anthropic_version.as_str());
    }
    for (name, wert) in &profil.extra_headers {
        request = request.header(name.as_str(), wert.as_str());
    }
    request
        .send(text)
        .map_err(|fehler| netz_fehler(profil, fehler))
}

/// Nachrichten des Lesefadens an die Auswertung.
enum Roh {
    Kopf {
        status: u16,
        sse: bool,
        retry_after: Option<u64>,
    },
    Bytes(Vec<u8>),
    Ende,
    Fehler(ProviderFehler),
}

/// Arbeitsfaden: Anfrage senden, Kopf melden, Body in Stuecken weiterreichen.
fn lese_strom(
    agent: &ureq::Agent,
    url: &str,
    profil: &AnbieterProfil,
    schluessel: &str,
    text: &str,
    sender: &std::sync::mpsc::Sender<Roh>,
    stopp: &AtomicBool,
) {
    let response = match senden(agent, url, profil, schluessel, text) {
        Ok(response) => response,
        Err(fehler) => {
            let _ = sender.send(Roh::Fehler(fehler));
            return;
        }
    };
    let status = response.status().as_u16();
    let sse = response
        .headers()
        .get("content-type")
        .and_then(|wert| wert.to_str().ok())
        .is_some_and(|wert| wert.to_ascii_lowercase().contains("text/event-stream"));
    let retry_after = retry_after(&response);
    if sender
        .send(Roh::Kopf {
            status,
            sse,
            retry_after,
        })
        .is_err()
    {
        return;
    }
    let mut leser = response.into_body().into_reader();
    let mut puffer = [0_u8; 8192];
    loop {
        if stopp.load(Ordering::Relaxed) {
            return;
        }
        match leser.read(&mut puffer) {
            Ok(0) => {
                let _ = sender.send(Roh::Ende);
                return;
            }
            Ok(n) => {
                if sender.send(Roh::Bytes(puffer[..n].to_vec())).is_err() {
                    return;
                }
            }
            Err(fehler) if fehler.kind() == io::ErrorKind::Interrupted => {}
            Err(fehler) => {
                let _ = sender.send(Roh::Fehler(ProviderFehler::Netzwerk(fehler.to_string())));
                return;
            }
        }
    }
}

/// Grenze fuer einen Body ohne SSE (JSON-Antwort oder Fehlerbody).
const BODY_MAX: usize = 10 * 1024 * 1024;

/// Aggregat je Wire-Protokoll: OpenAI-Chunks oder Anthropic-Messages-Ereignisse.
enum StromAggregat {
    OpenAi(Aggregat),
    Anthropic(anthropic::AnthropicStromAggregat),
}

impl StromAggregat {
    fn neu(profil: &AnbieterProfil) -> Self {
        if profil.protokoll == Protokoll::AnthropicMessages {
            StromAggregat::Anthropic(anthropic::AnthropicStromAggregat::neu())
        } else {
            StromAggregat::OpenAi(Aggregat::neu(matches!(
                profil.reasoning,
                ReasoningRegel::NichtAusgeben
            )))
        }
    }

    fn rahmen(&mut self, json_text: &str) -> Result<Option<String>, StromFehler> {
        match self {
            StromAggregat::OpenAi(agg) => agg.rahmen(json_text),
            StromAggregat::Anthropic(agg) => agg.rahmen(json_text),
        }
    }

    fn inhalt_gesehen(&self) -> bool {
        match self {
            StromAggregat::OpenAi(agg) => agg.inhalt_gesehen(),
            StromAggregat::Anthropic(agg) => agg.inhalt_gesehen(),
        }
    }

    fn hat_ende(&self) -> bool {
        match self {
            StromAggregat::OpenAi(agg) => agg.hat_ende(),
            StromAggregat::Anthropic(agg) => agg.hat_ende(),
        }
    }

    /// Ende im Protokoll selbst (`message_stop`); OpenAI meldet es als `[DONE]`-Rahmen.
    fn ist_fertig(&self) -> bool {
        match self {
            StromAggregat::OpenAi(_) => false,
            StromAggregat::Anthropic(agg) => agg.ist_fertig(),
        }
    }

    fn text_ende(&mut self) -> String {
        match self {
            StromAggregat::OpenAi(agg) => agg.text_ende(),
            StromAggregat::Anthropic(_) => String::new(),
        }
    }

    fn koerper(&self) -> Value {
        match self {
            StromAggregat::OpenAi(agg) => agg.koerper(),
            StromAggregat::Anthropic(agg) => agg.koerper(),
        }
    }
}

/// Wertet die Nachrichten des Lesefadens aus: SSE-Rahmen, Aggregat, Anzeige-Ereignisse.
fn werte_strom_aus(
    profil: &AnbieterProfil,
    empfaenger: &std::sync::mpsc::Receiver<Roh>,
    ereignis: &mut dyn FnMut(StromEreignis),
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    leerlauf: Duration,
) -> Result<StromAbschluss, ProviderFehler> {
    let start = Instant::now();
    let mut zuletzt = Instant::now();
    let mut kopf: Option<(u16, bool, Option<u64>)> = None;
    let mut leser = SseLeser::neu();
    let mut agg = StromAggregat::neu(profil);
    let mut body: Vec<u8> = Vec::new();
    let mut rahmen_zahl = 0_u64;
    let mut erste_ms: Option<u64> = None;
    let mut fertig = false;
    // Ende der Schleife: None = Verbindung zu Ende, Some = Abbruchgrund.
    let mut fehler: Option<ProviderFehler> = None;
    let mut verbindung_zu = false;

    'strom: loop {
        if let Some(grund) =
            strom_abbruch_grund(abbruch, frist_ende, kopf.is_some(), zuletzt, leerlauf)
        {
            fehler = Some(grund);
            break;
        }
        let nachricht = match empfaenger.recv_timeout(Duration::from_millis(50)) {
            Ok(nachricht) => nachricht,
            Err(RecvTimeoutError::Timeout) => {
                ereignis(StromEreignis::Takt);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                fehler = Some(ProviderFehler::Netzwerk(
                    "Transport thread exited without response".to_owned(),
                ));
                break;
            }
        };
        zuletzt = Instant::now();
        match nachricht {
            Roh::Kopf {
                status,
                sse,
                retry_after,
            } => kopf = Some((status, sse, retry_after)),
            Roh::Fehler(f) => {
                fehler = Some(f);
                break;
            }
            Roh::Ende => {
                verbindung_zu = true;
                break;
            }
            Roh::Bytes(bytes) => {
                match strom_bytes_verarbeiten(
                    profil,
                    kopf,
                    &bytes,
                    &mut body,
                    &mut leser,
                    &mut agg,
                    &mut rahmen_zahl,
                    &mut erste_ms,
                    start,
                    ereignis,
                ) {
                    Some(Ok(())) => {
                        fertig = true;
                        break 'strom;
                    }
                    Some(Err(f)) => {
                        fehler = Some(f);
                        break 'strom;
                    }
                    None => {}
                }
            }
        }
    }

    let (status, sse, retry_after) = kopf.unwrap_or((0, false, None));
    // Kein Kopf: Fehler vor der Antwort; der Aufrufer wiederholt nach den normalen Regeln.
    let Some(_) = kopf else {
        return Err(fehler.unwrap_or_else(|| {
            ProviderFehler::Netzwerk("Connection closed without response".to_owned())
        }));
    };
    if !sse || !(200..300).contains(&status) {
        return strom_nicht_sse_abschliessen(profil, status, retry_after, &body, fehler, ereignis);
    }
    strom_sse_abschliessen(
        profil,
        status,
        retry_after,
        &mut leser,
        &mut agg,
        verbindung_zu,
        fertig,
        fehler,
        rahmen_zahl,
        erste_ms,
        ereignis,
    )
}

fn strom_abbruch_grund(
    abbruch: &Abbruch,
    frist_ende: Option<Instant>,
    hat_kopf: bool,
    zuletzt: Instant,
    leerlauf: Duration,
) -> Option<ProviderFehler> {
    if abbruch.ist_gesetzt() {
        Some(ProviderFehler::Abgebrochen)
    } else if frist_ende.is_some_and(|ende| Instant::now() >= ende) {
        Some(ProviderFehler::Zeitueberschritten)
    } else if hat_kopf && zuletzt.elapsed() >= leerlauf {
        Some(ProviderFehler::Strom("leerlauf".to_owned()))
    } else {
        None
    }
}

/// Verarbeitet einen Byte-Block im Strom. `Some(Ok(()))` bedeutet regulaeres Ende,
/// `Some(Err(f))` einen Abbruchfehler, `None` normales Weiterlesen.
#[allow(clippy::too_many_arguments)]
fn strom_bytes_verarbeiten(
    profil: &AnbieterProfil,
    kopf: Option<(u16, bool, Option<u64>)>,
    bytes: &[u8],
    body: &mut Vec<u8>,
    leser: &mut SseLeser,
    agg: &mut StromAggregat,
    rahmen_zahl: &mut u64,
    erste_ms: &mut Option<u64>,
    start: Instant,
    ereignis: &mut dyn FnMut(StromEreignis),
) -> Option<Result<(), ProviderFehler>> {
    let sse = kopf.is_some_and(|(status, sse, _)| sse && (200..300).contains(&status));
    if !sse {
        body.extend_from_slice(bytes);
        if body.len() > BODY_MAX {
            return Some(Err(ProviderFehler::Strom("zu_gross".to_owned())));
        }
        return None;
    }
    let rahmen = match leser.push(bytes) {
        Ok(rahmen) => rahmen,
        Err(f) => return Some(Err(strom_fehler(profil, f))),
    };
    for r in rahmen {
        match r {
            Rahmen::Fertig => return Some(Ok(())),
            Rahmen::Daten(json_text) => {
                *rahmen_zahl += 1;
                match agg.rahmen(&json_text) {
                    Ok(Some(text)) => {
                        erste_ms.get_or_insert_with(|| millis(start));
                        ereignis(StromEreignis::Text(text));
                    }
                    Ok(None) => {
                        if agg.inhalt_gesehen() {
                            erste_ms.get_or_insert_with(|| millis(start));
                        }
                    }
                    Err(f) => return Some(Err(strom_fehler(profil, f))),
                }
                if agg.ist_fertig() {
                    return Some(Ok(()));
                }
            }
        }
    }
    None
}

fn strom_nicht_sse_abschliessen(
    profil: &AnbieterProfil,
    status: u16,
    retry_after: Option<u64>,
    body: &[u8],
    fehler: Option<ProviderFehler>,
    ereignis: &mut dyn FnMut(StromEreignis),
) -> Result<StromAbschluss, ProviderFehler> {
    // JSON-Antwort (Server ohne SSE) oder Fehlerbody: wie `post_json`.
    if let Some(f) = fehler {
        return Err(f);
    }
    let body_text = String::from_utf8_lossy(body);
    let (mut koerper, fehler_code, fehler_text) = zerlege_koerper(&body_text);
    if profil.protokoll == Protokoll::AnthropicMessages
        && (200..300).contains(&status)
        && !anthropic::antwort_umsetzen(&mut koerper)
    {
        return Err(ProviderFehler::Http {
            status,
            code: Some("invalid_response".to_owned()),
            detail: "Response missing content list (not a Messages API response)".to_owned(),
            klasse: kalnor_protocol::FehlerKlasse::Other,
            retry_after: None,
        });
    }
    let antwort = ApiAntwort {
        status,
        koerper,
        fehler_code,
        fehler_text,
        retry_after,
    };
    let text = sichtbarer_text(profil, &antwort.koerper);
    if (200..300).contains(&status) && !text.is_empty() {
        ereignis(StromEreignis::Text(text));
    }
    Ok(StromAbschluss {
        antwort,
        ende: StromEnde::Regulaer,
        erste_ms: None,
        rahmen: 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn strom_sse_abschliessen(
    profil: &AnbieterProfil,
    status: u16,
    retry_after: Option<u64>,
    leser: &mut SseLeser,
    agg: &mut StromAggregat,
    verbindung_zu: bool,
    fertig: bool,
    mut fehler: Option<ProviderFehler>,
    mut rahmen_zahl: u64,
    erste_ms: Option<u64>,
    ereignis: &mut dyn FnMut(StromEreignis),
) -> Result<StromAbschluss, ProviderFehler> {
    if verbindung_zu && fehler.is_none() {
        // Angefangener Rahmen ohne Leerzeile am Verbindungsende.
        match leser.ende() {
            Ok(rest) => {
                for r in rest {
                    if let Rahmen::Daten(json_text) = r {
                        rahmen_zahl += 1;
                        match agg.rahmen(&json_text) {
                            Ok(Some(text)) => ereignis(StromEreignis::Text(text)),
                            Ok(None) => {}
                            Err(f) => {
                                fehler = Some(strom_fehler(profil, f));
                                break;
                            }
                        }
                    }
                }
            }
            Err(f) => fehler = Some(strom_fehler(profil, f)),
        }
    }
    let ende = if let Some(f) = fehler {
        if agg.hat_ende() && f != ProviderFehler::Abgebrochen {
            // Nach `finish_reason` zaehlt jeder Fehler ausser dem Abbruch nicht mehr:
            // Antwort und usage bleiben erhalten.
            StromEnde::OhneDone
        } else if agg.inhalt_gesehen() {
            StromEnde::Fehler(match f {
                ProviderFehler::Netzwerk(_) => ProviderFehler::Strom("verbindung".to_owned()),
                anderes => anderes,
            })
        } else {
            return Err(f);
        }
    } else if fertig {
        StromEnde::Regulaer
    } else if agg.hat_ende() {
        StromEnde::OhneDone
    } else if agg.inhalt_gesehen() {
        StromEnde::Fehler(ProviderFehler::Strom("ohne_ende".to_owned()))
    } else {
        return Err(ProviderFehler::Netzwerk(
            "Response stream ended without content".to_owned(),
        ));
    };
    if matches!(ende, StromEnde::Regulaer | StromEnde::OhneDone) {
        let rest = agg.text_ende();
        if !rest.is_empty() {
            ereignis(StromEreignis::Text(rest));
        }
    }
    Ok(StromAbschluss {
        antwort: ApiAntwort {
            status,
            koerper: agg.koerper(),
            fehler_code: None,
            fehler_text: String::new(),
            retry_after,
        },
        ende,
        erste_ms,
        rahmen: rahmen_zahl,
    })
}

fn millis(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Bildet einen Strom-Protokollfehler ab; ein `error`-Rahmen wird wie ein Fehlerbody
/// klassifiziert (Guthaben, Codes der Registry, sonst Status 500 als Ueberlast).
fn strom_fehler(profil: &AnbieterProfil, fehler: StromFehler) -> ProviderFehler {
    match fehler {
        StromFehler::Ungueltig(_) => ProviderFehler::Strom("ungueltig".to_owned()),
        StromFehler::ZuGross => ProviderFehler::Strom("zu_gross".to_owned()),
        StromFehler::Fehlerrahmen(wert) => {
            let code = wert
                .get("code")
                .and_then(|c| {
                    c.as_str()
                        .map(str::to_owned)
                        .or_else(|| c.as_u64().map(|n| n.to_string()))
                })
                .or_else(|| wert.get("type").and_then(Value::as_str).map(str::to_owned));
            let detail = wert
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| wert.to_string(), str::to_owned);
            let status = wert
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| (400..600).contains(n))
                .unwrap_or(500);
            let antwort = ApiAntwort {
                status,
                koerper: json!({"error": wert}),
                fehler_code: code.clone(),
                fehler_text: detail.clone(),
                retry_after: None,
            };
            let klasse = fehlerklasse::klassifiziere_antwort(profil, &antwort)
                .unwrap_or(kalnor_protocol::FehlerKlasse::Other);
            if klasse == kalnor_protocol::FehlerKlasse::Billing
                && profil.quota_fehler.trifft_zu(status, code.as_deref())
            {
                return ProviderFehler::Guthaben;
            }
            ProviderFehler::Http {
                status,
                code,
                detail,
                klasse,
                retry_after: None,
            }
        }
    }
}

/// Bildet einen `ureq`-Transportfehler auf einen Provider-Fehler ab. Beim
/// lokalen Anbieter ist eine abgelehnte Verbindung der Fall "Ollama aus".
fn netz_fehler(profil: &AnbieterProfil, fehler: ureq::Error) -> ProviderFehler {
    if profil.name == NAME_LOKAL && ist_verbindung_abgelehnt(&fehler) {
        ProviderFehler::LokalNichtErreichbar
    } else if vor_dem_senden(&fehler) {
        ProviderFehler::Netzwerk(format!("{VERBINDUNG}{fehler}"))
    } else {
        ProviderFehler::Netzwerk(fehler.to_string())
    }
}

/// Praefix eines Netzfehlers, der vor dem Senden der Anfrage auftrat (Namensaufloesung,
/// Verbindungsaufbau): der Anbieter hat nichts erzeugt, es kann nichts berechnet sein.
pub const VERBINDUNG: &str = "connection: ";

/// Fehler im Verbindungsaufbau, vor dem Senden. Alles danach (Antwortfrist, abgerissene
/// Antwort) kann nach einer Generierung liegen und ist moeglicherweise berechnet.
fn vor_dem_senden(fehler: &ureq::Error) -> bool {
    matches!(
        fehler,
        ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect)
    ) || ist_verbindung_abgelehnt(fehler)
}

/// Erkennt eine abgelehnte TCP-Verbindung in den `ureq`-Fehlerarten.
fn ist_verbindung_abgelehnt(fehler: &ureq::Error) -> bool {
    match fehler {
        ureq::Error::Io(fehler) => fehler.kind() == io::ErrorKind::ConnectionRefused,
        ureq::Error::ConnectionFailed => true,
        _ => false,
    }
}

fn retry_after(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response
        .headers()
        .get("retry-after")
        .and_then(|wert| wert.to_str().ok())
        .and_then(|wert| retry_after_parsen(wert, time::OffsetDateTime::now_utc()))
}

/// `Retry-After` in Sekunden: ganze Sekunden (Ueberlauf wird `u64::MAX`, damit die Grenze des
/// Profils greift) oder ein HTTP-Datum (IMF-fixdate); ein Datum in der Vergangenheit ist 0.
fn retry_after_parsen(wert: &str, jetzt: time::OffsetDateTime) -> Option<u64> {
    let wert = wert.trim();
    if !wert.is_empty() && wert.bytes().all(|b| b.is_ascii_digit()) {
        return Some(wert.parse::<u64>().unwrap_or(u64::MAX));
    }
    let datum =
        time::OffsetDateTime::parse(wert, &time::format_description::well_known::Rfc2822).ok()?;
    u64::try_from((datum - jetzt).whole_seconds())
        .ok()
        .or(Some(0))
}

#[cfg(test)]
mod retry_after_tests {
    use super::retry_after_parsen;
    use time::OffsetDateTime;

    #[test]
    fn sekunden_datum_und_ueberlauf() {
        let jetzt = OffsetDateTime::from_unix_timestamp(1_794_000_000).unwrap();
        assert_eq!(retry_after_parsen("120", jetzt), Some(120));
        assert_eq!(
            retry_after_parsen("99999999999999999999999", jetzt),
            Some(u64::MAX)
        );
        // 1_794_000_000 + 90 s = Sat, 07 Nov 2026 ... GMT
        let spaeter = OffsetDateTime::from_unix_timestamp(1_794_000_090).unwrap();
        let text = spaeter
            .format(&time::format_description::well_known::Rfc2822)
            .unwrap();
        assert_eq!(retry_after_parsen(&text, jetzt), Some(90));
        assert_eq!(
            retry_after_parsen("Wed, 21 Oct 2015 07:28:00 GMT", jetzt),
            Some(0)
        );
        assert_eq!(retry_after_parsen("morgen", jetzt), None);
        assert_eq!(retry_after_parsen("", jetzt), None);
    }
}

fn zerlege_koerper(text: &str) -> (Value, Option<String>, String) {
    match serde_json::from_str::<Value>(text) {
        Ok(wert) => {
            let code = wert
                .pointer("/error/code")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    wert.pointer("/error/type")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
            let detail = wert
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| text.to_owned());
            (wert, code, detail)
        }
        Err(_) => (Value::Null, None, text.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// S1 im Transport: ein Schluessel geht nie per `http` an ein LAN-Literal oder einen
    /// oeffentlichen Host; die Anfrage wird vor jeder Verbindung abgelehnt (die Adresse
    /// waere nicht erreichbar, ein Verbindungsversuch haengte bis zum Timeout), und die
    /// Meldung nennt weder Schluessel noch Adresse.
    #[test]
    fn lan_http_mit_schluessel_wird_vor_der_verbindung_abgelehnt() {
        let client = HttpClient::neu(Duration::from_secs(1), Duration::from_secs(1));
        let mut profil = AnbieterProfil::deepseek("m".to_owned());
        profil.klasse = Vertraulichkeitsklasse::ApiExtern;
        for url in [
            "http://192.168.1.20:1234/v1/chat/completions",
            "http://openrouter.example.com/v1/chat/completions",
        ] {
            let fehler = client
                .post(
                    url,
                    &profil,
                    "testschluessel-geheim",
                    &serde_json::json!({}),
                )
                .expect_err("abgelehnt");
            let text = fehler.to_string();
            assert!(matches!(fehler, ProviderFehler::Bedienung(_)), "{text}");
            assert!(
                !text.contains("testschluessel-geheim") && !text.contains(url),
                "{text}"
            );
        }
        // Ein Schluessel mit Zeilenumbruch wird nicht gesendet und nicht genannt.
        let fehler = client
            .post(
                "https://127.0.0.1:1/v1",
                &profil,
                "teil1\r\nX-Evil: 1",
                &serde_json::json!({}),
            )
            .expect_err("abgelehnt");
        assert!(!fehler.to_string().contains("teil1"), "{fehler}");
    }

    /// Ein externer Anbieter antwortet 302 auf einen zweiten Host: dort darf
    /// keine Anfrage ankommen, und der Aufrufer sieht den Status 302.
    #[test]
    fn externer_agent_folgt_keiner_weiterleitung() {
        let ziel = TcpListener::bind("127.0.0.1:0").expect("ziel");
        let ziel_port = ziel.local_addr().expect("adresse").port();
        ziel.set_nonblocking(true).expect("nonblocking");
        let quelle = TcpListener::bind("127.0.0.1:0").expect("quelle");
        let quelle_port = quelle.local_addr().expect("adresse").port();
        let (tx, rx) = mpsc::channel::<()>();
        let faden = std::thread::spawn(move || {
            let (mut verbindung, _) = quelle.accept().expect("accept");
            let mut puffer = [0_u8; 4096];
            let _ = verbindung.read(&mut puffer);
            let antwort = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{ziel_port}/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            verbindung.write_all(antwort.as_bytes()).expect("schreiben");
            tx.send(()).expect("senden");
        });
        let client = HttpClient::neu(Duration::from_secs(5), Duration::from_secs(5));
        let mut profil = AnbieterProfil::deepseek("m".to_owned());
        profil.klasse = Vertraulichkeitsklasse::ApiExtern;
        let url = format!("http://127.0.0.1:{quelle_port}/chat/completions");
        let antwort = client
            .post(&url, &profil, "testschluessel", &serde_json::json!({}))
            .expect("antwort");
        rx.recv().expect("quelle hat geantwortet");
        faden.join().expect("faden");
        assert_eq!(antwort.status, 302);
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            ziel.accept().is_err(),
            "der Weiterleitungsziel-Host darf keine Verbindung sehen"
        );
    }
}

#[cfg(test)]
mod strom_tests {
    use super::*;
    use std::sync::mpsc::Sender;

    fn daten(delta: &Value) -> Vec<u8> {
        format!(
            "data: {}\n\n",
            json!({"id":"c1","model":"m","choices":[{"index":0,"delta":delta,"finish_reason":null}]})
        )
        .into_bytes()
    }

    fn ende_rahmen(grund: &str) -> Vec<u8> {
        format!(
            "data: {}\n\n",
            json!({"id":"c1","model":"m","choices":[{"index":0,"delta":{},"finish_reason":grund}]})
        )
        .into_bytes()
    }

    fn usage_rahmen() -> Vec<u8> {
        format!(
            "data: {}\n\n",
            json!({"id":"c1","choices":[],"usage":{"prompt_tokens":4,"completion_tokens":2}})
        )
        .into_bytes()
    }

    fn kopf(sender: &Sender<Roh>, status: u16, sse: bool) {
        sender
            .send(Roh::Kopf {
                status,
                sse,
                retry_after: None,
            })
            .expect("kopf");
    }

    /// Wertet eine Folge von Nachrichten aus; Bytes werden in Stuecken der Breite `breite`
    /// zerlegt (jede Grenze, auch mitten in Mehrbytezeichen).
    fn lauf(
        nachrichten: Vec<Roh>,
        breite: usize,
        leerlauf: Duration,
    ) -> (Result<StromAbschluss, ProviderFehler>, Vec<String>) {
        let (sender, empfaenger) = channel::<Roh>();
        for nachricht in nachrichten {
            match nachricht {
                Roh::Bytes(bytes) => {
                    for stueck in bytes.chunks(breite) {
                        sender.send(Roh::Bytes(stueck.to_vec())).expect("bytes");
                    }
                }
                anderes => sender.send(anderes).expect("nachricht"),
            }
        }
        // Ohne Absender-Drop bliebe die Schleife bei Leerlauftests offen: der Sender lebt.
        let mut texte = Vec::new();
        let ergebnis = werte_strom_aus(
            &AnbieterProfil::deepseek("m".to_owned()),
            &empfaenger,
            &mut |e| {
                if let StromEreignis::Text(t) = e {
                    texte.push(t);
                }
            },
            &Abbruch::neu(),
            None,
            leerlauf,
        );
        drop(sender);
        (ergebnis, texte)
    }

    fn sek(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn regulaerer_strom_an_jeder_bytegrenze_mit_mehrbytezeichen() {
        let mut bytes = Vec::new();
        bytes.extend(b": keep-alive\n\n");
        bytes.extend(daten(&json!({"content":"Gr\u{fc}\u{df}e "})));
        bytes.extend(daten(&json!({"content":"\u{1f44b} Welt"})));
        bytes.extend(ende_rahmen("stop"));
        bytes.extend(usage_rahmen());
        bytes.extend(b"data: [DONE]\n\n");
        for breite in 1..=bytes.len().min(40) {
            let (ergebnis, texte) = lauf(
                vec![
                    Roh::Kopf {
                        status: 200,
                        sse: true,
                        retry_after: None,
                    },
                    Roh::Bytes(bytes.clone()),
                    Roh::Ende,
                ],
                breite,
                sek(5),
            );
            let a = ergebnis.expect("abschluss");
            assert_eq!(a.ende, StromEnde::Regulaer, "{breite}");
            assert_eq!(texte.concat(), "Gr\u{fc}\u{df}e \u{1f44b} Welt", "{breite}");
            assert_eq!(
                a.antwort.koerper["choices"][0]["message"]["content"],
                "Gr\u{fc}\u{df}e \u{1f44b} Welt"
            );
            assert_eq!(a.antwort.koerper["usage"]["prompt_tokens"], 4);
            assert_eq!(a.rahmen, 4);
        }
    }

    #[test]
    fn verbindung_endet_ohne_done_mit_finish_ist_regulaer_ohne_finish_ein_fehler() {
        let mut bytes = daten(&json!({"content":"Hi"}));
        bytes.extend(ende_rahmen("stop"));
        let (ergebnis, _) = lauf(
            vec![
                Roh::Kopf {
                    status: 200,
                    sse: true,
                    retry_after: None,
                },
                Roh::Bytes(bytes),
                Roh::Ende,
            ],
            64,
            sek(5),
        );
        let a = ergebnis.expect("abschluss");
        assert_eq!(a.ende, StromEnde::OhneDone);
        assert!(a.antwort.koerper.get("usage").is_none(), "Usage fehlt");
        // Ohne finish_reason nach Text: Fehler mit Teiltext.
        let (ergebnis, texte) = lauf(
            vec![
                Roh::Kopf {
                    status: 200,
                    sse: true,
                    retry_after: None,
                },
                Roh::Bytes(daten(&json!({"content":"halb"}))),
                Roh::Ende,
            ],
            64,
            sek(5),
        );
        let a = ergebnis.expect("abschluss");
        assert_eq!(
            a.ende,
            StromEnde::Fehler(ProviderFehler::Strom("ohne_ende".to_owned()))
        );
        assert_eq!(texte.concat(), "halb");
        assert_eq!(
            a.antwort.koerper["choices"][0]["message"]["content"],
            "halb"
        );
    }

    #[test]
    fn nach_finish_reason_zaehlt_jeder_fehler_ausser_abbruch_nicht_mehr() {
        let mut bytes = daten(&json!({"content":"fertig"}));
        bytes.extend(ende_rahmen("stop"));
        bytes.extend(usage_rahmen());
        for fehler in [
            ProviderFehler::Netzwerk("reset".to_owned()),
            ProviderFehler::Strom("leerlauf".to_owned()),
            ProviderFehler::Zeitueberschritten,
        ] {
            let (ergebnis, _) = lauf(
                vec![
                    Roh::Kopf {
                        status: 200,
                        sse: true,
                        retry_after: None,
                    },
                    Roh::Bytes(bytes.clone()),
                    Roh::Fehler(fehler.clone()),
                ],
                64,
                sek(5),
            );
            let a = ergebnis.expect("abschluss");
            assert_eq!(a.ende, StromEnde::OhneDone, "{fehler:?}");
            assert_eq!(a.antwort.koerper["usage"]["prompt_tokens"], 4);
        }
    }

    #[test]
    fn fehlerrahmen_vor_dem_ersten_inhalt_ist_ein_err_mit_klasse() {
        let (sender, empfaenger) = channel::<Roh>();
        kopf(&sender, 200, true);
        sender
            .send(Roh::Bytes(
                format!(
                    "data: {}\n\n",
                    json!({"error":{"code":"invalid_api_key","message":"nein","type":"auth"}})
                )
                .into_bytes(),
            ))
            .expect("bytes");
        let fehler = werte_strom_aus(
            &AnbieterProfil::deepseek("m".to_owned()),
            &empfaenger,
            &mut |_| {},
            &Abbruch::neu(),
            None,
            sek(5),
        )
        .expect_err("Fehler");
        assert!(matches!(fehler, ProviderFehler::Http { .. }), "{fehler:?}");
        drop(sender);
    }

    #[test]
    fn abgerissene_verbindung_nach_text_ist_ein_stromfehler_vorher_ein_netzfehler() {
        let (ergebnis, texte) = lauf(
            vec![
                Roh::Kopf {
                    status: 200,
                    sse: true,
                    retry_after: None,
                },
                Roh::Bytes(daten(&json!({"content":"Teil"}))),
                Roh::Fehler(ProviderFehler::Netzwerk("reset".to_owned())),
            ],
            64,
            sek(5),
        );
        let a = ergebnis.expect("abschluss");
        assert_eq!(
            a.ende,
            StromEnde::Fehler(ProviderFehler::Strom("verbindung".to_owned()))
        );
        assert_eq!(texte, ["Teil"]);
        // Vor dem ersten Inhalt: Err (der Aufrufer wiederholt).
        let (ergebnis, _) = lauf(
            vec![
                Roh::Kopf {
                    status: 200,
                    sse: true,
                    retry_after: None,
                },
                Roh::Fehler(ProviderFehler::Netzwerk("reset".to_owned())),
            ],
            64,
            sek(5),
        );
        assert!(matches!(ergebnis, Err(ProviderFehler::Netzwerk(_))));
        // Nach finish_reason zaehlt der Abriss nicht mehr.
        let mut bytes = daten(&json!({"content":"fertig"}));
        bytes.extend(ende_rahmen("stop"));
        let (ergebnis, _) = lauf(
            vec![
                Roh::Kopf {
                    status: 200,
                    sse: true,
                    retry_after: None,
                },
                Roh::Bytes(bytes),
                Roh::Fehler(ProviderFehler::Netzwerk("reset".to_owned())),
            ],
            64,
            sek(5),
        );
        assert_eq!(ergebnis.expect("abschluss").ende, StromEnde::OhneDone);
    }

    #[test]
    fn leerlauf_beendet_den_strom_auch_bei_blockiertem_sender() {
        let (sender, empfaenger) = channel::<Roh>();
        kopf(&sender, 200, true);
        sender
            .send(Roh::Bytes(daten(&json!({"content":"x"}))))
            .expect("bytes");
        let start = Instant::now();
        let mut texte = Vec::new();
        let ergebnis = werte_strom_aus(
            &AnbieterProfil::deepseek("m".to_owned()),
            &empfaenger,
            &mut |e| {
                if let StromEreignis::Text(t) = e {
                    texte.push(t);
                }
            },
            &Abbruch::neu(),
            None,
            Duration::from_millis(200),
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        let a = ergebnis.expect("abschluss");
        assert_eq!(
            a.ende,
            StromEnde::Fehler(ProviderFehler::Strom("leerlauf".to_owned()))
        );
        assert_eq!(texte, ["x"]);
        drop(sender);
    }

    #[test]
    fn abbruch_wirkt_sofort_auch_ohne_daten() {
        let (sender, empfaenger) = channel::<Roh>();
        kopf(&sender, 200, true);
        let abbruch = Abbruch::neu();
        let ausloeser = abbruch.clone();
        let faden = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            ausloeser.ausloesen();
        });
        let start = Instant::now();
        let ergebnis = werte_strom_aus(
            &AnbieterProfil::deepseek("m".to_owned()),
            &empfaenger,
            &mut |_| {},
            &abbruch,
            None,
            sek(60),
        );
        faden.join().expect("faden");
        assert!(start.elapsed() < Duration::from_secs(5));
        // Vor dem ersten Inhalt: Err(Abgebrochen).
        assert_eq!(ergebnis.unwrap_err(), ProviderFehler::Abgebrochen);
        // Nach Text: Teiltext im Aggregat, Fehler Abgebrochen.
        let ausloeser = Abbruch::neu();
        let a2 = ausloeser.clone();
        let (sender2, empfaenger2) = channel::<Roh>();
        kopf(&sender2, 200, true);
        sender2
            .send(Roh::Bytes(daten(&json!({"content":"mitten"}))))
            .expect("bytes");
        let faden = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            a2.ausloesen();
        });
        let a = werte_strom_aus(
            &AnbieterProfil::deepseek("m".to_owned()),
            &empfaenger2,
            &mut |_| {},
            &ausloeser,
            None,
            sek(60),
        )
        .expect("abschluss");
        faden.join().expect("faden");
        assert_eq!(a.ende, StromEnde::Fehler(ProviderFehler::Abgebrochen));
        assert_eq!(
            a.antwort.koerper["choices"][0]["message"]["content"],
            "mitten"
        );
        drop((sender, sender2));
    }

    #[test]
    fn fehlerrahmen_mitten_im_strom_wird_klassifiziert() {
        let mut bytes = daten(&json!({"content":"anfang"}));
        bytes.extend(
            format!(
                "data: {}\n\n",
                json!({"error":{"code":"engine_overloaded_error","message":"voll"}})
            )
            .into_bytes(),
        );
        let mut profil = AnbieterProfil::kimi("m".to_owned());
        profil.fehler.overload_codes = vec!["engine_overloaded_error".to_owned()];
        let (sender, empfaenger) = channel::<Roh>();
        kopf(&sender, 200, true);
        sender.send(Roh::Bytes(bytes)).expect("bytes");
        let a = werte_strom_aus(
            &profil,
            &empfaenger,
            &mut |_| {},
            &Abbruch::neu(),
            None,
            sek(5),
        )
        .expect("abschluss");
        match a.ende {
            StromEnde::Fehler(ProviderFehler::Http { code, klasse, .. }) => {
                assert_eq!(code.as_deref(), Some("engine_overloaded_error"));
                assert_eq!(klasse, kalnor_protocol::FehlerKlasse::Overloaded);
            }
            anderes => panic!("{anderes:?}"),
        }
        // Guthaben mitten im Strom.
        let (sender, empfaenger) = channel::<Roh>();
        kopf(&sender, 200, true);
        let mut b = daten(&json!({"content":"x"}));
        b.extend(
            format!(
                "data: {}\n\n",
                json!({"error":{"code":"exceeded_current_quota_error","message":"leer"}})
            )
            .into_bytes(),
        );
        sender.send(Roh::Bytes(b)).expect("bytes");
        let a = werte_strom_aus(
            &profil,
            &empfaenger,
            &mut |_| {},
            &Abbruch::neu(),
            None,
            sek(5),
        )
        .expect("abschluss");
        assert_eq!(a.ende, StromEnde::Fehler(ProviderFehler::Guthaben));
        drop(sender);
    }

    #[test]
    fn server_ohne_sse_und_fehlerbody_laufen_wie_post_json() {
        let koerper = json!({"id":"r1","model":"m","choices":[{"index":0,"finish_reason":"stop",
            "message":{"role":"assistant","content":"ganz <think>x</think>da"}}],"usage":{"prompt_tokens":1}});
        let (ergebnis, texte) = lauf(
            vec![
                Roh::Kopf {
                    status: 200,
                    sse: false,
                    retry_after: None,
                },
                Roh::Bytes(koerper.to_string().into_bytes()),
                Roh::Ende,
            ],
            7,
            sek(5),
        );
        let a = ergebnis.expect("abschluss");
        assert_eq!(a.ende, StromEnde::Regulaer);
        assert_eq!(a.rahmen, 0);
        assert_eq!(a.antwort.koerper["usage"]["prompt_tokens"], 1);
        // Profil deepseek zeigt den Text unveraendert (Think nur bei `NichtAusgeben`).
        assert_eq!(texte, ["ganz <think>x</think>da"]);
        let (ergebnis, texte) = lauf(
            vec![
                Roh::Kopf {
                    status: 429,
                    sse: false,
                    retry_after: Some(3),
                },
                Roh::Bytes(
                    json!({"error":{"code":"rate","message":"zu viel"}})
                        .to_string()
                        .into_bytes(),
                ),
                Roh::Ende,
            ],
            9,
            sek(5),
        );
        let a = ergebnis.expect("abschluss");
        assert_eq!(a.antwort.status, 429);
        assert_eq!(a.antwort.fehler_code.as_deref(), Some("rate"));
        assert_eq!(a.antwort.retry_after, Some(3));
        assert!(texte.is_empty());
    }

    #[test]
    fn echter_socket_chunked_sse_gegen_httpclient() {
        use std::io::Write as _;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let faden = std::thread::spawn(move || {
            let (mut verbindung, _) = listener.accept().expect("accept");
            let mut puffer = [0_u8; 8192];
            let mut gelesen = 0;
            // Kopf und Body der Anfrage lesen (klein genug fuer einen Block).
            while !String::from_utf8_lossy(&puffer[..gelesen]).contains("\"stream\":true") {
                let n =
                    std::io::Read::read(&mut verbindung, &mut puffer[gelesen..]).expect("lesen");
                assert!(n > 0, "Anfrage unvollstaendig");
                gelesen += n;
            }
            let kopf = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            verbindung.write_all(kopf.as_bytes()).expect("kopf");
            let mut sende = |inhalt: &[u8]| {
                verbindung
                    .write_all(format!("{:x}\r\n", inhalt.len()).as_bytes())
                    .and_then(|()| verbindung.write_all(inhalt))
                    .and_then(|()| verbindung.write_all(b"\r\n"))
                    .and_then(|()| verbindung.flush())
                    .expect("chunk");
                std::thread::sleep(Duration::from_millis(30));
            };
            sende(&daten(&json!({"content":"Hal"})));
            sende(&daten(&json!({"content":"lo"})));
            sende(&ende_rahmen("stop"));
            sende(&usage_rahmen());
            let abschluss = b"data: [DONE]\n\n";
            let mut rest = format!("{:x}\r\n", abschluss.len()).into_bytes();
            rest.extend_from_slice(abschluss);
            rest.extend_from_slice(b"\r\n0\r\n\r\n");
            if let Err(e) = verbindung
                .write_all(&rest)
                .and_then(|()| verbindung.flush())
            {
                assert!(
                    matches!(
                        e.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ),
                    "ende: {e}"
                );
            }
        });
        let client = HttpClient::neu(Duration::from_secs(5), Duration::from_secs(5));
        let mut profil = AnbieterProfil::lokal("m".to_owned());
        profil.base_url = format!("http://127.0.0.1:{port}/v1");
        let mut texte = Vec::new();
        let start = Instant::now();
        let a = client
            .post_stream(
                &format!("http://127.0.0.1:{port}/v1/chat/completions"),
                &profil,
                "",
                &json!({"model":"m","stream":true}),
                &mut |e| {
                    if let StromEreignis::Text(t) = e {
                        texte.push((start.elapsed(), t));
                    }
                },
                &Abbruch::neu(),
                None,
            )
            .expect("abschluss");
        faden.join().expect("faden");
        assert_eq!(a.ende, StromEnde::Regulaer);
        assert_eq!(
            texte.iter().map(|(_, t)| t.as_str()).collect::<String>(),
            "Hallo"
        );
        // Der erste Text kommt vor dem Ende des Stroms (Chunks mit Verzoegerung).
        assert!(
            texte[0].0 + Duration::from_millis(60) < start.elapsed(),
            "{texte:?}"
        );
        assert_eq!(a.antwort.koerper["usage"]["completion_tokens"], 2);
    }
}
