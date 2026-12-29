//! Ein Lauf aus `kalnor chat`: startet `kalnor run` als Kindprozess (dieselbe
//! Laufmaschine wie Befehlszeile und Arbeitsfläche), zeigt die Ereignisse
//! aus dem Ledger live an und fasst den Verbrauch in einer Fußzeile zusammen.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::bericht::{Berichtszeitraum, bericht_je_backend_modell};
use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::projektion::{BillingEingaben, Quelle, projiziere};
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{
    FreigabeAngefragt, FreigabeEntscheidung, LaufEndStatus, RatenlimitStatus,
};
use kalnor_protocol::{Ereignis, Payload, RunId, Wert};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use time::OffsetDateTime;

use kalnor_provider::live::LiveEreignis;

use crate::backend::Backend;
use crate::bericht::{billing_modus, summe_de, summiere};
use crate::konfig;
use crate::web::modelle::klasse_name;

use super::anzeige::Anzeige;
use super::{Einstellungen, FreigabeAnfrage, FreigabeAntwort, FreigabeFrager};

/// Wie der Lauf endete.
#[derive(Debug, Default)]
pub struct LaufErgebnis {
    /// Lauf-ID, sobald das Kind sie gemeldet hat.
    pub run_id: Option<RunId>,
    /// Sitzung des Laufs (`run_started`), falls bekannt.
    pub session: Option<String>,
    /// Endzustand laut Ledger.
    pub zustand: String,
    /// Der Lauf endete `succeeded`.
    pub erfolg: bool,
    /// Es gab ein `run_started` (der Lauf zaehlt zur Unterhaltung).
    pub gestartet: bool,
    /// Gemeldetes Wochenkontingent dieses Laufs, solange das Fenster gilt.
    pub(super) wochenrest: Option<super::statuszeile::Wochenrest>,
}

/// Argumente fuer `kalnor run`; Prompt kommt ueber stdin (`--prompt-stdin`).
#[must_use]
pub fn lauf_argumente(
    einst: &Einstellungen,
    session: Option<&str>,
    folgt_auf: Option<&str>,
) -> Vec<String> {
    let backend = einst.backend;
    let mut argumente: Vec<String> = vec![
        "run".into(),
        "--cwd".into(),
        einst.cwd.display().to_string(),
        "--backend".into(),
        backend.name().into(),
        "--class".into(),
        klasse_name(backend).into(),
    ];
    if let Some(session) = session {
        argumente.extend(["--resume".into(), session.into()]);
    }
    if let Some(vorgaenger) = folgt_auf {
        argumente.extend([
            "--follows".into(),
            vorgaenger.into(),
            "--continue-conversation".into(),
        ]);
    }
    if let Some(modell) = &einst.modell {
        argumente.extend(["--model".into(), modell.clone()]);
    }
    // Alle Backends kennen dieselben Stufen; `run` setzt sie je Backend um.
    argumente.extend(["--access".into(), einst.zugriff.clone()]);
    if backend == Backend::Lokal {
        // Ohne Stufe erbt `run` die des Vorlaufs; `off` schaltet sie ab.
        let stufe = einst.reasoning.as_deref().unwrap_or("off");
        argumente.extend(["--reasoning".into(), stufe.into()]);
    } else if let Some(stufe) = &einst.reasoning {
        argumente.extend(["--effort".into(), stufe.clone()]);
    }
    if let Some(tier) = &einst.service_tier {
        argumente.extend(["--service-tier".into(), tier.clone()]);
    }
    // Stufe none: keine Werkzeuge, also auch keine MCP-Server und Skills.
    let werkzeuge_erlaubt = einst.zugriff != "none";
    if werkzeuge_erlaubt && !einst.mcp.is_empty() {
        argumente.extend(["--mcp".into(), einst.mcp.join(",")]);
        if !einst.mcp_write.is_empty() {
            argumente.extend(["--mcp-write".into(), einst.mcp_write.join(",")]);
            // Der Chat entscheidet Freigaben inline; ohne das lehnt `run` ohne Terminal ab.
            argumente.push("--approval-external".into());
        }
    }
    if werkzeuge_erlaubt && let Some(skills) = &einst.skills {
        argumente.extend(["--skills".into(), skills.clone()]);
    }
    argumente.push("--prompt-stdin".into());
    argumente
}

/// Kurzes Ziel eines Werkzeugaufrufs fuer die Anzeige.
#[must_use]
pub fn werkzeug_ziel(eingabe: &Value) -> String {
    const SCHLUESSEL: [&str; 9] = [
        "path",
        "file_path",
        "file",
        "directory",
        "command",
        "cmd",
        "pattern",
        "query",
        "url",
    ];
    let text = SCHLUESSEL
        .iter()
        .find_map(|name| eingabe.get(name).and_then(Value::as_str))
        .map_or_else(
            || {
                if eingabe.is_null() || eingabe.as_object().is_some_and(serde_json::Map::is_empty) {
                    String::new()
                } else {
                    eingabe.to_string()
                }
            },
            str::to_owned,
        );
    kuerzen(text.lines().next().unwrap_or(""), 70)
}

fn kuerzen(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut kurz: String = text.chars().take(max.saturating_sub(1)).collect();
    kurz.push('…');
    kurz
}

/// Dauer mit deutschem Komma: `340 ms`, `3,1 s`, `2 min 05 s`.
#[must_use]
pub fn dauer_text(dauer: Duration) -> String {
    let ms = dauer.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{},{} s", ms / 1000, (ms % 1000) / 100)
    } else {
        format!("{} min {:02} s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

/// Ein live gezeigtes Segment (eine Modellanfrage) der Live-Datei.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct LiveSegment {
    seg: u64,
    /// Der bereits gezeigte (gefilterte) Text.
    text: String,
    /// `fertig`, `abbruch` oder `fehler`, sobald das Segment endete.
    ende: Option<String>,
}

/// Ergebnis des Abgleichs eines Ledger-Textes mit dem live gezeigten.
#[derive(Debug, PartialEq, Eq)]
enum Abgleich {
    /// Alles war schon live zu sehen.
    Gezeigt,
    /// Der Rest hinter dem live gezeigten Anfang.
    Rest(String),
    /// Nichts oder etwas anderes live gezeigt: der ganze Ledger-Text.
    Voll,
}

/// Anzeigezustand eines Laufs.
#[derive(Default)]
struct Strom {
    letzte_seq: Option<u64>,
    offen: HashMap<String, (String, String, Option<OffsetDateTime>)>,
    text_gezeigt: bool,
    /// Byte-Offset in der Live-Datei.
    live_offset: u64,
    /// Live gezeigte Segmente, die noch auf ihren Ledger-Text warten.
    segmente: VecDeque<LiveSegment>,
}

impl Strom {
    /// Gleicht den naechsten Ledger-Text (`assistant_text`, schon gefiltert) mit den live
    /// gezeigten Segmenten ab (Nachfuehrregel): abgebrochene Segmente haben nie einen
    /// Ledger-Text und werden uebersprungen, ebenso leere Segmente einer Werkzeugrunde ohne
    /// Begleittext; ist der live gezeigte Text ein Anfang des Ledger-Textes, wird nur der
    /// Rest nachgetragen.
    fn abgleichen(&mut self, text: &str) -> Abgleich {
        while let Some(vorne) = self.segmente.front() {
            let abgebrochen = vorne.ende.as_deref().is_some_and(|grund| grund != "fertig");
            let leer_uebersprungen =
                vorne.ende.is_some() && vorne.text.trim().is_empty() && !text.trim().is_empty();
            if abgebrochen || leer_uebersprungen {
                self.segmente.pop_front();
            } else {
                break;
            }
        }
        let Some(vorne) = self.segmente.pop_front() else {
            return Abgleich::Voll;
        };
        Self::vergleichen(&vorne, text)
    }

    /// Abgleich eines Teiltextes (`assistant_text` mit `partial: true`, contract 0.25.0): er
    /// gehoert zum abgebrochenen oder nie beendeten Segment. Leere fertige Segmente davor
    /// (Werkzeugrunden ohne Begleittext) werden uebersprungen.
    fn abgleichen_teil(&mut self, text: &str) -> (Abgleich, bool) {
        while let Some(vorne) = self.segmente.front() {
            if vorne.ende.as_deref() == Some("fertig") && vorne.text.trim().is_empty() {
                self.segmente.pop_front();
            } else {
                break;
            }
        }
        match self.segmente.front() {
            Some(vorne) if vorne.ende.as_deref() != Some("fertig") => {}
            _ => return (Abgleich::Voll, false),
        }
        let Some(vorne) = self.segmente.pop_front() else {
            return (Abgleich::Voll, false);
        };
        let bereits_gemeldet = vorne.ende.is_some();
        (Self::vergleichen(&vorne, text), bereits_gemeldet)
    }

    fn vergleichen(vorne: &LiveSegment, text: &str) -> Abgleich {
        let gezeigt = vorne.text.trim();
        let ledger = text.trim();
        match ledger.strip_prefix(gezeigt) {
            Some(rest) if rest.trim().is_empty() => Abgleich::Gezeigt,
            Some(rest) => {
                // Endete der gezeigte Text schon mit Leerraum, nicht doppelt einrücken.
                let rest = if vorne.text.ends_with(char::is_whitespace) {
                    rest.trim_start()
                } else {
                    rest
                };
                Abgleich::Rest(rest.to_owned())
            }
            None => Abgleich::Voll,
        }
    }
}

/// Fuehrt einen Lauf aus: Kindprozess, Live-Anzeige, Abbruch ueber Ctrl+C.
pub struct LaufStarter<'a> {
    pub ledger: &'a SqliteLedger,
    /// Datenordner: dort liegen die Freigabe-Dateien.
    pub daten: &'a std::path::Path,
    pub anzeige: &'a Anzeige,
    /// Zaehler der Ctrl+C-Signale (vom Signalfaden der Sitzung).
    pub sigint: &'a Arc<AtomicU32>,
    pub preise: Option<&'a PreisTabelle>,
    /// Textdeltas aus der Live-Datei waehrend der Erzeugung zeigen (Paket R23).
    pub deltas: bool,
}

impl LaufStarter<'_> {
    /// Startet `kalnor run` mit `argumente` und dem Auftrag auf stdin.
    pub fn ausfuehren(
        &self,
        argumente: &[String],
        auftrag: &str,
        frager: &mut dyn FreigabeFrager,
    ) -> Result<LaufErgebnis, String> {
        let programm = std::env::current_exe().map_err(|fehler| fehler.to_string())?;
        let mut befehl = Command::new(programm);
        befehl
            .args(argumente)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // Eigene Prozessgruppe: Ctrl+C des Terminals trifft nur den Chat,
            // der den Abbruch gezielt an den Lauf weitergibt.
            .process_group(0);
        let mut kind = befehl
            .spawn()
            .map_err(|fehler| format!("Run failed to start: {fehler}"))?;
        if let Some(mut stdin) = kind.stdin.take() {
            let text = auftrag.to_owned();
            thread::spawn(move || {
                let _ = stdin.write_all(text.as_bytes());
            });
        }
        let (sender, empfaenger) = mpsc::channel::<String>();
        let leser = kind.stderr.take().map(|stderr| {
            thread::spawn(move || {
                for zeile in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if sender.send(zeile).is_err() {
                        break;
                    }
                }
            })
        });

        let start = Instant::now();
        let mut ergebnis = LaufErgebnis::default();
        let mut strom = Strom::default();
        let mut gesendet = 0_u32;
        let status = loop {
            self.anzeige.groesse_pruefen();
            frager.eingaben_abholen();
            while let Ok(zeile) = empfaenger.try_recv() {
                self.stderr_zeile(&zeile, &mut ergebnis);
            }
            let gezaehlt = self.sigint.load(Ordering::SeqCst);
            while gesendet < gezaehlt {
                // Erstes SIGINT: sauberer Abbruch; zweites: harter Abbruch.
                if let Ok(pid) = i32::try_from(kind.id())
                    && let Some(pid) = Pid::from_raw(pid)
                {
                    let _ = kill_process(pid, Signal::INT);
                }
                self.anzeige.hinweis(if gesendet == 0 {
                    "Cancellation requested (press Ctrl+C again to force stop)"
                } else {
                    "Force stop requested"
                });
                gesendet += 1;
            }
            if let Some(id) = &ergebnis.run_id {
                self.anzeige.stapel_starten();
                self.live_zeigen(id, &mut strom);
                self.ereignisse_zeigen(id, &mut strom, frager);
                self.anzeige.stapel_beenden();
            }
            match kind.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(Duration::from_millis(16)),
                Err(fehler) => return Err(format!("Run cannot be observed: {fehler}")),
            }
        };
        frager.eingaben_abholen();
        if let Some(leser) = leser {
            let _ = leser.join();
        }
        while let Ok(zeile) = empfaenger.try_recv() {
            self.stderr_zeile(&zeile, &mut ergebnis);
        }
        let Some(run_id) = ergebnis.run_id.clone() else {
            return Err(format!(
                "The run did not start (exit code {}).",
                status
                    .code()
                    .map_or("?".to_owned(), |code| code.to_string())
            ));
        };
        self.lauf_abschliessen(
            &run_id,
            status.success(),
            start,
            frager,
            &mut ergebnis,
            &mut strom,
        );
        Ok(ergebnis)
    }

    fn lauf_abschliessen(
        &self,
        run_id: &RunId,
        status_ok: bool,
        start: Instant,
        frager: &mut dyn FreigabeFrager,
        ergebnis: &mut LaufErgebnis,
        strom: &mut Strom,
    ) {
        self.live_zeigen(run_id, strom);
        self.ereignisse_zeigen(run_id, strom, frager);
        self.live_abschliessen(strom);
        for (name, ziel, _) in strom.offen.values() {
            self.anzeige.werkzeug(name, ziel, "no result", false);
        }
        ergebnis.zustand = self
            .ledger
            .zustand(run_id)
            .map_or_else(|_| "unknown".to_owned(), |zustand| zustand.zustand);
        ergebnis.erfolg = ergebnis.zustand == "succeeded" && status_ok;
        if let Ok(ereignisse) = self.ledger.ereignisse(run_id) {
            ergebnis.wochenrest = super::statuszeile::woche(&ereignisse);
            for ereignis in &ereignisse {
                if let Payload::RunStarted(gestartet) = &ereignis.payload {
                    ergebnis.gestartet = true;
                    ergebnis.session = gestartet
                        .session_id
                        .bekannt()
                        .filter(|session| !session.is_empty())
                        .cloned();
                }
            }
            let beendet = ereignisse
                .iter()
                .rev()
                .find_map(|ereignis| match &ereignis.payload {
                    Payload::RunFinished(beendet) => Some(beendet),
                    _ => None,
                });
            if let Some(beendet) = beendet
                && beendet.status != LaufEndStatus::Completed
            {
                let grund = beendet.detail.bekannt().cloned().unwrap_or_default();
                let text = match (&beendet.failure, beendet.status) {
                    (Some(ursache), _) => crate::fehlermeldung::meldung_jetzt(ursache),
                    (None, LaufEndStatus::Killed) => "Run cancelled.".to_owned(),
                    (None, LaufEndStatus::Timeout) => "Run timed out.".to_owned(),
                    (None, LaufEndStatus::RateLimited) => {
                        "Run throttled by provider (rate limit).".to_owned()
                    }
                    (None, status) => format!("Run ended with {status:?}: {grund}"),
                };
                self.anzeige.fehler(&text);
            }
            self.fusszeile(&ereignisse, start.elapsed());
        }
    }

    /// Zeigt einen von einer anderen Oberfläche gestarteten Lauf mit derselben
    /// Ereignisanzeige wie ein eigenes Kind.
    pub(super) fn beobachten(
        &self,
        id: &RunId,
        eingabe: &mut dyn FreigabeFrager,
    ) -> Result<bool, String> {
        let vorher = self.sigint.load(Ordering::SeqCst);
        let mut strom = Strom::default();
        loop {
            self.anzeige.groesse_pruefen();
            eingabe.eingaben_abholen();
            self.anzeige.stapel_starten();
            self.live_zeigen(id, &mut strom);
            self.ereignisse_zeigen(id, &mut strom, eingabe);
            self.anzeige.stapel_beenden();
            let stand = self
                .ledger
                .zustand(id)
                .map_err(|fehler| fehler.to_string())?;
            if crate::befehle::ist_terminal_zustand(&stand.zustand) {
                self.anzeige.stapel_starten();
                self.live_zeigen(id, &mut strom);
                self.ereignisse_zeigen(id, &mut strom, eingabe);
                self.live_abschliessen(&mut strom);
                self.anzeige.stapel_beenden();
                return Ok(true);
            }
            if self.sigint.load(Ordering::SeqCst) != vorher {
                self.live_abschliessen(&mut strom);
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn stderr_zeile(&self, zeile: &str, ergebnis: &mut LaufErgebnis) {
        if let Some(id) = zeile.strip_prefix("run: ") {
            if ergebnis.run_id.is_none() {
                ergebnis.run_id = RunId::parse(id.trim()).ok();
            }
        } else if zeile.starts_with("status: ")
            || (zeile.starts_with("Hinweis: ") && zeile.contains("offene"))
            || (zeile.starts_with("Note: ") && zeile.contains("open"))
        {
            // Zustand und Hinweis auf offene Aenderungen zeigt der Chat selbst.
        } else if !zeile.trim().is_empty() {
            self.anzeige.hinweis(zeile);
        }
    }

    /// Liest neue Ereignisse der Live-Datei und zeigt Textdeltas sofort (nur mit `deltas`).
    fn live_zeigen(&self, run_id: &RunId, strom: &mut Strom) {
        if !self.deltas {
            return;
        }
        loop {
            let lesung =
                kalnor_provider::live::lesen(self.daten, run_id, strom.live_offset, 64 * 1024);
            strom.live_offset = lesung.offset;
            if lesung.ereignisse.is_empty() {
                break;
            }
            let mut ereignisse = lesung.ereignisse.into_iter().peekable();
            while let Some(mut ereignis) = ereignisse.next() {
                // In einem 40-ms-Takt nur einmal je zusammenhängendem Text zeichnen.
                // Segmentgrenzen und ihr Abgleich mit dem Ledger bleiben erhalten.
                if let LiveEreignis::Text { seg, d } = &mut ereignis {
                    while let Some(LiveEreignis::Text { d: weiter, .. }) = ereignisse.next_if(
                        |e| matches!(e, LiveEreignis::Text { seg: folge, .. } if folge == seg),
                    ) {
                        d.push_str(&weiter);
                    }
                }
                self.live_ereignis(ereignis, strom);
            }
        }
    }

    fn live_ereignis(&self, ereignis: LiveEreignis, strom: &mut Strom) {
        match ereignis {
            LiveEreignis::Start { seg } => strom.segmente.push_back(LiveSegment {
                seg,
                ..LiveSegment::default()
            }),
            LiveEreignis::Text { seg, d } => {
                if let Some(segment) = strom.segmente.iter_mut().rfind(|s| s.seg == seg) {
                    segment.text.push_str(&d);
                    self.anzeige.antwort_delta(&d, !strom.text_gezeigt);
                    strom.text_gezeigt = true;
                }
            }
            LiveEreignis::Ende { seg, grund } => {
                self.anzeige.absatz_schliessen();
                if grund != "fertig" {
                    self.anzeige.hinweis("[Response incomplete]");
                }
                if let Some(segment) = strom.segmente.iter_mut().rfind(|s| s.seg == seg) {
                    segment.ende = Some(grund);
                }
            }
            LiveEreignis::Kopf { .. } | LiveEreignis::Gekappt => {}
        }
    }

    /// Nach dem Lauf: eine angefangene Zeile schliessen; ein Segment, das nie endete und
    /// Text zeigte, war unvollstaendig (Prozess beendet, Datei schon geloescht).
    fn live_abschliessen(&self, strom: &mut Strom) {
        if !self.deltas {
            return;
        }
        self.anzeige.absatz_schliessen();
        if strom
            .segmente
            .iter()
            .any(|s| s.ende.is_none() && !s.text.trim().is_empty())
        {
            self.anzeige.hinweis("[Response incomplete]");
        }
    }

    fn ereignisse_zeigen(
        &self,
        run_id: &RunId,
        strom: &mut Strom,
        frager: &mut dyn FreigabeFrager,
    ) {
        let Ok(ereignisse) = self.ledger.ereignisse(run_id) else {
            return;
        };
        for ereignis in &ereignisse {
            if strom
                .letzte_seq
                .is_some_and(|letzte| ereignis.seq <= letzte)
            {
                continue;
            }
            strom.letzte_seq = Some(ereignis.seq);
            self.ereignis_zeigen(ereignis, strom, frager);
        }
    }

    fn ereignis_zeigen(
        &self,
        ereignis: &Ereignis,
        strom: &mut Strom,
        frager: &mut dyn FreigabeFrager,
    ) {
        match &ereignis.payload {
            Payload::AssistantText(text) => {
                let teil = text.partial == Some(true);
                // `ereignisse` liefert den Rohtext: auch fertige Antworten laufen durch den
                // Geheimnisfilter (E9), wie die Live-Anzeige.
                let text = kalnor_security::filtern(&text.text);
                if self.deltas {
                    // Erst alles Live-Geschriebene lesen, sonst koennte ein Delta spaeter
                    // doppelt erscheinen.
                    if let Ok(run) = RunId::parse(&ereignis.run_id) {
                        self.live_zeigen(&run, strom);
                    }
                    let (abgleich, hinweis_noetig) = if teil {
                        let (abgleich, bereits_gemeldet) = strom.abgleichen_teil(&text);
                        (abgleich, !bereits_gemeldet)
                    } else {
                        (strom.abgleichen(&text), false)
                    };
                    // `antwort` und der Rest schliessen eine offene Zeile selbst; erst danach
                    // darf nichts mehr offen sein.
                    match abgleich {
                        Abgleich::Gezeigt => self.anzeige.absatz_schliessen(),
                        Abgleich::Rest(rest) => {
                            self.anzeige.antwort_delta(&rest, !strom.text_gezeigt);
                            self.anzeige.absatz_schliessen();
                        }
                        Abgleich::Voll => {
                            self.anzeige.antwort(&text, !strom.text_gezeigt);
                        }
                    }
                    if hinweis_noetig {
                        self.anzeige.hinweis("[Response incomplete]");
                    }
                } else {
                    self.anzeige.antwort(&text, !strom.text_gezeigt);
                    if teil {
                        self.anzeige.hinweis("[Response incomplete]");
                    }
                }
                strom.text_gezeigt = true;
            }
            Payload::ToolCall(aufruf) => {
                strom.offen.insert(
                    aufruf.call_id.clone(),
                    (
                        aufruf.name.clone(),
                        werkzeug_ziel(&aufruf.input),
                        konfig::parse_ts(&ereignis.ts).ok(),
                    ),
                );
            }
            Payload::ToolResult(ergebnis) => {
                if let Some((name, ziel, von)) = strom.offen.remove(&ergebnis.call_id) {
                    let dauer = von
                        .zip(konfig::parse_ts(&ereignis.ts).ok())
                        .and_then(|(von, bis)| u64::try_from((bis - von).whole_milliseconds()).ok())
                        .map_or_else(String::new, |ms| dauer_text(Duration::from_millis(ms)));
                    let fehler = ergebnis.is_error == Wert::Bekannt(true);
                    self.anzeige.werkzeug(&name, &ziel, &dauer, fehler);
                }
            }
            Payload::RateLimit(limit) if limit.status == RatenlimitStatus::Rejected => {
                self.anzeige.fehler("Provider rate limit reached");
            }
            Payload::ApprovalRequested(angefragt) => {
                self.freigabe_fragen(&ereignis.run_id, angefragt, frager);
            }
            Payload::ApprovalDecided(entschieden) => {
                let text = match entschieden.decision {
                    FreigabeEntscheidung::Allow => "allowed",
                    FreigabeEntscheidung::Deny => "denied",
                };
                self.anzeige.hinweis(&format!(
                    "Approval {text} ({})",
                    match entschieden.decided_by.as_str() {
                        "timeout" => "timed out",
                        "policy" => "no approver",
                        "terminal" => "in chat",
                        "cli" => "kalnor approve",
                        "web" => "web UI",
                        anderer => anderer,
                    }
                ));
            }
            _ => {}
        }
    }

    /// Fragt die Freigabe inline und schreibt die Antwort ueber dieselbe
    /// Kernfunktion wie `kalnor approve`. Ist schon entschieden (Arbeitsflaeche,
    /// `approve`), wird nicht mehr gefragt; ein verlorenes Rennen ist kein Fehler.
    fn freigabe_fragen(
        &self,
        run_id: &str,
        angefragt: &FreigabeAngefragt,
        frager: &mut dyn FreigabeFrager,
    ) {
        let Ok(lauf) = RunId::parse(run_id) else {
            return;
        };
        if kalnor_provider::freigabe::entscheidung_lesen(self.daten, &lauf, &angefragt.approval_id)
            .is_some()
        {
            return;
        }
        // Die Kurzvorschau ist nur fuer den Verlauf. Fehlt die Rohkopie im
        // Ledger, kann der Mensch die tatsaechlichen Argumente nicht pruefen.
        let antwort = match crate::terminal::json_zeile(&angefragt.input) {
            Ok(ziel) if !ziel.contains("[geschwärzt:") => {
                self.anzeige.absatz_schliessen();
                frager.fragen(&FreigabeAnfrage {
                    run_id: run_id.to_owned(),
                    approval_id: angefragt.approval_id.clone(),
                    werkzeug: format!("{}.{}", angefragt.server, angefragt.tool),
                    ziel,
                })
            }
            _ => {
                self.anzeige
                    .fehler("Approval denied. Arguments are not fully visible.");
                FreigabeAntwort::Ablehnen
            }
        };
        let entscheidung = match antwort {
            FreigabeAntwort::Erlauben => FreigabeEntscheidung::Allow,
            FreigabeAntwort::Ablehnen => FreigabeEntscheidung::Deny,
        };
        match kalnor_provider::freigabe::entscheiden(
            self.daten,
            &lauf,
            &angefragt.approval_id,
            entscheidung,
            "terminal",
        ) {
            Ok(()) => {}
            Err(
                kalnor_provider::freigabe::FreigabeFehler::SchonEntschieden
                | kalnor_provider::freigabe::FreigabeFehler::Abgelaufen,
            ) => self
                .anzeige
                .hinweis("The approval was already decided or expired."),
            Err(fehler) => self
                .anzeige
                .fehler(&format!("Failed to save approval: {fehler}")),
        }
    }

    fn fusszeile(&self, ereignisse: &[Ereignis], dauer: Duration) {
        let Some(preise) = self.preise else {
            return;
        };
        let projektion = projiziere(
            ereignisse,
            Quelle::Live,
            billing_modus(ereignisse),
            preise,
            &BillingEingaben::default(),
        );
        let zeilen = bericht_je_backend_modell(
            &[(ereignisse.to_vec(), projektion)],
            Berichtszeitraum::Gesamt,
            OffsetDateTime::now_utc(),
        );
        let summe = summiere(&zeilen);
        let tps = match summe.tokens_pro_sekunde {
            Wert::Bekannt(wert) => wert.to_string(),
            Wert::Unbekannt => "–".to_owned(),
        };
        self.anzeige.fusszeile(&format!(
            "new {} | cache {} | {tps} Tokens/s | {}",
            summe_de(summe.tokens.neu()),
            summe_de(summe.tokens.cache_read),
            dauer_text(dauer)
        ));
    }
}

/// Laedt die Preistabelle; ohne sie entfaellt die Fusszeile.
#[must_use]
pub fn preise_laden_still() -> Option<PreisTabelle> {
    konfig::preise_geladen().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn einst(backend: Backend, zugriff: &str) -> Einstellungen {
        Einstellungen {
            backend,
            modell: Some("m".to_owned()),
            zugriff: zugriff.to_owned(),
            reasoning: None,
            service_tier: None,
            cwd: PathBuf::from("/tmp/x"),
            mcp: Vec::new(),
            mcp_write: Vec::new(),
            skills: None,
        }
    }

    #[test]
    fn argumente_fuer_folgeauftrag_lokal() {
        let mut e = einst(Backend::Lokal, "write");
        e.reasoning = Some("low".to_owned());
        let a = lauf_argumente(&e, Some("sess_1"), Some("run_x"));
        let text = a.join(" ");
        assert!(text.starts_with("run --cwd /tmp/x --backend local --class local"));
        assert!(text.contains("--resume sess_1 --follows run_x --continue-conversation --model m"));
        assert!(text.contains("--access write"));
        assert!(text.contains("--reasoning low"));
        assert!(text.ends_with("--prompt-stdin"));
    }

    #[test]
    fn lokal_ohne_reasoning_schaltet_vererbung_ab() {
        let a = lauf_argumente(&einst(Backend::Lokal, "read"), None, None);
        let i = a.iter().position(|w| w == "--reasoning").expect("Option");
        assert_eq!(a[i + 1], "off");
    }

    #[test]
    fn argumente_claude_und_codex() {
        let a = lauf_argumente(&einst(Backend::Claude, "write"), None, None).join(" ");
        assert!(a.contains("--access write"));
        assert!(!a.contains("--tools"));
        assert!(!a.contains("--allow"));
        assert!(!a.contains("--reasoning"));
        let mut codex = einst(Backend::Codex, "read");
        codex.reasoning = Some("medium".to_owned());
        let a = lauf_argumente(&codex, Some("sess_1"), Some("run_x")).join(" ");
        assert!(a.contains("--effort medium"));
        assert!(a.contains("--access read"));
        assert!(!a.contains("--sandbox"));
        assert!(a.contains("--class subscription"));
    }

    struct Fest(FreigabeAntwort, Vec<FreigabeAnfrage>);

    impl FreigabeFrager for Fest {
        fn fragen(&mut self, anfrage: &FreigabeAnfrage) -> FreigabeAntwort {
            self.1.push(anfrage.clone());
            self.0
        }
    }

    #[test]
    fn freigabe_inline_schreibt_die_entscheidung_wie_approve() {
        use kalnor_provider::freigabe;
        let ort = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(ort.path().join("l.sqlite")).unwrap();
        let anzeige = Anzeige::neu(false);
        let sigint = Arc::new(AtomicU32::new(0));
        let starter = LaufStarter {
            ledger: &ledger,
            daten: ort.path(),
            anzeige: &anzeige,
            sigint: &sigint,
            preise: None,
            deltas: false,
        };
        let run = RunId::parse("run_11111111111111111111111111111111").unwrap();
        let angefragt = |id: &str| FreigabeAngefragt {
            approval_id: id.to_owned(),
            call_id: "c".to_owned(),
            server: "gridcraft".to_owned(),
            tool: "write_range".to_owned(),
            input: json!({
                "path": "a.xlsx",
                "content": format!("{}\n{}\u{1b}[2J\u{9b}\u{202e}", "a".repeat(4_001), id),
            }),
        };
        for (antwort, erwartet, id) in [
            (
                FreigabeAntwort::Erlauben,
                FreigabeEntscheidung::Allow,
                "apr_0000000000000001",
            ),
            (
                FreigabeAntwort::Ablehnen,
                FreigabeEntscheidung::Deny,
                "apr_0000000000000002",
            ),
        ] {
            freigabe::anfrage_ablegen(ort.path(), &run, id, freigabe::jetzt_ms() + 60_000).unwrap();
            let mut frager = Fest(antwort, Vec::new());
            starter.freigabe_fragen(run.as_str(), &angefragt(id), &mut frager);
            assert_eq!(frager.1.len(), 1);
            assert_eq!(frager.1[0].werkzeug, "gridcraft.write_range");
            let ziel = &frager.1[0].ziel;
            assert!(!ziel.chars().any(|c| c.is_control() || c == '\u{202e}'));
            assert_eq!(
                serde_json::from_str::<Value>(ziel).unwrap(),
                angefragt(id).input
            );
            assert_eq!(
                freigabe::entscheidung_lesen(ort.path(), &run, id),
                Some((erwartet, "terminal".to_owned()))
            );
            // Schon entschieden (etwa in der Arbeitsflaeche): es wird nicht mehr gefragt.
            let mut zweiter = Fest(FreigabeAntwort::Erlauben, Vec::new());
            starter.freigabe_fragen(run.as_str(), &angefragt(id), &mut zweiter);
            assert!(zweiter.1.is_empty());
        }
        let id = "apr_0000000000000003";
        freigabe::anfrage_ablegen(ort.path(), &run, id, freigabe::jetzt_ms() + 60_000).unwrap();
        let mut unvollstaendig = angefragt(id);
        unvollstaendig.input["content"] = json!("[geschwärzt:Test]");
        let mut frager = Fest(FreigabeAntwort::Erlauben, Vec::new());
        starter.freigabe_fragen(run.as_str(), &unvollstaendig, &mut frager);
        assert!(frager.1.is_empty());
        assert_eq!(
            freigabe::entscheidung_lesen(ort.path(), &run, id),
            Some((FreigabeEntscheidung::Deny, "terminal".to_owned()))
        );
    }

    #[test]
    fn mcp_und_skills_kommen_in_die_argumente() {
        let mut e = einst(Backend::Claude, "read");
        let a = lauf_argumente(&e, None, None).join(" ");
        assert!(!a.contains("--mcp") && !a.contains("--skills") && !a.contains("--approval"));
        e.mcp = vec!["gridcraft".to_owned(), "doku".to_owned()];
        e.skills = Some("none".to_owned());
        let a = lauf_argumente(&e, None, None).join(" ");
        assert!(a.contains("--mcp gridcraft,doku"));
        assert!(a.contains("--skills none"));
        assert!(!a.contains("--approval-external"));
        e.mcp_write = vec!["gridcraft".to_owned()];
        let a = lauf_argumente(&e, None, None).join(" ");
        assert!(a.contains("--mcp-write gridcraft"));
        assert!(a.contains("--approval-external"));
    }

    #[test]
    fn live_zeigen_liest_inkrementell_und_nur_mit_deltas() {
        use kalnor_provider::live::LiveDatei;
        let ort = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(ort.path().join("l.sqlite")).unwrap();
        let anzeige = Anzeige::neu(false);
        let sigint = Arc::new(AtomicU32::new(0));
        let run = RunId::parse("run_33333333333333333333333333333333").unwrap();
        let mut live = LiveDatei::oeffnen(ort.path(), &run).unwrap();
        let starter = |deltas| LaufStarter {
            ledger: &ledger,
            daten: ort.path(),
            anzeige: &anzeige,
            sigint: &sigint,
            preise: None,
            deltas,
        };
        live.start(0);
        live.text(0, "Hal");
        live.text(0, "lo");
        // Der Schreiber puffert bis zu 50 ms; der Takt des Transports leert ihn.
        thread::sleep(Duration::from_millis(80));
        live.takt();
        let mut strom = Strom::default();
        starter(true).live_zeigen(&run, &mut strom);
        assert_eq!(strom.segmente.len(), 1);
        assert_eq!(strom.segmente[0].text, "Hallo");
        assert!(strom.text_gezeigt && strom.segmente[0].ende.is_none());
        live.text(0, " Welt");
        live.ende(0, "fehler");
        starter(true).live_zeigen(&run, &mut strom);
        assert_eq!(strom.segmente[0].text, "Hallo Welt");
        assert_eq!(strom.segmente[0].ende.as_deref(), Some("fehler"));
        // Ohne Deltas bleibt die Datei ungelesen.
        let mut anderer = Strom::default();
        starter(false).live_zeigen(&run, &mut anderer);
        assert!(anderer.segmente.is_empty() && anderer.live_offset == 0);
    }

    fn segment(seg: u64, text: &str, ende: Option<&str>) -> LiveSegment {
        LiveSegment {
            seg,
            text: text.to_owned(),
            ende: ende.map(str::to_owned),
        }
    }

    #[test]
    fn abgleich_ledger_text_mit_live_segmenten() {
        // Alles live gezeigt, auch mit abweichendem Leerraum am Rand.
        let mut s = Strom::default();
        s.segmente
            .push_back(segment(0, "Hallo Welt", Some("fertig")));
        assert_eq!(s.abgleichen("Hallo Welt\n"), Abgleich::Gezeigt);
        // Nur ein Anfang live gezeigt: der Rest wird nachgetragen.
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "Hallo", Some("fertig")));
        assert_eq!(
            s.abgleichen("Hallo Welt"),
            Abgleich::Rest(" Welt".to_owned())
        );
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "Hallo ", Some("fertig")));
        assert_eq!(
            s.abgleichen("Hallo Welt"),
            Abgleich::Rest("Welt".to_owned())
        );
        // Abgebrochene und leere Segmente (Werkzeugrunde ohne Begleittext) werden
        // uebersprungen; das passende Segment gehoert zum Text.
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "halb", Some("abbruch")));
        s.segmente.push_back(segment(1, "", Some("fertig")));
        s.segmente.push_back(segment(2, "Antwort", Some("fertig")));
        assert_eq!(s.abgleichen("Antwort"), Abgleich::Gezeigt);
        assert!(s.segmente.is_empty());
        // Ein leerer Ledger-Text (leere Schlussantwort) verbraucht ein leeres Segment.
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "", Some("fertig")));
        assert_eq!(s.abgleichen(""), Abgleich::Gezeigt);
        // Nichts live gezeigt (Datei gekappt, Strom aus): ganzer Text.
        assert_eq!(Strom::default().abgleichen("x"), Abgleich::Voll);
        // Abweichung: ganzer Ledger-Text, das Segment ist verbraucht.
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "anders", Some("fertig")));
        assert_eq!(s.abgleichen("Ganz neu"), Abgleich::Voll);
        assert!(s.segmente.is_empty());
    }

    #[test]
    fn abgleich_teiltext_gehoert_zum_abgebrochenen_segment() {
        // Live gezeigt und abgebrochen: der Teiltext des Ledgers erscheint nicht doppelt.
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "", Some("fertig")));
        s.segmente
            .push_back(segment(1, "Das ist ein halber", Some("abbruch")));
        assert_eq!(
            s.abgleichen_teil("Das ist ein halber"),
            (Abgleich::Gezeigt, true)
        );
        assert!(s.segmente.is_empty());
        // Segment ohne Ende (Prozess vor dem Ende-Ereignis beendet).
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "Wort0", None));
        assert_eq!(
            s.abgleichen_teil("Wort0 Wort1"),
            (Abgleich::Rest(" Wort1".to_owned()), false)
        );
        // Nur ein fertiges Segment mit Text: gehoert nicht zum Teiltext.
        let mut s = Strom::default();
        s.segmente.push_back(segment(0, "Fertig", Some("fertig")));
        assert_eq!(s.abgleichen_teil("halb"), (Abgleich::Voll, false));
        assert_eq!(s.segmente.len(), 1);
        // Nichts live gezeigt.
        assert_eq!(
            Strom::default().abgleichen_teil("x"),
            (Abgleich::Voll, false)
        );
    }

    #[test]
    fn werkzeugziel_und_dauer() {
        assert_eq!(werkzeug_ziel(&json!({"path": "src/a.rs"})), "src/a.rs");
        assert_eq!(werkzeug_ziel(&json!({"command": "ls\nrm"})), "ls");
        assert_eq!(werkzeug_ziel(&json!({})), "");
        assert!(werkzeug_ziel(&json!({"x": "y"})).contains("\"x\""));
        assert_eq!(
            werkzeug_ziel(&json!({"path": "a".repeat(100)}))
                .chars()
                .count(),
            70
        );
        assert_eq!(dauer_text(Duration::from_millis(340)), "340 ms");
        assert_eq!(dauer_text(Duration::from_millis(3150)), "3,1 s");
        assert_eq!(dauer_text(Duration::from_secs(125)), "2 min 05 s");
    }
}
