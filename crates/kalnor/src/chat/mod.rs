//! `kalnor chat`: eine Unterhaltung im Terminal.
//!
//! Jede Eingabe ist ein Lauf von `kalnor run` (Kindprozess, keine zweite
//! Laufmaschine), jede Folgeeingabe ein Folgeauftrag mit `--follows` und
//! `--resume`; damit ist es dieselbe Unterhaltung wie in der Arbeitsfläche.

pub mod anhang;
mod anzeige;
mod bildschirm;
mod diktat;
mod eingabe;
mod fortsetzen;
mod lauf;
pub mod slash;
mod statuszeile;
mod warteliste;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::bericht::{Berichtszeitraum, ModellBericht, bericht_je_backend_modell};
use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::projektion::{BillingEingaben, Quelle, projiziere};
use kalnor_ledger::{EventStore as _, StateStore as _};
use kalnor_protocol::{Payload, RunId};
use kalnor_provider::{sitzung_laden, sitzungs_verzeichnis};
use serde_json::Value;
use signal_hook::consts::SIGINT;
use time::OffsetDateTime;

use crate::backend::Backend;
use crate::befehle::{self, Daten};
use crate::bericht::{billing_modus, summe_de, summiere, usd_de};
use crate::cli::ChatArgs;
use crate::fehler::Fehler;
use crate::lokal;
use crate::web::modelle::{zugriff_erlaubt, zugriff_stufen};

use anzeige::Anzeige;
use eingabe::{Eingabe, Lesen, Terminal, Zeilen, fortsetzungen_aufloesen, stdin_ist_terminal};
use lauf::{LaufStarter, lauf_argumente, preise_laden_still};
use slash::{Analyse, Slash, analysieren, hilfe_text};
use warteliste::{Auftrag, MAX_AUFTRAEGE, Warteliste};

/// Einstellungen, die `/model`, `/backend`, `/access` und `/reasoning` im
/// Gespraech aendern.
#[derive(Debug, Clone)]
pub struct Einstellungen {
    /// Ausgewähltes Backend für Folgeaufträge.
    pub backend: Backend,
    /// `None`: Standardmodell des Backends.
    pub modell: Option<String>,
    /// `read`, `write` oder `exec`.
    pub zugriff: String,
    /// Reasoning-Aufwand für Folgeaufträge; leer bedeutet Backend-Standard.
    pub reasoning: Option<String>,
    /// Optional service tier (`fast` for claude/codex, `flex` for codex).
    pub service_tier: Option<String>,
    /// Arbeitsverzeichnis der Unterhaltung.
    pub cwd: PathBuf,
    /// MCP-Server fuer die naechsten Auftraege (`/mcp`); leer: keine.
    pub mcp: Vec<String>,
    /// Davon Server mit erlaubten schreibenden Werkzeugen (Freigabe je Aufruf).
    pub mcp_write: Vec<String>,
    /// Skills fuer die naechsten Auftraege (`/skills`); `None`: Standard des Backends.
    pub skills: Option<String>,
}

/// Anfrage einer Freigabe je Aufruf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreigabeAnfrage {
    /// Lauf-ID des anfragenden Laufs.
    pub run_id: String,
    /// Eindeutige ID der Freigabeanfrage.
    pub approval_id: String,
    /// Name des Werkzeugs, z. B. `server.tool`.
    pub werkzeug: String,
    /// Vollstaendige Argumente als terminal-sichere JSON-Zeile, nie die Kurzvorschau.
    pub ziel: String,
}

/// Entscheidung des Menschen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreigabeAntwort {
    /// Freigabe für diesen einzelnen Werkzeugaufruf erteilt.
    Erlauben,
    /// Werkzeugaufruf abgelehnt.
    Ablehnen,
}

/// Schnittstelle fuer Freigaben inline im Chat: `LaufStarter` ruft `fragen`,
/// sobald das Ereignis `approval_requested` im Ledger steht, und schreibt die
/// Antwort ueber dieselbe Kernfunktion wie `kalnor approve`.
pub trait FreigabeFrager {
    /// Fragt den Benutzer nach der Entscheidung für eine einzelne Freigabeanfrage.
    fn fragen(&mut self, anfrage: &FreigabeAnfrage) -> FreigabeAntwort;
    /// Verarbeitet bereitstehende Folgeeingaben im Takt der Laufbeobachtung.
    fn eingaben_abholen(&mut self) {}
}

/// Fragt am Terminal; ohne Terminal oder bei Abbruch gilt Ablehnen.
pub struct TerminalFrager<'a>(pub &'a mut dyn Eingabe);

impl FreigabeFrager for TerminalFrager<'_> {
    fn fragen(&mut self, anfrage: &FreigabeAnfrage) -> FreigabeAntwort {
        let Ok(werkzeug) = crate::terminal::json_zeile(&anfrage.werkzeug) else {
            return FreigabeAntwort::Ablehnen;
        };
        let frage = format!("Approval: allow {werkzeug} {}? [y/N] ", anfrage.ziel);
        // Werkzeugziel stammt vom Modell: keine Steuersequenzen, einzeilig.
        let frage = crate::terminal::terminal_sicher_zeile(&frage);
        match self.0.freigabe(&frage) {
            Some(antwort) if ja(&antwort) => FreigabeAntwort::Erlauben,
            _ => FreigabeAntwort::Ablehnen,
        }
    }
}

/// Einziger Leser während eines Laufs. Enter übernimmt einen Folgeauftrag
/// mit seinen Bildern. Eine Freigabe benutzt den getrennten Bestätigungsdialog.
struct LaufEingabe<'a> {
    eingabe: &'a mut dyn Eingabe,
    liste: &'a mut Warteliste,
}

impl FreigabeFrager for LaufEingabe<'_> {
    fn fragen(&mut self, anfrage: &FreigabeAnfrage) -> FreigabeAntwort {
        TerminalFrager(self.eingabe).fragen(anfrage)
    }

    fn eingaben_abholen(&mut self) {
        // Große Pastes dürfen die Beobachtung des Kindes nicht aushungern.
        for _ in 0..=MAX_AUFTRAEGE {
            let Some(roh) = self.eingabe.lauf_eingabe(self.liste.platz()) else {
                break;
            };
            let bilder = self.eingabe.bildmarken();
            if roh.trim().is_empty() && bilder.is_empty() {
                continue;
            }
            self.eingabe.merken(&roh);
            let text = fortsetzungen_aufloesen(&roh);
            self.liste.aufnehmen(Auftrag { text, bilder });
            self.eingabe.warteliste(self.liste);
        }
    }
}

fn ja_nein(wert: bool) -> &'static str {
    if wert { "yes" } else { "no" }
}

fn ja(antwort: &str) -> bool {
    matches!(
        antwort.trim().to_lowercase().as_str(),
        "j" | "ja" | "y" | "yes"
    )
}

#[derive(PartialEq, Eq)]
enum Weiter {
    Ja,
    Unterbrochen,
    Ende,
}

struct Sitzung {
    /// Explizite Wahl per --access oder /access gilt auch für später geöffnete Läufe.
    zugriff_vorgegeben: Option<String>,
    eingefuegte_bilder: Vec<tempfile::NamedTempFile>,
    wochenrest: Option<statuszeile::Wochenrest>,
    einst: Einstellungen,
    /// Laeufe der Unterhaltung, aeltester zuerst.
    kette: Vec<RunId>,
    session: Option<String>,
    daten: Daten,
    anzeige: Anzeige,
    sigint: Arc<AtomicU32>,
    preise: Option<PreisTabelle>,
    interaktiv: bool,
    /// Wert von `--stream`: `always`, `auto` oder `never`.
    stream: String,
    /// Textdeltas live zeigen (siehe `stream`; bei `auto` nur mit Terminal auf stdout).
    deltas: bool,
    /// Alle Laeufe endeten `succeeded` (Exitcode ohne Terminal).
    alles_gut: bool,
    /// Kurzlebiger Status-Cache gegen Platten-I/O vor jedem Prompt (30 s TTL).
    kontingent_cache: RefCell<Option<(Backend, Instant, String)>>,
    /// Kurzlebiger Cache für `/model` und `/backend` (15 s TTL).
    backends_cache: RefCell<Option<(Instant, Vec<Value>)>>,
    /// Einmalige Statusmeldung nach `/cls`, verschwindet bei der nächsten Eingabe.
    transient_status: Option<String>,
    /// Gemeinsamer Vorschlagsspeicher für die Live-Select-Box.
    vorschlaege: Option<Arc<eingabe::VorschlagSpeicher>>,
}

fn fortsetzung_laden(
    args: &ChatArgs,
    daten: &befehle::Daten,
    cwd: &std::path::Path,
) -> Result<Option<fortsetzen::Fortsetzung>, Fehler> {
    let ergebnis = if let Some(eingabe) = &args.resume {
        let id = RunId::parse(eingabe)
            .map_err(|_| Fehler::Bedienung(format!("chat: invalid --resume run ID: {eingabe}")))?;
        Some(fortsetzen::laden(&daten.ledger, &daten.wurzel, &id))
    } else if args.weiter {
        Some(
            fortsetzen::letzter_im_ordner(&daten.ledger, cwd)
                .and_then(|id| fortsetzen::laden(&daten.ledger, &daten.wurzel, &id)),
        )
    } else {
        None
    };
    ergebnis
        .transpose()
        .map_err(|text| Fehler::Bedienung(format!("chat: {text}")))
}

struct FortsetzungStand {
    kette: Vec<RunId>,
    session: Option<String>,
    wochenrest: Option<statuszeile::Wochenrest>,
}

fn fortsetzung_anwenden(
    args: &ChatArgs,
    backend: Backend,
    einst: &mut Einstellungen,
    fort: fortsetzen::Fortsetzung,
) -> Result<FortsetzungStand, Fehler> {
    if args.cwd.is_some() && fort.cwd != einst.cwd {
        return Err(Fehler::Bedienung(format!(
            "chat: conversation belongs to {}, not {}",
            fort.cwd.display(),
            einst.cwd.display()
        )));
    }
    einst.cwd = fort.cwd;
    einst.backend = if args.backend.is_some() {
        backend
    } else {
        fort.backend
    };
    einst.modell = if einst.backend == fort.backend {
        args.modell.clone().or(fort.modell.clone())
    } else {
        args.modell.clone()
    };
    let wechsel = einst.backend != fort.backend || einst.modell != fort.modell;
    einst.zugriff = args.zugriff.clone().unwrap_or(fort.zugriff);
    if args.zugriff.is_none() && !zugriff_erlaubt(einst.backend, &einst.zugriff) {
        einst.zugriff = "read".to_owned();
    }
    if args.reasoning.is_none() {
        einst.reasoning = fort
            .reasoning
            .filter(|stufe| !wechsel || einst.effort_pruefen(stufe).is_ok());
    }
    // Die Werkzeugauswahl des letzten Laufs gilt weiter.
    einst.mcp = fort.mcp;
    einst.mcp_write = fort.mcp_write;
    einst.skills = fort.skills;
    let session = if wechsel { None } else { fort.session };
    Ok(FortsetzungStand {
        kette: fort.kette,
        session,
        wochenrest: fort.wochenrest,
    })
}

/// Fuehrt `kalnor chat` aus.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn Arbeitsverzeichnis, Backend, Fortsetzung oder
/// Terminaleinstellungen ungültig sind.
pub fn chat(args: ChatArgs) -> Result<i32, Fehler> {
    let interaktiv = stdin_ist_terminal();
    let angefordert = match &args.cwd {
        Some(pfad) => pfad.clone(),
        None => std::env::current_dir()?,
    };
    let cwd = std::fs::canonicalize(&angefordert).map_err(|_| {
        Fehler::Bedienung(format!(
            "chat: --cwd is not a directory: {}",
            angefordert.display()
        ))
    })?;
    if !cwd.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "chat: --cwd is not a directory: {}",
            cwd.display()
        )));
    }
    let backend = Backend::fuer_aufruf(args.backend.as_deref())?;
    let mut einst = Einstellungen {
        backend,
        modell: args.modell.clone(),
        zugriff: args.zugriff.clone().unwrap_or_else(|| "read".to_owned()),
        reasoning: args.reasoning.clone().filter(|stufe| stufe != "off"),
        service_tier: args.service_tier.clone(),
        cwd,
        mcp: Vec::new(),
        mcp_write: Vec::new(),
        skills: None,
    };
    let daten = befehle::daten_oeffnen()?;
    let (mut kette, mut session, mut wochenrest, mut fortgesetzt) = (Vec::new(), None, None, false);
    if let Some(fort) = fortsetzung_laden(&args, &daten, &einst.cwd)? {
        let stand = fortsetzung_anwenden(&args, backend, &mut einst, fort)?;
        kette = stand.kette;
        session = stand.session;
        wochenrest = stand.wochenrest;
        fortgesetzt = true;
    }

    pruefe_einstellungen(&einst)?;
    let sigint = sigint_zaehler()?;
    let stream = match args.stream.as_deref() {
        Some("always" | "on") => "always",
        Some("never" | "off") => "never",
        _ => "auto",
    };
    let mut sitzung = Sitzung {
        zugriff_vorgegeben: args.zugriff.clone(),
        eingefuegte_bilder: Vec::new(),
        wochenrest,
        einst,
        kette,
        session,
        daten,
        anzeige: Anzeige::neu(interaktiv),
        sigint,
        preise: preise_laden_still(),
        interaktiv,
        stream: stream.to_owned(),
        deltas: stream_deltas(stream, std::io::IsTerminal::is_terminal(&std::io::stdout())),
        alles_gut: true,
        kontingent_cache: RefCell::new(None),
        backends_cache: RefCell::new(None),
        transient_status: None,
        vorschlaege: None,
    };

    if interaktiv {
        let verlauf = sitzung.daten.wurzel.join("chat-history.txt");
        let mut terminal =
            Terminal::neu(verlauf, Arc::clone(&sitzung.sigint)).map_err(Fehler::Bedienung)?;
        let bildschirm = terminal.ansicht_starten();
        sitzung.anzeige.bildschirm_setzen(bildschirm);
        let speicher = Arc::new(sitzung.vorschlaege_starten());
        terminal.vorschlag_speicher(Arc::clone(&speicher));
        sitzung.hintergrund_vorwaermen(Arc::clone(&speicher));
        sitzung.vorschlaege = Some(speicher);
        sitzung.kopf(fortgesetzt, terminal.getrennter_bildschirm());
        sitzung.schleife(&mut terminal);
        Ok(0)
    } else {
        let stdin = std::io::stdin();
        let mut zeilen = Zeilen::neu(stdin.lock());
        sitzung.schleife(&mut zeilen);
        Ok(i32::from(!sitzung.alles_gut))
    }
}

/// Textdeltas live zeigen? `always`: ja; `never`: nein; `auto`: nur mit Terminal auf
/// stdout (ohne Terminal bleibt es bei vollstaendigen Antworten je Segment, damit Skripte
/// keine halben Antworten sehen).
fn stream_deltas(stream: &str, stdout_terminal: bool) -> bool {
    match stream {
        "always" => true,
        "never" => false,
        _ => stdout_terminal,
    }
}

/// Prueft Zugriff und Reasoning gegen das Backend.
fn pruefe_einstellungen(einst: &Einstellungen) -> Result<(), Fehler> {
    if !zugriff_erlaubt(einst.backend, &einst.zugriff) {
        let grund = crate::zugriff::Stufe::parsen(&einst.zugriff)
            .and_then(|stufe| crate::zugriff::gesperrt_grund(einst.backend, stufe))
            .map_or_else(String::new, |grund| format!(": {grund}"));
        return Err(Fehler::Bedienung(format!(
            "chat: --access {} is not available for {} (allowed: {}){grund}",
            einst.zugriff,
            einst.backend.name(),
            zugriff_stufen(einst.backend).join(", ")
        )));
    }
    if matches!(einst.zugriff.as_str(), "none" | "read") && !einst.mcp_write.is_empty() {
        return Err(Fehler::Bedienung(
            "chat: writing MCP servers (mcp_write) require --access write or exec; \
             read is a write ceiling"
                .to_owned(),
        ));
    }
    if let Some(modell) = &einst.modell
        && modell.starts_with('-')
    {
        return Err(Fehler::Bedienung(
            "chat: model must not start with '-'".to_owned(),
        ));
    }
    if let Some(stufe) = &einst.reasoning {
        einst.effort_pruefen(stufe)?;
    }
    if let Some(tier) = einst.service_tier.as_deref() {
        pruefe_service_tier(einst.backend, tier)?;
    }
    Ok(())
}

fn pruefe_service_tier(backend: Backend, tier: &str) -> Result<(), Fehler> {
    match (backend, tier) {
        (Backend::Codex, "fast" | "flex") | (Backend::Claude, "fast") => Ok(()),
        (Backend::Claude, "flex") => Err(Fehler::Bedienung(
            "chat: --service-tier flex is only valid for --backend codex (claude only supports fast)"
                .to_owned(),
        )),
        _ => Err(Fehler::Bedienung(format!(
            "chat: --service-tier {tier} is not supported by {}",
            backend.name()
        ))),
    }
}

impl Einstellungen {
    fn effort_modell(&self) -> Option<String> {
        self.modell
            .clone()
            .or_else(|| self.backend.standard_modell())
    }

    fn effort_stufen(&self) -> Vec<&'static str> {
        if self.backend == Backend::Lokal
            && !lokal::aufloesen(self.modell.as_deref())
                .is_ok_and(|ziel| ziel.server.kennt_reasoning())
        {
            return Vec::new();
        }
        crate::effort::stufen_fuer_modell(self.backend, self.effort_modell().as_deref())
    }

    fn effort_pruefen(&self, stufe: &str) -> Result<(), Fehler> {
        crate::effort::pruefen_modell(self.backend, self.effort_modell().as_deref(), stufe)?;
        if self.backend == Backend::Lokal {
            let ziel = lokal::aufloesen(self.modell.as_deref())?;
            lokal::reasoning_pruefen(&ziel.server, stufe)?;
        }
        Ok(())
    }
}

/// Zaehlt Ctrl+C (SIGINT) fuer die Lebenszeit des Prozesses.
fn sigint_zaehler() -> Result<Arc<AtomicU32>, Fehler> {
    let zaehler = Arc::new(AtomicU32::new(0));
    let mut signale = signal_hook::iterator::Signals::new([SIGINT])?;
    let kopie = Arc::clone(&zaehler);
    thread::spawn(move || {
        for _ in signale.forever() {
            kopie.fetch_add(1, Ordering::SeqCst);
        }
    });
    Ok(zaehler)
}

impl Sitzung {
    fn kopf(&self, fortgesetzt: bool, bildschirm: bool) {
        if bildschirm {
            self.anzeige.projekt(&self.einst.cwd);
        } else {
            self.anzeige
                .titel(concat!("  Kalnor (v", env!("CARGO_PKG_VERSION"), ")"));
            self.anzeige
                .hinweis(&format!("  {}", statuszeile::ordner(&self.einst.cwd)));
            self.anzeige
                .hinweis(&format!("  access {}", self.einst.zugriff));
        }

        if fortgesetzt {
            self.anzeige.hinweis(&format!(
                "Conversation resumed ({} prompts, last {}).",
                self.kette.len(),
                self.kette
                    .last()
                    .map_or("-".to_owned(), ToString::to_string)
            ));
        }
        if !bildschirm {
            self.anzeige.hinweis("  /help for commands and shortcuts");
        }
    }

    fn status_anzeigen(&self, eingabe: &mut dyn Eingabe, zustand: &str) {
        if eingabe.getrennter_bildschirm() {
            eingabe.status(&statuszeile::text(
                &self.einst,
                zustand,
                self.eingefuegte_bilder.len(),
                self.wochenrest,
                &self.kontingent_text(),
            ));
        }
    }

    fn zeile_verarbeiten(&mut self, roh: String, eingabe: &mut dyn Eingabe) -> Weiter {
        let bildmarken = eingabe.bildmarken();
        let text = fortsetzungen_aufloesen(&roh);
        if text.trim().is_empty() {
            if self.eingefuegte_bilder.is_empty() && bildmarken.is_empty() {
                return Weiter::Ja;
            }
        } else {
            eingabe.merken(&roh);
        }
        self.sigint.store(0, Ordering::SeqCst);
        // Eine Zeile mit echten Bildmarken ist der zugehoerige Bildauftrag.
        let mut analyse = if bildmarken.is_empty() {
            analysieren(&text)
        } else {
            Analyse::Auftrag(text)
        };
        let mut liste = Warteliste::default();
        let einzel = matches!(&analyse, Analyse::Auftrag(_));
        // Bereits bestätigte Eingaben stehen vor allem, was während
        // einer synchronen Beobachtung eines anderen Laufs eintrifft.
        match &mut analyse {
            Analyse::Auftrag(text) => {
                liste.aufnehmen(Auftrag {
                    text: std::mem::take(text),
                    bilder: bildmarken,
                });
            }
            Analyse::Befehl(Slash::Queue(auftraege)) => {
                for text in auftraege.drain(..) {
                    liste.aufnehmen(text.into());
                }
            }
            _ => {}
        }
        let bisheriges_backend = self.einst.backend;
        if !matches!(
            &analyse,
            Analyse::Befehl(Slash::Quit | Slash::New | Slash::Cls | Slash::Runs(_))
                | Analyse::Fehler(_)
        ) {
            match self.unterhaltung_abgleichen(eingabe, &mut liste) {
                Ok(true) => {}
                Ok(false) => {
                    self.serie_anhalten(&mut liste, eingabe);
                    self.anzeige
                        .hinweis("Detached from run. Input saved to history.");
                    return Weiter::Ja;
                }
                Err(fehler) => {
                    self.serie_anhalten(&mut liste, eingabe);
                    self.anzeige.fehler(&fehler);
                    self.alles_gut = false;
                    return Weiter::Ja;
                }
            }
        }
        if self.einst.backend != bisheriges_backend
            && matches!(
                &analyse,
                Analyse::Auftrag(_) | Analyse::Befehl(Slash::Queue(_))
            )
        {
            self.serie_anhalten(&mut liste, eingabe);
            self.anzeige.hinweis(&format!(
                "Backend switched to {} in another view. Check the setting and resend the prompt.",
                self.einst.backend.name(),
            ));
            self.alles_gut = false;
            return Weiter::Ja;
        }
        let mut weiter = match analyse {
            Analyse::Befehl(befehl) => self.befehl(befehl, eingabe, &mut liste),
            Analyse::Fehler(meldung) => {
                self.anzeige.fehler(&meldung);
                Weiter::Ja
            }
            Analyse::Auftrag(_) => Weiter::Ja,
        };
        if !liste.angehalten() && !liste.wartend().is_empty() {
            if weiter == Weiter::Ja {
                weiter = self.abarbeiten(&mut liste, eingabe, einzel);
            } else {
                self.serie_anhalten(&mut liste, eingabe);
            }
        }
        weiter
    }

    fn schleife(&mut self, eingabe: &mut dyn Eingabe) {
        let mut strg_c_zuvor = false;
        if eingabe.interaktiv() {
            eingabe.effort_stufen(self.einst.effort_stufen());
        }
        eingabe.warteliste(&Warteliste::default());
        loop {
            self.vorschlaege_aktualisieren();
            let zustand = self
                .transient_status
                .take()
                .unwrap_or_else(|| "Ready".to_owned());
            self.status_anzeigen(eingabe, &zustand);
            match eingabe.lesen("kalnor> ") {
                Lesen::Ende => break,
                Lesen::Unterbrochen => {
                    if strg_c_zuvor {
                        break;
                    }
                    strg_c_zuvor = true;
                    self.anzeige
                        .hinweis("Ctrl+C: press Ctrl+C again or Ctrl+D to exit the session.");
                }
                Lesen::Zeile(roh) => {
                    let weiter = self.zeile_verarbeiten(roh, eingabe);
                    if weiter == Weiter::Ende {
                        break;
                    }
                    strg_c_zuvor = weiter == Weiter::Unterbrochen;
                }
            }
        }
    }

    /// Übernimmt Folgeaufträge, die außerhalb dieses Terminalchats gestartet
    /// wurden. Der neue Auftrag bleibt während der Beobachtung im Aufrufer.
    fn unterhaltung_abgleichen(
        &mut self,
        eingabe: &mut dyn Eingabe,
        liste: &mut Warteliste,
    ) -> Result<bool, String> {
        let Some(letzter) = self.kette.last() else {
            return Ok(true);
        };
        let spitze = crate::unterhaltung::Zweige::laden(&self.daten.ledger)
            .and_then(|zweige| zweige.spitze(letzter))
            .map_err(|fehler| fehler.to_string())?;
        if spitze == *letzter {
            return Ok(true);
        }
        let stand = fortsetzen::laden_am_lauf(&self.daten.ledger, &self.daten.wurzel, &spitze)?;
        if stand.cwd != self.einst.cwd {
            return Err(
                "The follow-up prompt belongs to a different working directory.".to_owned(),
            );
        }
        let Some(index) = stand.kette.iter().position(|id| id == letzter) else {
            return Err("Could not resume conversation branch.".to_owned());
        };
        for id in &stand.kette[index + 1..] {
            self.anzeige
                .hinweis(&format!("Prompt from another view ({id})"));
            self.status_anzeigen(eingabe, "Another prompt is running · Ctrl+C detaches");
            if !liste.wartend().is_empty() {
                eingabe.warteliste(liste);
            }
            eingabe.lauf_aktiv(true);
            let starter = LaufStarter {
                ledger: &self.daten.ledger,
                daten: &self.daten.wurzel,
                anzeige: &self.anzeige,
                sigint: &self.sigint,
                preise: self.preise.as_ref(),
                deltas: self.deltas,
            };
            let beobachtet = starter.beobachten(id, &mut LaufEingabe { eingabe, liste });
            eingabe.lauf_aktiv(false);
            if !beobachtet? {
                return Ok(false);
            }
            let stand = fortsetzen::laden_am_lauf(&self.daten.ledger, &self.daten.wurzel, id)?;
            self.einst.backend = stand.backend;
            self.einst.modell = stand.modell;
            self.einst.zugriff = stand.zugriff;
            self.einst.reasoning = stand.reasoning;
            self.einst.mcp = stand.mcp;
            self.einst.mcp_write = stand.mcp_write;
            self.einst.skills = stand.skills;
            self.session = stand.session;
            self.wochenrest = stand.wochenrest;
            self.kette = stand.kette;
        }
        if eingabe.interaktiv() {
            eingabe.effort_stufen(self.einst.effort_stufen());
        }
        Ok(true)
    }
    fn nach_unterbrechung(&self) -> Weiter {
        match self.sigint.load(Ordering::SeqCst) {
            0 => Weiter::Ja,
            1 => Weiter::Unterbrochen,
            _ => Weiter::Ende,
        }
    }

    /// Führt einen Auftrag aus. Nur ein erfolgreicher Lauf darf den nächsten
    /// Auftrag einer Serie freigeben.
    fn auftrag(
        &mut self,
        text: &str,
        eingabe: &mut dyn Eingabe,
        bildmarken: &[tempfile::NamedTempFile],
        position: Option<(usize, usize)>,
        liste: &mut Warteliste,
    ) -> bool {
        if eingabe.getrennter_bildschirm() {
            if let Some((nummer, gesamt)) = position {
                self.anzeige
                    .titel(&format!("Running prompt {nummer}/{gesamt}"));
            } else {
                self.anzeige.titel("You");
            }
            if text.trim().is_empty() {
                self.anzeige.hinweis("Image attachment");
            } else {
                self.anzeige.hinweis(text);
            }
        }
        let aufloesung = match anhang::aufloesen(text, &self.einst.cwd) {
            Ok(aufloesung) => aufloesung,
            Err(meldung) => {
                self.anzeige.fehler(&format!("Rejected: {meldung}"));
                self.alles_gut = false;
                return false;
            }
        };
        for pfad in &aufloesung.unbekannt {
            self.anzeige
                .hinweis(&format!("@{pfad} not found; kept as text in prompt."));
        }
        if !aufloesung.angehaengt.is_empty() {
            self.anzeige
                .hinweis(&format!("Attached: {}", aufloesung.angehaengt.join(", ")));
        }
        // `kalnor run` lehnt Prompts mit fuehrendem `-` ab.
        let prompt = if aufloesung.auftrag.starts_with('-') {
            format!("\n{}", aufloesung.auftrag)
        } else {
            aufloesung.auftrag
        };

        let mut session = self.session.clone();
        if let Some(sitzung) = &session
            && self.einst.backend.ist_provider()
            && sitzung_laden(&sitzungs_verzeichnis(&self.daten.wurzel), sitzung).is_err()
        {
            self.anzeige.hinweis(
                "History of the interrupted prompt was not saved; \
                 the follow-up starts without prior context.",
            );
            session = None;
        }
        let mut argumente = lauf_argumente(
            &self.einst,
            session.as_deref(),
            self.kette.last().map(RunId::as_str),
        );
        let bilder = bildmarken
            .iter()
            .map(tempfile::NamedTempFile::path)
            .chain(aufloesung.bilder.iter().map(PathBuf::as_path))
            .chain(
                self.eingefuegte_bilder
                    .iter()
                    .map(tempfile::NamedTempFile::path),
            );
        if bildmarken.len() + aufloesung.bilder.len() + self.eingefuegte_bilder.len()
            > befehle::MAX_BILD_ANHAENGE
        {
            self.anzeige
                .fehler("At most 10 image attachments per prompt.");
            self.alles_gut = false;
            return false;
        }
        for bild in bilder {
            let Some(pfad) = bild.to_str() else {
                self.anzeige.fehler("The image path is not valid UTF-8.");
                self.alles_gut = false;
                return false;
            };
            argumente.extend(["--image".to_owned(), pfad.to_owned()]);
        }
        // Streaming des Transports: `always` erzwingt es (auch fuer local), `never` schaltet
        // es ab; sonst gilt der Standard des Anbieters.
        if self.einst.backend.ist_provider() {
            match self.stream.as_str() {
                "always" => argumente.push("--stream=on".to_owned()),
                "never" => argumente.push("--stream=off".to_owned()),
                _ => {}
            }
        }
        let starter = LaufStarter {
            ledger: &self.daten.ledger,
            daten: &self.daten.wurzel,
            anzeige: &self.anzeige,
            sigint: &self.sigint,
            preise: self.preise.as_ref(),
            deltas: self.deltas,
        };
        self.status_anzeigen(eingabe, "Running");
        eingabe.lauf_aktiv(true);
        let ergebnis = starter.ausfuehren(&argumente, &prompt, &mut LaufEingabe { eingabe, liste });
        eingabe.lauf_aktiv(false);
        self.anzeige.projekt(&self.einst.cwd);
        self.auftrag_ergebnis_verarbeiten(ergebnis)
    }

    fn auftrag_ergebnis_verarbeiten(
        &mut self,
        ergebnis: Result<lauf::LaufErgebnis, String>,
    ) -> bool {
        match ergebnis {
            Err(meldung) => {
                self.anzeige.fehler(&meldung);
                self.alles_gut = false;
                false
            }
            Ok(ergebnis) => {
                if ergebnis.gestartet {
                    self.eingefuegte_bilder.clear();
                    self.wochenrest = ergebnis.wochenrest;
                    self.kontingent_cache.borrow_mut().take();
                }
                if !ergebnis.erfolg {
                    self.alles_gut = false;
                }
                if let Some(run_id) = &ergebnis.run_id
                    && ergebnis.gestartet
                {
                    self.kette.push(run_id.clone());
                    self.session = ergebnis.session.clone();
                    self.laeufe_hintergrund_aktualisieren();
                    let offen = befehle::offene_aenderungen_anzahl(&self.daten, run_id);
                    if offen > 0 {
                        self.anzeige.hinweis(&format!(
                            "{offen} open {}: /changes to view, /apply to apply, /discard to discard.",
                            if offen == 1 { "change" } else { "changes" }
                        ));
                    }
                }
                ergebnis.erfolg
            }
        }
    }

    /// Sammelt bei einem leeren `/queue` die Aufträge vor dem ersten Start.
    /// Eine abgebrochene Sammlung hält die gesamte Liste an.
    fn serie(&mut self, liste: &mut Warteliste, eingabe: &mut dyn Eingabe) -> Weiter {
        eingabe.warteliste(liste);
        if liste.anzahl() == 0 && eingabe.interaktiv() {
            self.anzeige
                .hinweis("Enter prompts. An empty line starts the queue.");
            for nummer in 1..=MAX_AUFTRAEGE {
                let Some(text) = eingabe.fragen(&format!("Prompt {nummer}: ")) else {
                    liste.anhalten();
                    eingabe.warteliste(liste);
                    return Weiter::Ja;
                };
                if text.trim().is_empty() {
                    break;
                }
                liste.aufnehmen(fortsetzungen_aufloesen(&text).into());
                eingabe.warteliste(liste);
            }
        }

        Weiter::Ja
    }

    /// Beginnt jeden Folgeauftrag erst nach dem erfolgreichen Ende des Vorgängers.
    fn abarbeiten(
        &mut self,
        liste: &mut Warteliste,
        eingabe: &mut dyn Eingabe,
        einzel: bool,
    ) -> Weiter {
        // Der Signalzähler gilt für die komplette Serie, auch für den
        // Übergang zwischen zwei Läufen.
        while self.nach_unterbrechung() == Weiter::Ja {
            let Some(auftrag) = liste.naechster() else {
                eingabe.warteliste(&Warteliste::default());
                return Weiter::Ja;
            };
            let erster = einzel && liste.begonnen() == 1;
            eingabe.warteliste(liste);
            let position = (!erster).then(|| (liste.begonnen(), liste.anzahl()));
            if let Some((nummer, gesamt)) = position
                && !eingabe.getrennter_bildschirm()
            {
                self.anzeige
                    .hinweis(&format!("Prompt {nummer} of {gesamt}"));
            }
            if !self.auftrag(&auftrag.text, eingabe, &auftrag.bilder, position, liste) {
                break;
            }
        }

        self.serie_anhalten(liste, eingabe);
        self.nach_unterbrechung()
    }

    fn serie_anhalten(&self, liste: &mut Warteliste, eingabe: &mut dyn Eingabe) {
        liste.anhalten();
        eingabe.warteliste(liste);
        if !liste.wartend().is_empty() {
            self.anzeige.hinweis(&format!(
                "Queue paused. Not started: {}.",
                liste.wartend().len()
            ));
        }
    }

    fn befehl(
        &mut self,
        befehl: Slash,
        eingabe: &mut dyn Eingabe,
        liste: &mut Warteliste,
    ) -> Weiter {
        match befehl {
            Slash::Image => {
                if self.eingefuegte_bilder.len() >= befehle::MAX_BILD_ANHAENGE {
                    self.anzeige
                        .fehler("At most 10 image attachments per prompt.");
                } else {
                    match anhang::zwischenablage() {
                        Ok(bild) => {
                            self.eingefuegte_bilder.push(bild);
                            self.anzeige
                                .hinweis("Image attached. Press Enter to send even without text.");
                        }
                        Err(fehler) => self.anzeige.fehler(&fehler),
                    }
                }
            }
            Slash::Queue(_) => return self.serie(liste, eingabe),
            Slash::Help => {
                if eingabe.getrennter_bildschirm() {
                    if let Some(Some(cmd)) =
                        eingabe.auswaehlen("Help — Commands & Shortcuts", hilfe_eintraege())
                        && cmd.starts_with('/')
                        && cmd != "/help"
                    {
                        let hat_arg = slash::BEFEHLE
                            .iter()
                            .any(|(name, arg, _)| *name == cmd && !arg.is_empty());
                        if hat_arg {
                            eingabe.vorbelegen(&format!("{cmd} "));
                        } else if let Analyse::Befehl(ziel) = analysieren(&cmd) {
                            return self.befehl(ziel, eingabe, liste);
                        }
                    }
                } else {
                    self.anzeige.stapel_starten();
                    self.anzeige.zeile(hilfe_text().trim_end());
                    self.anzeige.stapel_beenden();
                }
            }
            Slash::Quit => return Weiter::Ende,
            Slash::New => {
                let warnung = self.offene_warnung_text();
                eingabe.warteliste(&Warteliste::default());
                self.kette.clear();
                self.eingefuegte_bilder.clear();
                self.wochenrest = None;
                self.session = None;
                self.kontingent_cache.borrow_mut().take();
                self.backends_cache.borrow_mut().take();
                self.anzeige.alles_leeren();
                self.anzeige.stapel_starten();
                self.anzeige.hinweis("New conversation.");
                if let Some(w) = warnung {
                    self.anzeige.hinweis(&w);
                }
                self.anzeige.stapel_beenden();
            }
            Slash::Cls => {
                self.anzeige.ansicht_leeren();
                self.transient_status = Some("Screen cleared · conversation preserved".to_owned());
            }
            Slash::Runs(id) => {
                if let Err(fehler) = self.lauf_waehlen(id, eingabe) {
                    self.anzeige.fehler(&fehler);
                    self.alles_gut = false;
                }
                return self.nach_unterbrechung();
            }
            Slash::Status => self.status(),
            Slash::Cost => self.kosten(),
            Slash::Model(wert) => {
                self.modell_befehl(wert, eingabe);
                if eingabe.interaktiv() {
                    eingabe.effort_stufen(self.einst.effort_stufen());
                }
            }
            Slash::Backend(wert) => {
                self.backend_befehl(wert, eingabe);
                if eingabe.interaktiv() {
                    eingabe.effort_stufen(self.einst.effort_stufen());
                }
            }
            Slash::Access(wert) => self.zugriff_befehl(wert),
            Slash::Reasoning(wert) => self.reasoning_befehl(wert),
            Slash::Changes => {
                if let Some(run) = self.letzter_lauf() {
                    self.aenderungen_zeigen(&run);
                }
            }
            Slash::Apply { ja } => self.uebernehmen(ja, eingabe),
            Slash::Discard { ja } => self.verwerfen(ja, eingabe),
            Slash::Mcp(args) => self.mcp_befehl(&args),
            Slash::Skills(args) => self.skills_befehl(&args),
        }
        Weiter::Ja
    }

    fn lauf_waehlen(
        &mut self,
        id: Option<String>,
        eingabe: &mut dyn Eingabe,
    ) -> Result<(), String> {
        let id = if let Some(id) = id {
            RunId::parse(&id).map_err(|_| "Invalid run ID.".to_owned())?
        } else {
            let sichtbar = crate::web::chat_laufziele(&self.daten.wurzel, &self.daten.ledger)?;
            let liste = fortsetzen::laufliste(&self.daten.ledger, &sichtbar)?;
            if liste.is_empty() {
                self.anzeige.hinweis("No saved runs.");
                return Ok(());
            }
            if eingabe.getrennter_bildschirm() {
                let eintraege = liste
                    .iter()
                    .map(|l| bildschirm::OverlayEintrag {
                        id: l.id.to_string(),
                        label: l.prompt.clone(),
                        meta: format!("{} · {} · {}", l.zeit, l.zustand, l.cwd),
                        gruppe: String::new(),
                        aktiv: self.kette.last() == Some(&l.id),
                        bereit: crate::befehle::ist_terminal_zustand(&l.zustand),
                    })
                    .collect();
                match eingabe.auswaehlen("Open saved run", eintraege) {
                    Some(Some(gewaehlt)) => {
                        let parsed =
                            RunId::parse(&gewaehlt).map_err(|_| "Invalid run ID.".to_owned())?;
                        return self.lauf_oeffnen(&parsed, eingabe);
                    }
                    Some(None) => return Ok(()),
                    None => {}
                }
            }
            self.anzeige.stapel_starten();
            for (i, lauf) in liste.iter().enumerate() {
                self.anzeige
                    .zeile(&crate::terminal::terminal_sicher_zeile(&format!(
                        "{:>3}  {}  {}  {}  {}  {}",
                        i + 1,
                        lauf.zeit,
                        lauf.zustand,
                        lauf.id,
                        lauf.cwd,
                        lauf.prompt
                    )));
            }
            self.anzeige.stapel_beenden();
            if !eingabe.interaktiv() {
                self.anzeige.hinweis("Open with /runs <run-id>.");
                return Ok(());
            }
            let Some(antwort) = eingabe.fragen("Number (Enter to cancel): ") else {
                return Ok(());
            };
            if antwort.trim().is_empty() {
                return Ok(());
            }
            let eintrag = antwort
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|nummer| nummer.checked_sub(1))
                .and_then(|index| liste.get(index))
                .ok_or_else(|| "Invalid selection.".to_owned())?;
            eintrag.id.clone()
        };
        self.lauf_oeffnen(&id, eingabe)
    }

    fn lauf_oeffnen(&mut self, id: &RunId, eingabe: &mut dyn Eingabe) -> Result<(), String> {
        let sichtbar = crate::web::chat_laufziele(&self.daten.wurzel, &self.daten.ledger)?;
        let ziel = sichtbar
            .get(id.as_str())
            .ok_or("This run is unknown, deleted, or in the trash.")?;
        let spitze = RunId::parse(ziel).map_err(|_| "Invalid run ID in ledger.")?;
        let zustand = self
            .daten
            .ledger
            .zustand(&spitze)
            .map_err(|f| f.to_string())?;
        if !crate::befehle::ist_terminal_zustand(&zustand.zustand) {
            return Err(format!(
                "Run {spitze} is still running (state {}).",
                zustand.zustand
            ));
        }
        let mut stand = fortsetzen::laden_am_lauf(&self.daten.ledger, &self.daten.wurzel, &spitze)?;
        stand
            .kette
            .retain(|lauf| sichtbar.contains_key(lauf.as_str()));
        let einst = Einstellungen {
            backend: stand.backend,
            modell: stand.modell,
            zugriff: self.zugriff_vorgegeben.clone().unwrap_or(stand.zugriff),
            reasoning: stand.reasoning,
            service_tier: None,
            cwd: stand.cwd,
            mcp: stand.mcp,
            mcp_write: stand.mcp_write,
            skills: stand.skills,
        };
        pruefe_einstellungen(&einst).map_err(|fehler| fehler.to_string())?;
        let verlauf = stand
            .kette
            .iter()
            .map(|id| self.daten.ledger.ereignisse(id))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|fehler| fehler.to_string())?;

        self.offene_warnen();
        self.einst = einst;
        self.kette = stand.kette;
        self.session = stand.session;
        self.wochenrest = stand.wochenrest;
        self.eingefuegte_bilder.clear();
        eingabe.warteliste(&Warteliste::default());
        if eingabe.interaktiv() {
            eingabe.effort_stufen(self.einst.effort_stufen());
        }
        self.anzeige.projekt(&self.einst.cwd);
        self.anzeige.stapel_starten();
        self.anzeige
            .hinweis(&format!("Working directory {}", self.einst.cwd.display()));
        for auftrag in verlauf {
            let mut erste_antwort = true;
            for ereignis in auftrag {
                match ereignis.payload {
                    Payload::TaskSubmitted(auftrag) => {
                        let prompt = kalnor_security::filtern(
                            crate::web::verlaufsauftrag(&auftrag.prompt).eingabe,
                        );
                        self.anzeige.zeile(&format!("You: {prompt}"));
                    }
                    Payload::AssistantText(text) => {
                        self.anzeige
                            .antwort(&kalnor_security::filtern(&text.text), erste_antwort);
                        erste_antwort = false;
                    }
                    _ => {}
                }
            }
        }
        self.anzeige.hinweis(&format!(
            "Conversation opened ({} prompts, last {}).",
            self.kette.len(),
            self.kette.last().unwrap_or(id),
        ));
        self.anzeige.stapel_beenden();
        Ok(())
    }

    /// `/mcp`: Liste mit Einstufung und Auswahl; `/mcp NAMEN|none` setzt die
    /// Server (nur Lesewerkzeuge), `/mcp write NAMEN|none` die Server mit
    /// schreibenden Werkzeugen (Freigabe je Aufruf, inline im Chat).
    fn mcp_befehl(&mut self, args: &[String]) {
        let server = match crate::katalog::Katalog::laden().and_then(|k| k.server().map(|(_, s)| s))
        {
            Ok(server) => server,
            Err(fehler) => {
                self.anzeige
                    .fehler(&format!("/mcp: catalog unreadable: {fehler}"));
                return;
            }
        };
        let namen = |text: &str| -> Vec<String> {
            text.split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let mut neu = (self.einst.mcp.clone(), self.einst.mcp_write.clone());
        match args {
            [] => {
                self.mcp_zeigen(&server);
                return;
            }
            [wort] if wort == "none" => neu = (Vec::new(), Vec::new()),
            [wort, rest @ ..] if wort == "write" && rest.len() == 1 => {
                neu.1 = if rest[0] == "none" {
                    Vec::new()
                } else {
                    namen(&rest[0])
                };
            }
            [liste] => {
                neu.0 = namen(liste);
                // Schreibrechte nur fuer weiterhin gewaehlte Server.
                neu.1.retain(|n| neu.0.contains(n));
            }
            _ => {
                self.anzeige.fehler(
                    "/mcp: allowed values are NAMES, none, write NAMES, and write none (comma-separated)",
                );
                return;
            }
        }
        for name in neu.0.iter().chain(neu.1.iter()) {
            if !server.iter().any(|s| &s.name == name) {
                self.anzeige.fehler(&format!(
                    "/mcp: unknown server {name} (available: {})",
                    server
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                return;
            }
        }
        if let Some(name) = neu.1.iter().find(|n| !neu.0.contains(n)) {
            self.anzeige.fehler(&format!(
                "/mcp: {name} is not selected (run /mcp {name} first)"
            ));
            return;
        }
        // Dieselbe Prüfung wie beim Start des Laufs, damit der Fehler sofort kommt.
        let pruefung = crate::werkzeugsatz::Werkzeugsatz::vorbereiten(
            &crate::werkzeugsatz::Auswahl {
                mcp: neu.0.clone(),
                mcp_schreiben: neu.1.clone(),
                risiko_erlauben: false,
                skills: crate::werkzeugsatz::SkillAuswahl::Keine,
                lauf_hat_netz: false,
                skill_pfade_zeigen: false,
                recherche: false,
                wissen: None,
            },
            self.einst.backend.klasse(),
            PathBuf::new(),
        );
        if let Err(fehler) = pruefung {
            self.anzeige.fehler(&format!("/mcp: {fehler}"));
            return;
        }
        if matches!(self.einst.zugriff.as_str(), "none" | "read") && !neu.1.is_empty() {
            self.anzeige.fehler(&format!(
                "/mcp: writing servers require /access write or exec (currently {}); \
                 read is a write ceiling.",
                self.einst.zugriff
            ));
            return;
        }
        self.einst.mcp = neu.0;
        self.einst.mcp_write = neu.1;
        self.mcp_zeigen(&server);
    }

    fn mcp_zeigen(&self, server: &[crate::katalog::ServerInfo]) {
        if server.is_empty() {
            self.anzeige.zeile("No MCP servers in the registry.");
            return;
        }
        self.anzeige.stapel_starten();
        for s in server {
            let marke = if self.einst.mcp_write.contains(&s.name) {
                "[write]"
            } else if self.einst.mcp.contains(&s.name) {
                "[read]"
            } else {
                "[ ]"
            };
            let e = &s.einstufung;
            let einstufung = if e.unbekannt {
                "unclassified (only with --mcp-allow-risk in run)".to_owned()
            } else {
                format!(
                    "private={} external={} send={}",
                    ja_nein(e.liefert_privates),
                    ja_nein(e.liefert_fremdes),
                    ja_nein(e.kann_senden)
                )
            };
            self.anzeige
                .zeile(&format!("{marke:<10} {:<18} {einstufung}", s.name));
        }
        self.anzeige
            .zeile("Select for upcoming prompts: /mcp NAMES, /mcp write NAMES, /mcp none.");
        self.anzeige.stapel_beenden();
    }

    /// `/skills`: Liste und Auswahl; `/skills all|none|NAMEN` setzt sie.
    fn skills_befehl(&mut self, args: &[String]) {
        let alle = match crate::katalog::KatalogPfade::laden().and_then(|p| p.skills()) {
            Ok(alle) => alle,
            Err(fehler) => {
                self.anzeige
                    .fehler(&format!("/skills: catalog unreadable: {fehler}"));
                return;
            }
        };
        match args {
            [] => {}
            [wert] => {
                let wahl = crate::werkzeugsatz::SkillAuswahl::parsen(Some(wert));
                if let crate::werkzeugsatz::SkillAuswahl::Liste(namen) = &wahl
                    && let Some(name) = namen.iter().find(|n| !alle.iter().any(|s| &s.name == *n))
                {
                    self.anzeige
                        .fehler(&format!("/skills: unknown skill {name}"));
                    return;
                }
                self.einst.skills = Some(wert.clone());
            }
            _ => {
                self.anzeige
                    .fehler("/skills: allowed values are all, none, or NAMES (comma-separated)");
                return;
            }
        }
        let aktiv = match self.einst.skills.as_deref() {
            None if self.einst.backend.ist_provider() => "all (default)".to_owned(),
            None => "none (default for claude and codex)".to_owned(),
            Some(wert) => wert.to_owned(),
        };
        self.anzeige.stapel_starten();
        self.anzeige.zeile(&format!("Skills: {aktiv}"));
        for s in &alle {
            let gewaehlt =
                match crate::werkzeugsatz::SkillAuswahl::parsen(self.einst.skills.as_deref()) {
                    crate::werkzeugsatz::SkillAuswahl::Alle => {
                        self.einst.skills.is_some() || self.einst.backend.ist_provider()
                    }
                    crate::werkzeugsatz::SkillAuswahl::Keine => false,
                    crate::werkzeugsatz::SkillAuswahl::Liste(l) => l.contains(&s.name),
                };
            self.anzeige.zeile(&format!(
                "{} {:<24} {}",
                if gewaehlt { "[x]" } else { "[ ]" },
                s.name,
                s.beschreibung.chars().take(70).collect::<String>()
            ));
        }
        self.anzeige.stapel_beenden();
    }

    fn letzter_lauf(&self) -> Option<RunId> {
        let lauf = self.kette.last().cloned();
        if lauf.is_none() {
            self.anzeige
                .hinweis("No conversation yet; send a prompt first.");
        }
        lauf
    }

    fn offene_warnung_text(&self) -> Option<String> {
        let run = self.kette.last()?;
        let offen = befehle::offene_aenderungen_anzahl(&self.daten, run);
        (offen > 0).then(|| {
            format!(
                "Warning: {offen} open change(s) in the previous workcopy; \
                 a new context will not see them. Run /apply or /discard first \
                 (run {run})."
            )
        })
    }

    fn offene_warnen(&self) {
        if let Some(text) = self.offene_warnung_text() {
            self.anzeige.hinweis(&text);
        }
    }

    // ----- Status und Kosten -------------------------------------------------

    fn status(&self) {
        let einst = &self.einst;
        self.anzeige.stapel_starten();
        self.anzeige
            .zeile(&format!("Backend:      {}", einst.backend.name()));
        self.anzeige.zeile(&format!(
            "Model:        {}",
            einst.modell.as_deref().unwrap_or("Backend default model")
        ));
        self.anzeige
            .zeile(&format!("Access:       {}", einst.zugriff));
        if !einst.effort_stufen().is_empty() {
            self.anzeige.zeile(&format!(
                "Reasoning:    {}",
                einst.reasoning.as_deref().unwrap_or("default")
            ));
        }
        if !einst.mcp.is_empty() {
            self.anzeige.zeile(&format!(
                "MCP:          {}{}",
                einst.mcp.join(", "),
                if einst.mcp_write.is_empty() {
                    String::new()
                } else {
                    format!(" (write: {})", einst.mcp_write.join(", "))
                }
            ));
        }
        if let Some(skills) = &einst.skills {
            self.anzeige.zeile(&format!("Skills:       {skills}"));
        }
        self.anzeige
            .zeile(&format!("Directory:    {}", einst.cwd.display()));
        self.anzeige.zeile(&format!(
            "Conversation: {}",
            match self.kette.last() {
                Some(run) => format!("{} prompts, last {run}", self.kette.len()),
                None => "none yet".to_owned(),
            }
        ));
        self.anzeige
            .zeile(&format!("Quota:        {}", self.kontingent_text_live()));
        self.anzeige.stapel_beenden();
    }

    /// Liefert für die Statusleiste nur gecachte Kontingente — niemals blockierendes Netz-I/O vor dem Prompt.
    fn kontingent_text(&self) -> String {
        if let Some((backend, ts, text)) = self.kontingent_cache.borrow().as_ref()
            && *backend == self.einst.backend
            && ts.elapsed() < Duration::from_secs(30)
        {
            return text.clone();
        }
        String::new()
    }

    /// Lädt Kontingente live bei explizitem `/status` und aktualisiert den Cache.
    fn kontingent_text_live(&self) -> String {
        if let Some((backend, ts, text)) = self.kontingent_cache.borrow().as_ref()
            && *backend == self.einst.backend
            && ts.elapsed() < Duration::from_secs(30)
        {
            return text.clone();
        }
        let text = self.kontingent_laden();
        *self.kontingent_cache.borrow_mut() =
            Some((self.einst.backend, Instant::now(), text.clone()));
        text
    }

    fn kontingent_laden(&self) -> String {
        let snapshot =
            match crate::kontingente::Kontingente::neu(self.daten.wurzel.clone()).laden(false) {
                Ok(snapshot) => snapshot,
                Err(fehler) => return format!("unavailable ({fehler})"),
            };
        let name = self.einst.backend.name();
        let Some(eintrag) = snapshot
            .backends
            .iter()
            .find(|eintrag| Backend::name_normalisiert(&eintrag.backend) == name)
        else {
            return "no info for this backend".to_owned();
        };
        let status = match eintrag.status.as_str() {
            "ok" => "available",
            "low" => "low",
            "empty" => "empty",
            "exhausted" => "exhausted",
            _ => "unknown",
        };
        let werte = befehle::kontingent_werte_text(&eintrag.values, befehle::jetzt_unix());
        match &eintrag.error {
            Some(fehler) => format!("{status} | {werte} | {fehler}"),
            None => format!("{status} | {werte}"),
        }
    }

    fn zeilen_fuer(&self, ids: &[RunId], zeitraum: Berichtszeitraum) -> Vec<ModellBericht> {
        let Some(preise) = &self.preise else {
            return Vec::new();
        };
        let mut eingabe = Vec::new();
        for id in ids {
            let Ok(ereignisse) = self.daten.ledger.ereignisse(id) else {
                continue;
            };
            if ereignisse.is_empty() {
                continue;
            }
            let projektion = projiziere(
                &ereignisse,
                Quelle::Live,
                billing_modus(&ereignisse),
                preise,
                &BillingEingaben::default(),
            );
            eingabe.push((ereignisse, projektion));
        }
        bericht_je_backend_modell(&eingabe, zeitraum, OffsetDateTime::now_utc())
    }

    fn kosten(&self) {
        if self.preise.is_none() {
            self.anzeige
                .fehler("Price table unavailable; no cost info.");
            return;
        }
        let zeile = |titel: &str, zeilen: &[ModellBericht]| {
            let summe = summiere(zeilen);
            format!(
                "{titel}: new {} | cache {} | cost {} (computed)",
                summe_de(summe.tokens.neu()),
                summe_de(summe.tokens.cache_read),
                usd_de(summe.kosten.computed)
            )
        };
        let unterhaltung = self.zeilen_fuer(&self.kette, Berichtszeitraum::Gesamt);
        self.anzeige.zeile(&zeile(
            &format!("This conversation ({} prompts)", self.kette.len()),
            &unterhaltung,
        ));
        let alle = self.daten.ledger.lauf_ids().unwrap_or_default();
        let heute = self.zeilen_fuer(&alle, Berichtszeitraum::Heute);
        self.anzeige.zeile(&zeile("Today (all runs, UTC)", &heute));
        if unterhaltung
            .iter()
            .chain(&heute)
            .any(|z| matches!(z.backend.as_str(), "claude" | "codex"))
        {
            self.anzeige.hinweis(
                "Note: For subscription backends (claude, codex), the amount is an API equivalent; \
                 subscriptions cost nothing per token.",
            );
        }
    }

    // ----- Backend, Modell, Zugriff, Reasoning -------------------------------

    fn backends_laden(&self) -> Option<Vec<Value>> {
        if let Some((ts, liste)) = self.backends_cache.borrow().as_ref()
            && ts.elapsed() < Duration::from_secs(15)
        {
            return Some(liste.clone());
        }
        if let Some(speicher) = &self.vorschlaege
            && let Some(liste) = speicher.backends_json_frisch(Duration::from_secs(30))
        {
            *self.backends_cache.borrow_mut() = Some((Instant::now(), liste.clone()));
            return Some(liste);
        }
        let Some(preise) = &self.preise else {
            self.anzeige
                .fehler("Price table unavailable; model list unavailable.");
            return None;
        };
        match crate::web::backend_liste_sync(preise, None) {
            Ok(liste) => {
                *self.backends_cache.borrow_mut() = Some((Instant::now(), liste.clone()));
                if let Some(speicher) = &self.vorschlaege {
                    let (b, m) = eingabe::vorschlag::eintraege_aus_backends(
                        &liste,
                        self.einst.backend,
                        self.einst.modell.as_deref(),
                    );
                    speicher.aendern(|d| {
                        d.backends = b;
                        d.modelle = m;
                        d.backends_json = Some((Instant::now(), liste.clone()));
                    });
                }
                Some(liste)
            }
            Err(fehler) => {
                self.anzeige
                    .fehler(&format!("Model list unavailable: {fehler}"));
                None
            }
        }
    }

    fn vorschlaege_starten(&self) -> eingabe::VorschlagSpeicher {
        use eingabe::vorschlag::{VorschlagDaten, VorschlagEintrag, dateien_scannen};
        let mut daten = VorschlagDaten {
            aktuell_backend: self.einst.backend,
            aktuell_modell: self.einst.modell.clone(),
            aktuell_zugriff: self.einst.zugriff.clone(),
            aktuell_reasoning: self.einst.reasoning.clone(),
            effort_stufen: self.einst.effort_stufen(),
            ..VorschlagDaten::default()
        };
        if let Some(preise) = &self.preise {
            let schnell = crate::web::backend_liste_schnell(preise);
            let (b, m) = eingabe::vorschlag::eintraege_aus_backends(
                &schnell,
                self.einst.backend,
                self.einst.modell.as_deref(),
            );
            daten.backends = b;
            daten.modelle = m;
        }
        if let Ok((_, server)) = crate::katalog::Katalog::laden().and_then(|k| k.server()) {
            daten.mcp_server = server
                .into_iter()
                .map(|s| VorschlagEintrag {
                    einfuegen: s.name.clone(),
                    label: s.name,
                    meta: if s.einstufung.unbekannt {
                        "unclassified".to_owned()
                    } else {
                        "MCP server".to_owned()
                    },
                    aktiv: false,
                    bereit: true,
                    weiter: false,
                    direkt_senden: true,
                })
                .collect();
        }
        if let Ok(skills) = crate::katalog::KatalogPfade::laden().and_then(|p| p.skills()) {
            daten.skills = skills
                .into_iter()
                .map(|s| VorschlagEintrag {
                    einfuegen: s.name.clone(),
                    label: s.name,
                    meta: s.beschreibung.chars().take(48).collect(),
                    aktiv: false,
                    bereit: true,
                    weiter: false,
                    direkt_senden: true,
                })
                .collect();
        }
        daten.dateien = dateien_scannen(&self.einst.cwd, 2, 300);
        eingabe::VorschlagSpeicher::neu(daten)
    }

    fn vorschlaege_aktualisieren(&self) {
        let Some(speicher) = &self.vorschlaege else {
            return;
        };
        let eff = self.einst.effort_stufen();
        let backend = self.einst.backend;
        let zugriff = &self.einst.zugriff;
        let reasoning = &self.einst.reasoning;
        let modell = self.einst.modell.as_deref();
        let mcp = &self.einst.mcp;
        let skills = self.einst.skills.as_deref();
        let snap = speicher.snapshot();
        let unveraendert = snap.aktuell_backend == backend
            && snap.aktuell_modell.as_deref() == modell
            && snap.aktuell_zugriff == *zugriff
            && snap.aktuell_reasoning == *reasoning
            && snap.effort_stufen == eff
            && snap
                .mcp_server
                .iter()
                .all(|s| s.aktiv == mcp.contains(&s.label))
            && snap.skills.iter().all(|s| {
                s.aktiv == skills.is_some_and(|w| w == "all" || w.split(',').any(|x| x == s.label))
            });
        if unveraendert {
            return;
        }
        speicher.aendern(|d| {
            d.aktuell_backend = backend;
            d.aktuell_modell = modell.map(str::to_owned);
            d.aktuell_zugriff.clone_from(zugriff);
            d.aktuell_reasoning.clone_from(reasoning);
            d.effort_stufen = eff;
            if let Some((_, ref liste)) = d.backends_json {
                let (b, m) = eingabe::vorschlag::eintraege_aus_backends(liste, backend, modell);
                d.backends = b;
                d.modelle = m;
            } else {
                for b in &mut d.backends {
                    b.aktiv = b.label == backend.name();
                }
                if let Some(id) = modell {
                    let prefix = format!("{} ·", backend.name());
                    for m in &mut d.modelle {
                        m.aktiv = m.label == id
                            && (m.meta == backend.name() || m.meta.starts_with(&prefix));
                    }
                }
            }
            for s in &mut d.mcp_server {
                s.aktiv = mcp.contains(&s.label);
            }
            for s in &mut d.skills {
                s.aktiv = skills.is_some_and(|w| w == "all" || w.split(',').any(|x| x == s.label));
            }
        });
    }

    fn hintergrund_vorwaermen(&self, speicher: Arc<eingabe::VorschlagSpeicher>) {
        let preise = self.preise.clone();
        let cwd = self.einst.cwd.clone();
        let wurzel = self.daten.wurzel.clone();
        let _ = thread::Builder::new()
            .name("kalnor-cli-prewarm".to_owned())
            .spawn(move || {
                if let Some(preise) = preise
                    && let Ok(liste) = crate::web::backend_liste_sync(&preise, None)
                {
                    speicher.aendern(|d| {
                        let (b, m) = eingabe::vorschlag::eintraege_aus_backends(
                            &liste,
                            d.aktuell_backend,
                            d.aktuell_modell.as_deref(),
                        );
                        d.backends = b;
                        d.modelle = m;
                        d.backends_json = Some((Instant::now(), liste));
                    });
                }
                let dateien = eingabe::vorschlag::dateien_scannen(&cwd, 5, 1500);
                speicher.aendern(|d| {
                    d.dateien = dateien;
                });
                let laeufe = laeufe_fuer_vorschlaege(&wurzel);
                speicher.aendern(|d| {
                    d.laeufe = laeufe;
                });
            });
    }

    fn laeufe_hintergrund_aktualisieren(&self) {
        let Some(speicher) = self.vorschlaege.clone() else {
            return;
        };
        let wurzel = self.daten.wurzel.clone();
        let _ = thread::Builder::new()
            .name("kalnor-cli-runs".to_owned())
            .spawn(move || {
                let laeufe = laeufe_fuer_vorschlaege(&wurzel);
                speicher.aendern(|d| {
                    d.laeufe = laeufe;
                });
            });
    }
}

fn hilfe_eintraege() -> Vec<bildschirm::OverlayEintrag> {
    let mut out = Vec::new();
    for &(name, arg, desc) in slash::BEFEHLE {
        let meta = if arg.is_empty() {
            desc.to_owned()
        } else {
            format!("{arg}  {desc}")
        };
        out.push(bildschirm::OverlayEintrag {
            id: name.to_owned(),
            label: name.to_owned(),
            meta,
            gruppe: "Commands".to_owned(),
            aktiv: false,
            bereit: true,
        });
    }
    for &(taste, desc) in slash::TASTEN_HILFE {
        out.push(bildschirm::OverlayEintrag {
            id: String::new(),
            label: taste.to_owned(),
            meta: desc.to_owned(),
            gruppe: "Shortcuts".to_owned(),
            aktiv: false,
            bereit: true,
        });
    }
    for &(syntax, desc) in slash::SYNTAX_HILFE {
        out.push(bildschirm::OverlayEintrag {
            id: String::new(),
            label: syntax.to_owned(),
            meta: desc.to_owned(),
            gruppe: "Attachments & syntax".to_owned(),
            aktiv: false,
            bereit: true,
        });
    }
    out
}

fn laeufe_fuer_vorschlaege(wurzel: &std::path::Path) -> Vec<eingabe::vorschlag::VorschlagEintrag> {
    let Ok(ledger) = kalnor_ledger::SqliteLedger::oeffnen_nur_lesen(wurzel.join("ledger.sqlite"))
    else {
        return Vec::new();
    };
    let Ok(sichtbar) = crate::web::chat_laufziele(wurzel, &ledger) else {
        return Vec::new();
    };
    let Ok(liste) = fortsetzen::laufliste(&ledger, &sichtbar) else {
        return Vec::new();
    };
    liste
        .into_iter()
        .take(30)
        .map(|l| eingabe::vorschlag::VorschlagEintrag {
            einfuegen: l.id.to_string(),
            label: l.id.to_string(),
            meta: format!(
                "{} · {}",
                l.zeit,
                l.prompt.chars().take(40).collect::<String>()
            ),
            aktiv: false,
            bereit: crate::befehle::ist_terminal_zustand(&l.zustand),
            weiter: false,
            direkt_senden: true,
        })
        .collect()
}

impl Sitzung {
    /// Wechselt Backend und Modell; ein anderer Kontext verwirft die Sitzung.
    fn wechseln(&mut self, backend: Backend, modell: Option<String>) {
        let anders = backend != self.einst.backend || modell != self.einst.modell;
        if anders && self.session.is_some() {
            self.offene_warnen();
            self.session = None;
            self.anzeige.hinweis(
                "New context: previous history is not carried over; \
                 the conversation stays linked via parent_run_id.",
            );
        }
        if anders {
            self.kontingent_cache.borrow_mut().take();
        }
        self.einst.backend = backend;
        self.einst.modell = modell;
        if !zugriff_erlaubt(backend, &self.einst.zugriff) {
            self.anzeige.hinweis(&format!(
                "Access {} is not available for {}; reset to read.",
                self.einst.zugriff,
                backend.name()
            ));
            self.einst.zugriff = "read".to_owned();
        }
        if self
            .einst
            .reasoning
            .as_deref()
            .is_some_and(|stufe| self.einst.effort_pruefen(stufe).is_err())
        {
            self.einst.reasoning = None;
            self.anzeige
                .hinweis("Reasoning level does not apply to the selected model.");
        }
        if self
            .einst
            .service_tier
            .as_deref()
            .is_some_and(|tier| pruefe_service_tier(self.einst.backend, tier).is_err())
        {
            self.einst.service_tier = None;
            self.anzeige
                .hinweis("Speed tier (service_tier) cleared for the selected backend.");
        }
        self.anzeige.hinweis(&format!(
            "Backend {} | Model {}",
            self.einst.backend.name(),
            self.einst.modell.as_deref().unwrap_or("default")
        ));
    }

    fn modell_eintraege(&self, liste: &[Value]) -> Vec<bildschirm::OverlayEintrag> {
        let mut eintraege = Vec::new();
        for eintrag in liste {
            let name = eintrag["backend"].as_str().unwrap_or("?");
            let Ok(backend) = Backend::parsen(Some(name)) else {
                continue;
            };
            let anbieter = eintrag["provider"].as_str().unwrap_or("");
            let startbar = eintrag["startable"].as_bool().unwrap_or(false);
            let grund = eintrag["reason"].as_str().unwrap_or("");
            let standard = eintrag["default_model"].as_str();
            for modell in eintrag["models"].as_array().into_iter().flatten() {
                let Some(id) = modell["id"].as_str() else {
                    continue;
                };
                let gruppe = match modell["server"].as_str() {
                    Some(server) => format!("{name} / {server}"),
                    None if startbar => format!("{name} ({anbieter})"),
                    None => format!("{name} ({anbieter}) — not ready: {grund}"),
                };
                let aktiv = backend == self.einst.backend
                    && match &self.einst.modell {
                        Some(gewaehlt) => gewaehlt == id,
                        None => Some(id) == standard,
                    };
                let mut meta = Vec::new();
                if modell["loaded"].as_bool() == Some(true) {
                    meta.push("loaded".to_owned());
                }
                if let Some(kontext) = modell["context"].as_u64() {
                    meta.push(format!("ctx {kontext}"));
                }
                if Some(id) == standard {
                    meta.push("default".to_owned());
                }
                if !startbar && !grund.is_empty() {
                    meta.push(grund.to_owned());
                }
                eintraege.push(bildschirm::OverlayEintrag {
                    id: format!("{name}\t{id}"),
                    label: id.to_owned(),
                    meta: meta.join(" · "),
                    gruppe,
                    aktiv,
                    bereit: startbar,
                });
            }
        }
        eintraege
    }

    fn modell_befehl(&mut self, wert: Option<String>, eingabe: &mut dyn Eingabe) {
        let Some(liste) = self.backends_laden() else {
            return;
        };
        if let Some(id) = wert {
            if id.starts_with('-') {
                self.anzeige.fehler("Model must not start with '-'.");
                return;
            }
            let aktuell = self.einst.backend.name();
            let treffer = backend_fuer_modell(&liste, &id, aktuell);
            let backend = treffer.unwrap_or(self.einst.backend);
            if treffer.is_none() {
                self.anzeige.hinweis(&format!(
                    "`{id}` is not in the list for {aktuell}; trying anyway."
                ));
            }
            self.wechseln(backend, Some(id));
            return;
        }
        if eingabe.getrennter_bildschirm() {
            let eintraege = self.modell_eintraege(&liste);
            match eingabe.auswaehlen("Select model", eintraege) {
                Some(Some(token)) => {
                    if let Some((bname, mid)) = token.split_once('\t')
                        && let Ok(backend) = Backend::parsen(Some(bname))
                    {
                        self.wechseln(backend, Some(mid.to_owned()));
                    }
                    return;
                }
                Some(None) => return,
                None => {}
            }
        }
        let auswahl = self.modelle_zeigen(&liste);
        if !self.interaktiv {
            self.anzeige
                .hinweis("Selection requires a terminal; otherwise use /model <id>.");
            return;
        }
        let Some(antwort) = eingabe.fragen("Number (Enter to cancel): ") else {
            return;
        };
        match antwort.trim().parse::<usize>() {
            Ok(nummer) if (1..=auswahl.len()).contains(&nummer) => {
                let (backend, id) = auswahl[nummer - 1].clone();
                self.wechseln(backend, Some(id));
            }
            _ if antwort.trim().is_empty() => {}
            _ => self.anzeige.fehler("Invalid selection."),
        }
    }

    /// Druckt die Modelle aller Backends; liefert die nummerierbaren Eintraege.
    fn modelle_zeigen(&self, liste: &[Value]) -> Vec<(Backend, String)> {
        let mut auswahl: Vec<(Backend, String)> = Vec::new();
        self.anzeige.stapel_starten();
        for eintrag in liste {
            let name = eintrag["backend"].as_str().unwrap_or("?");
            let Ok(backend) = Backend::parsen(Some(name)) else {
                continue;
            };
            let anbieter = eintrag["provider"].as_str().unwrap_or("");
            let startbar = eintrag["startable"].as_bool().unwrap_or(false);
            let grund = eintrag["reason"].as_str().unwrap_or("");
            let kopf = if startbar {
                format!("{name}  ({anbieter})")
            } else {
                format!("{name}  ({anbieter}) - not ready: {grund}")
            };
            self.anzeige.zeile(&kopf);
            let standard = eintrag["default_model"].as_str();
            let mut letzter_server: Option<String> = None;
            for modell in eintrag["models"].as_array().into_iter().flatten() {
                let Some(id) = modell["id"].as_str() else {
                    continue;
                };
                if let Some(server) = modell["server"].as_str()
                    && letzter_server.as_deref() != Some(server)
                {
                    self.anzeige.zeile(&format!(
                        "  Server {server} ({})",
                        modell["server_kind"].as_str().unwrap_or("?")
                    ));
                    letzter_server = Some(server.to_owned());
                }
                let aktiv = backend == self.einst.backend
                    && match &self.einst.modell {
                        Some(gewaehlt) => gewaehlt == id,
                        None => Some(id) == standard,
                    };
                let mut zusatz = String::new();
                if modell["loaded"].as_bool() == Some(true) {
                    zusatz.push_str(" [loaded]");
                }
                if let Some(kontext) = modell["context"].as_u64() {
                    zusatz.push_str(&format!(" ctx {kontext}"));
                }
                if Some(id) == standard {
                    zusatz.push_str(" [default]");
                }
                if startbar {
                    auswahl.push((backend, id.to_owned()));
                    self.anzeige.zeile(&format!(
                        " {}{:>3}) {id}{zusatz}",
                        if aktiv { "*" } else { " " },
                        auswahl.len()
                    ));
                } else {
                    self.anzeige.zeile(&format!("      - {id}{zusatz}"));
                }
            }
        }
        self.anzeige.stapel_beenden();
        auswahl
    }

    fn backend_befehl(&mut self, wert: Option<String>, eingabe: &mut dyn Eingabe) {
        let Some(liste) = self.backends_laden() else {
            return;
        };
        let gewaehlt = match wert {
            Some(name) => Backend::parsen(Some(&name)).ok(),
            None if eingabe.getrennter_bildschirm() => {
                let eintraege = liste
                    .iter()
                    .map(|e| {
                        let name = e["backend"].as_str().unwrap_or("?");
                        let startbar = e["startable"].as_bool().unwrap_or(false);
                        let meta = if startbar {
                            e["provider"].as_str().unwrap_or("").to_owned()
                        } else {
                            format!(
                                "{} — not ready: {}",
                                e["provider"].as_str().unwrap_or(""),
                                e["reason"].as_str().unwrap_or("unknown")
                            )
                        };
                        bildschirm::OverlayEintrag {
                            id: name.to_owned(),
                            label: name.to_owned(),
                            meta,
                            gruppe: String::new(),
                            aktiv: name == self.einst.backend.name(),
                            bereit: startbar,
                        }
                    })
                    .collect();
                match eingabe.auswaehlen("Select backend", eintraege) {
                    Some(Some(name)) => Backend::parsen(Some(&name)).ok(),
                    Some(None) => return,
                    None => None,
                }
            }
            None => {
                let mut nummer = 0;
                self.anzeige.stapel_starten();
                for eintrag in &liste {
                    let startbar = eintrag["startable"].as_bool().unwrap_or(false);
                    let name = eintrag["backend"].as_str().unwrap_or("?");
                    nummer += 1;
                    let aktiv = name == self.einst.backend.name();
                    self.anzeige.zeile(&format!(
                        " {}{nummer:>2}) {name:<9} {}{}",
                        if aktiv { "*" } else { " " },
                        eintrag["provider"].as_str().unwrap_or(""),
                        if startbar {
                            String::new()
                        } else {
                            format!(" - not ready: {}", eintrag["reason"].as_str().unwrap_or(""))
                        }
                    ));
                }
                self.anzeige.stapel_beenden();
                if !self.interaktiv {
                    self.anzeige
                        .hinweis("Selection requires a terminal; otherwise use /backend <name>.");
                    return;
                }
                let Some(antwort) = eingabe.fragen("Number (Enter to cancel): ") else {
                    return;
                };
                match antwort.trim().parse::<usize>() {
                    Ok(n) if (1..=liste.len()).contains(&n) => liste[n - 1]["backend"]
                        .as_str()
                        .and_then(|name| Backend::parsen(Some(name)).ok()),
                    _ => {
                        if !antwort.trim().is_empty() {
                            self.anzeige.fehler("Invalid selection.");
                        }
                        return;
                    }
                }
            }
        };
        let Some(backend) = gewaehlt else {
            self.anzeige.fehler("Unknown backend.");
            return;
        };
        let eintrag = liste
            .iter()
            .find(|eintrag| eintrag["backend"].as_str() == Some(backend.name()));
        if let Some(eintrag) = eintrag
            && eintrag["startable"].as_bool() == Some(false)
        {
            self.anzeige.fehler(&format!(
                "{} is not ready: {}",
                backend.name(),
                eintrag["reason"].as_str().unwrap_or("unknown")
            ));
            return;
        }
        if backend == self.einst.backend {
            self.anzeige.hinweis("Backend unchanged.");
            return;
        }
        self.wechseln(backend, None);
    }

    fn zugriff_befehl(&mut self, wert: Option<String>) {
        let Some(stufe) = wert else {
            self.anzeige.zeile(&format!(
                "Access: {} ({})",
                self.einst.zugriff,
                self.einst.backend.name()
            ));
            self.anzeige
                .zeile(crate::zugriff::tabelle_text(self.einst.backend).trim_end());
            return;
        };
        if !zugriff_erlaubt(self.einst.backend, &stufe) {
            let grund = crate::zugriff::Stufe::parsen(&stufe)
                .and_then(|s| crate::zugriff::gesperrt_grund(self.einst.backend, s))
                .map_or_else(String::new, |grund| format!(": {grund}"));
            self.anzeige.fehler(&format!(
                "Access {stufe} is not available for {}{grund}.",
                self.einst.backend.name()
            ));
            return;
        }
        if matches!(stufe.as_str(), "none" | "read") && !self.einst.mcp_write.is_empty() {
            self.anzeige.fehler(&format!(
                "Access {stufe} is not allowed while writing MCP servers are selected ({}); \
                 read is a write ceiling. Change /mcp first.",
                self.einst.mcp_write.join(", ")
            ));
            return;
        }
        self.zugriff_vorgegeben = Some(stufe.clone());
        self.einst.zugriff = stufe;
        self.anzeige
            .hinweis(&format!("Access: {}", self.einst.zugriff));
    }

    fn reasoning_befehl(&mut self, wert: Option<String>) {
        let Some(stufe) = wert else {
            let stufen = self.einst.effort_stufen();
            if stufen.is_empty() {
                self.anzeige
                    .zeile("Reasoning effort is not configurable for the selected model.");
            } else {
                self.anzeige.zeile(&format!(
                    "Reasoning: {} (available: {}, off)",
                    self.einst.reasoning.as_deref().unwrap_or("default"),
                    stufen.join(", ")
                ));
            }
            return;
        };
        if stufe == "off" {
            self.einst.reasoning = None;
            self.anzeige.hinweis("Reasoning: default");
            return;
        }
        match self.einst.effort_pruefen(&stufe) {
            Ok(()) => {
                self.anzeige.hinweis(&format!("Reasoning: {stufe}"));
                self.einst.reasoning = Some(stufe);
            }
            Err(fehler) => self.anzeige.fehler(&fehler.to_string()),
        }
    }

    // ----- Arbeitskopie ------------------------------------------------------

    fn code_melden(&self, ergebnis: Result<i32, Fehler>) -> i32 {
        match ergebnis {
            Ok(code) => code,
            Err(fehler) => {
                self.anzeige.fehler(&fehler.to_string());
                1
            }
        }
    }

    fn aenderungen_zeigen(&self, run: &RunId) -> i32 {
        self.code_melden(self.anzeige.arbeitskopie(run, &["changes"]))
    }

    fn bestaetigen(&self, eingabe: &mut dyn Eingabe, frage: &str, ohne_rueckfrage: bool) -> bool {
        if ohne_rueckfrage {
            return true;
        }
        if !self.interaktiv {
            self.anzeige
                .fehler("Cannot prompt without a terminal; confirm with `yes`.");
            return false;
        }
        eingabe
            .freigabe(&format!("{frage} [y/N] "))
            .is_some_and(|antwort| ja(&antwort))
    }

    fn uebernehmen(&mut self, ja_gesagt: bool, eingabe: &mut dyn Eingabe) {
        let Some(run) = self.letzter_lauf() else {
            return;
        };
        if self.aenderungen_zeigen(&run) != 0 {
            return;
        }
        if !self.bestaetigen(eingabe, "Apply to working directory?", ja_gesagt) {
            self.anzeige.hinweis("Not applied.");
            return;
        }
        let code = self.code_melden(self.anzeige.arbeitskopie(&run, &["apply"]));
        if code == 4 && self.interaktiv && self.bestaetigen(eingabe, "Overwrite conflicts?", false)
        {
            self.code_melden(
                self.anzeige
                    .arbeitskopie(&run, &["apply", "--force-conflicts"]),
            );
        }
    }

    fn verwerfen(&mut self, ja_gesagt: bool, eingabe: &mut dyn Eingabe) {
        let Some(run) = self.letzter_lauf() else {
            return;
        };
        if self.aenderungen_zeigen(&run) != 0 {
            return;
        }
        if !self.bestaetigen(eingabe, "Discard changes?", ja_gesagt) {
            self.anzeige.hinweis("Not discarded.");
            return;
        }
        self.code_melden(self.anzeige.arbeitskopie(&run, &["discard"]));
    }
}

/// Backend, zu dessen Modellliste `id` gehoert; das aktuelle Backend gewinnt.
fn backend_fuer_modell(liste: &[Value], id: &str, aktuell: &str) -> Option<Backend> {
    let enthaelt = |eintrag: &Value| {
        eintrag["models"]
            .as_array()
            .is_some_and(|modelle| modelle.iter().any(|m| m["id"].as_str() == Some(id)))
    };
    let treffer = liste
        .iter()
        .find(|eintrag| eintrag["backend"].as_str() == Some(aktuell) && enthaelt(eintrag))
        .or_else(|| liste.iter().find(|eintrag| enthaelt(eintrag)))?;
    Backend::parsen(treffer["backend"].as_str()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn freigabe_prompt_enthaelt_keine_steuerzeichen() {
        struct Merker(Option<String>);
        impl Eingabe for Merker {
            fn lesen(&mut self, _prompt: &str) -> Lesen {
                Lesen::Ende
            }
            fn fragen(&mut self, frage: &str) -> Option<String> {
                self.0 = Some(frage.to_owned());
                Some("j".to_owned())
            }
            fn merken(&mut self, _zeile: &str) {}
            fn interaktiv(&self) -> bool {
                true
            }
        }
        let mut eingabe = Merker(None);
        let antwort = TerminalFrager(&mut eingabe).fragen(&FreigabeAnfrage {
            run_id: String::new(),
            approval_id: String::new(),
            werkzeug: "srv.tool".to_owned(),
            ziel: "\x1b[2J\x1b[H\x1b]52;c;QQ==\x07rm\nJa".to_owned(),
        });
        assert!(matches!(antwort, FreigabeAntwort::Erlauben));
        assert_eq!(
            eingabe.0.as_deref(),
            Some("Approval: allow \"srv.tool\" rm\\nJa? [y/N] ")
        );
    }

    #[test]
    fn modell_gehoert_zum_passenden_backend() {
        let liste = vec![
            json!({"backend": "claude", "models": [{"id": "claude-haiku-5-5"}]}),
            json!({"backend": "local", "models": [{"id": "ollama:qwen3:8b"}]}),
        ];
        assert_eq!(
            backend_fuer_modell(&liste, "ollama:qwen3:8b", "claude"),
            Some(Backend::Lokal)
        );
        assert_eq!(
            backend_fuer_modell(&liste, "claude-haiku-5-5", "claude"),
            Some(Backend::Claude)
        );
        assert_eq!(backend_fuer_modell(&liste, "unbekannt", "claude"), None);
    }

    #[test]
    fn einstellungen_werden_geprueft() {
        let basis = Einstellungen {
            backend: Backend::Claude,
            modell: None,
            zugriff: "read".to_owned(),
            reasoning: None,
            service_tier: None,
            cwd: PathBuf::from("/tmp"),
            mcp: Vec::new(),
            mcp_write: Vec::new(),
            skills: None,
        };
        assert!(pruefe_einstellungen(&basis).is_ok());
        let mut e = basis.clone();
        e.zugriff = "exec".to_owned();
        assert!(pruefe_einstellungen(&e).is_ok());
        e.zugriff = "none".to_owned();
        assert!(pruefe_einstellungen(&e).is_ok());
        e.zugriff = "bogus".to_owned();
        assert!(pruefe_einstellungen(&e).is_err());
        let mut e = basis.clone();
        e.reasoning = Some("low".to_owned());
        assert!(pruefe_einstellungen(&e).is_ok());
        e.backend = Backend::Codex;
        e.reasoning = Some("max".to_owned());
        assert!(pruefe_einstellungen(&e).is_err());
    }

    #[test]
    fn service_tier_pruefung_erlaubt_nur_gueltige_kombinationen() {
        assert!(pruefe_service_tier(Backend::Claude, "fast").is_ok());
        assert!(pruefe_service_tier(Backend::Codex, "fast").is_ok());
        assert!(pruefe_service_tier(Backend::Codex, "flex").is_ok());
        assert!(pruefe_service_tier(Backend::Claude, "flex").is_err());
        assert!(pruefe_service_tier(Backend::Agy, "fast").is_err());
    }

    #[test]
    fn ja_erkennt_bestaetigungen() {
        assert!(ja("j") && ja(" Yes ") && ja("JA"));
        assert!(!ja("") && !ja("n") && !ja("vielleicht"));
    }
}
