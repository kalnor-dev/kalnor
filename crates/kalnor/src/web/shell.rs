//! Terminal in der App: eine interaktive Shell fuer den Nutzer selbst (Codeausfuehrung als der
//! Nutzer, keine Sandbox). Standardmaessig aus; der Schalter steht serverseitig in
//! `web.v1.json` (`terminal_enabled`) und wird bei jeder Verbindung und jede Sekunde in laufenden
//! Verbindungen neu gelesen. Die Verbindung ist ein WebSocket (`GET /api/terminal`) und braucht
//! Host, Sitzungscookie (beides in der Middleware `schutz`) und den exakten Origin.
//!
//! PTY ohne `unsafe`: `rustix::pty` (openpt, grantpt, unlockpt, ptsname) plus `setsid -c` als
//! Startprogramm; das macht den Slave zum Steuerterminal der neuen Sitzung. Die Prozessgruppe
//! ist damit die Sitzung der Shell; `hilfsprozess::Gruppe` beendet sie (HUP-artig TERM, dann
//! KILL, plus Marke gegen ausgetretene Nachkommen).
//!
//! Protokoll: Binaerrahmen client->server sind Eingabe, server->client sind Ausgabe der Shell;
//! Textrahmen client->server sind JSON `{"resize":[spalten,zeilen]}`. Der Inhalt wird nie
//! protokolliert; das Audit haelt nur Oeffnen, Schliessen und Ordner fest.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::unix::AsyncFd;

use super::{
    AppState, MELDUNG_ABGELEHNT, allgemein, audit_abgewiesen, audit_json, json_fehler,
    kuerzen_zeichen, sitzung_aus_cookie,
};
use crate::hilfsprozess::Gruppe;
use crate::konfig;
use kalnor_ledger::EventStore as _;

/// Hoechstzahl gleichzeitiger Terminals.
const MAX_TERMINALS: usize = 4;
/// Groesste Eingabe-Nachricht des Clients (ein Einfuegen darf mehrere Nachrichten sein).
const MAX_NACHRICHT: usize = 64 * 1024;
/// Aufgestaute, noch nicht in die Shell geschriebene Eingabe; darueber endet die Verbindung.
const MAX_EINGABE_STAU: usize = 1024 * 1024;
/// Groesse eines Lesestuecks der Shell-Ausgabe.
const LESESTUECK: usize = 16 * 1024;
/// Pause nach jedem gesendeten Ausgabestueck: begrenzt die Rate auf rund 250 Stueck je Sekunde
/// und fasst Schnellfeuer-Ausgabe zu groesseren Stuecken zusammen.
const DROSSEL: Duration = Duration::from_millis(4);
/// Nachlauf, in dem nach dem Ende der Shell noch Ausgabe gelesen wird.
const NACHLAUF: Duration = Duration::from_millis(300);
const TAKT: Duration = Duration::from_secs(1);
const MAX_SPALTEN: u16 = 500;
const MAX_ZEILEN: u16 = 300;
/// Meldung bei ausgeschaltetem Terminal.
const MELDUNG_AUS: &str = "Das Terminal in der App ist ausgeschaltet. Du kannst es in den Einstellungen unter Bedienung erlauben.";

/// Zaehlt die offenen Terminals (Obergrenze [`MAX_TERMINALS`]).
#[derive(Clone, Default)]
pub(super) struct Terminals {
    offen: Arc<AtomicUsize>,
}

struct TerminalPlatz {
    offen: Arc<AtomicUsize>,
}

impl Terminals {
    fn belegen(&self) -> Option<TerminalPlatz> {
        let mut aktuell = self.offen.load(Ordering::Acquire);
        loop {
            if aktuell >= MAX_TERMINALS {
                return None;
            }
            match self.offen.compare_exchange(
                aktuell,
                aktuell + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(TerminalPlatz {
                        offen: self.offen.clone(),
                    });
                }
                Err(neu) => aktuell = neu,
            }
        }
    }
}

impl Drop for TerminalPlatz {
    fn drop(&mut self) {
        self.offen.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `GET /api/terminal/settings`.
pub(super) async fn einstellung_lesen() -> Response {
    Json(json!({"enabled": allgemein::terminal_erlaubt()})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EinstellungFormular {
    enabled: bool,
}

/// `POST /api/terminal/settings` (X-Kalnor und Origin prueft die Middleware).
pub(super) async fn einstellung_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<EinstellungFormular>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(formular)) = koerper else {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: body");
    };
    match tokio::task::spawn_blocking(move || allgemein::terminal_setzen(formular.enabled)).await {
        Ok(Ok(())) => {
            audit_json(
                &zustand,
                json!({
                    "ts": konfig::jetzt_ts(),
                    "action": "terminal_setting",
                    "result": "ok",
                    "enabled": formular.enabled,
                }),
            );
            Json(json!({"enabled": formular.enabled})).into_response()
        }
        Ok(Err(detail)) => {
            audit_json(
                &zustand,
                json!({
                    "ts": konfig::jetzt_ts(),
                    "action": "terminal_setting",
                    "result": "failed",
                    "detail": kuerzen_zeichen(&detail, 200),
                }),
            );
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Die Einstellung konnte nicht gespeichert werden.",
            )
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Die Einstellung konnte nicht gespeichert werden.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VerbindungQuery {
    run: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

/// `GET /api/terminal` (WebSocket). Reihenfolge der Abweisungen: Schalter aus (403), fremder
/// Origin (403), kein Platz (429), Start der Shell scheitert (500).
pub(super) async fn verbinden(
    State(zustand): State<AppState>,
    kopf: HeaderMap,
    Query(query): Query<VerbindungQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    const PFAD: &str = "/api/terminal";
    if !allgemein::terminal_erlaubt() {
        audit_abgewiesen(
            &zustand,
            StatusCode::FORBIDDEN,
            "Terminal ausgeschaltet",
            PFAD,
        );
        return json_fehler(StatusCode::FORBIDDEN, MELDUNG_AUS);
    }
    if !origin_ok_kopf(&zustand, &kopf) {
        audit_abgewiesen(
            &zustand,
            StatusCode::FORBIDDEN,
            "fremder Origin (Terminal)",
            PFAD,
        );
        return json_fehler(StatusCode::FORBIDDEN, MELDUNG_ABGELEHNT);
    }
    let Some(sitzung) = kopf
        .get(header::COOKIE)
        .and_then(|wert| wert.to_str().ok())
        .and_then(|cookie| sitzung_aus_cookie(cookie, zustand.port))
        .map(str::to_owned)
    else {
        return json_fehler(StatusCode::UNAUTHORIZED, "nicht angemeldet");
    };
    let Some(platz) = zustand.terminals.belegen() else {
        audit_abgewiesen(
            &zustand,
            StatusCode::TOO_MANY_REQUESTS,
            "zu viele Terminals",
            PFAD,
        );
        return json_fehler(
            StatusCode::TOO_MANY_REQUESTS,
            "Es sind höchstens 4 Terminals gleichzeitig offen.",
        );
    };
    let run = query.run.filter(|id| {
        !id.is_empty()
            && id.len() <= 80
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    });
    let start = start_ordner(&zustand, run.as_deref());
    let spalten = query.cols.unwrap_or(80).clamp(1, MAX_SPALTEN);
    let zeilen = query.rows.unwrap_or(24).clamp(1, MAX_ZEILEN);
    let pty = match Pty::starten(&start, spalten, zeilen) {
        Ok(pty) => pty,
        Err(detail) => {
            audit_json(
                &zustand,
                json!({
                    "ts": konfig::jetzt_ts(),
                    "action": "terminal_open",
                    "result": "failed",
                    "detail": kuerzen_zeichen(&detail, 200),
                }),
            );
            return json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Das Terminal konnte nicht gestartet werden.",
            );
        }
    };
    audit_json(
        &zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "terminal_open",
            "result": "ok",
            "cwd": kuerzen_zeichen(&start.to_string_lossy(), 300),
        }),
    );
    ws.max_message_size(MAX_NACHRICHT)
        .max_frame_size(MAX_NACHRICHT)
        .on_upgrade(move |socket| async move {
            laufen(socket, pty, &zustand, &sitzung).await;
            drop(platz);
            audit_json(
                &zustand,
                json!({"ts": konfig::jetzt_ts(), "action": "terminal_close", "result": "ok"}),
            );
        })
}

fn origin_ok_kopf(zustand: &AppState, kopf: &HeaderMap) -> bool {
    kopf.get(header::ORIGIN).and_then(|wert| wert.to_str().ok())
        == Some(format!("http://kalnor.localhost:{}", zustand.port).as_str())
}

/// Arbeitsordner des Gespraechs; sonst (Allgemein, unbekannt, nicht mehr vorhanden) `$HOME`.
fn start_ordner(zustand: &AppState, run: Option<&str>) -> PathBuf {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let Some(run) = run else {
        return home;
    };
    let cwd = (|| {
        let id = kalnor_protokoll::RunId::parse(run).ok()?;
        let ledger = super::ledger_lesen(&zustand.daten).ok()??;
        let ereignisse = ledger.ereignisse(&id).ok()?;
        super::lauf_start(&ereignisse)?
            .cwd
            .bekannt()
            .map(PathBuf::from)
    })();
    match cwd {
        Some(cwd) if cwd.is_dir() && !allgemein::ist_allgemein(&cwd) => cwd,
        _ => home,
    }
}

/// Ein PTY samt Shell. Beim Verwerfen endet die ganze Prozessgruppe.
struct Pty {
    master: AsyncFd<OwnedFd>,
    gruppe: Gruppe,
}

impl Pty {
    fn starten(start: &Path, spalten: u16, zeilen: u16) -> Result<Self, String> {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
            .map_err(|fehler| format!("openpt: {fehler}"))?;
        grantpt(&master).map_err(|fehler| format!("grantpt: {fehler}"))?;
        unlockpt(&master).map_err(|fehler| format!("unlockpt: {fehler}"))?;
        let name = ptsname(&master, Vec::new()).map_err(|fehler| format!("ptsname: {fehler}"))?;
        let slave = rustix::fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|fehler| format!("Slave: {fehler}"))?;
        groesse_setzen(&master, spalten, zeilen)?;
        let fl = fcntl_getfl(&master).map_err(|fehler| format!("fcntl: {fehler}"))?;
        fcntl_setfl(&master, fl | OFlags::NONBLOCK).map_err(|fehler| format!("fcntl: {fehler}"))?;

        let gruppe = {
            let mut befehl = Command::new("setsid");
            befehl
                .arg("-c")
                .arg(shell_programm())
                .env_clear()
                .envs(shell_umgebung(std::env::vars_os()))
                .current_dir(start)
                .stdin(Stdio::from(
                    slave.try_clone().map_err(|fehler| fehler.to_string())?,
                ))
                .stdout(Stdio::from(
                    slave.try_clone().map_err(|fehler| fehler.to_string())?,
                ))
                .stderr(Stdio::from(slave));
            Gruppe::starten(&mut befehl).map_err(|fehler| format!("Start (setsid): {fehler}"))?
        };
        // `register` ist `unsafe` (Lint verbietet das); `new` ist deprecated, aber sicher fuer
        // einen `OwnedFd`, der dem `AsyncFd` allein gehoert.
        #[allow(deprecated)]
        let master = AsyncFd::new(master).map_err(|fehler| format!("AsyncFd: {fehler}"))?;
        Ok(Self { master, gruppe })
    }

    fn groesse(&self, spalten: u16, zeilen: u16) {
        let _ = groesse_setzen(self.master.get_ref(), spalten, zeilen);
    }
}

fn groesse_setzen(master: &OwnedFd, spalten: u16, zeilen: u16) -> Result<(), String> {
    tcsetwinsize(
        master,
        Winsize {
            ws_row: zeilen,
            ws_col: spalten,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .map_err(|fehler| format!("Fenstergröße: {fehler}"))
}

/// `$SHELL`, wenn es ein absoluter Pfad auf eine Datei ist, sonst `/bin/sh`.
fn shell_programm() -> PathBuf {
    std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|pfad| pfad.is_absolute() && pfad.is_file())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// Umgebung der Shell: die des Dienstes ohne Schluesselvariablen (`*_API_KEY`, `*_TOKEN`,
/// `*_SECRET` und alle Namen, die der Geheimnisfilter kennt), dazu `TERM`.
pub(super) fn shell_umgebung<I>(variablen: I) -> Vec<(std::ffi::OsString, std::ffi::OsString)>
where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    let mut aus: Vec<_> = variablen
        .into_iter()
        .filter(|(name, _)| {
            name.to_str()
                .is_none_or(|name| !kalnor_geheimnis::geheimer_name(name))
                && name != "TERM"
                && name != "COLORTERM"
        })
        .collect();
    aus.push(("TERM".into(), "xterm-256color".into()));
    aus.push(("COLORTERM".into(), "truecolor".into()));
    aus
}

async fn lesen(master: &AsyncFd<OwnedFd>, puffer: &mut [u8]) -> std::io::Result<usize> {
    loop {
        let mut wache = master.readable().await?;
        match wache.try_io(|fd| rustix::io::read(fd.get_ref(), &mut *puffer).map_err(Into::into)) {
            Ok(ergebnis) => return ergebnis,
            Err(_) => continue,
        }
    }
}

async fn schreiben(master: &AsyncFd<OwnedFd>, daten: &[u8]) -> std::io::Result<usize> {
    loop {
        let mut wache = master.writable().await?;
        match wache.try_io(|fd| rustix::io::write(fd.get_ref(), daten).map_err(Into::into)) {
            Ok(ergebnis) => return ergebnis,
            Err(_) => continue,
        }
    }
}

/// Eine Verbindung bedienen, bis Client, Shell, Sitzung oder Schalter enden.
async fn laufen(mut socket: WebSocket, pty: Pty, zustand: &AppState, sitzung: &str) {
    let mut puffer = vec![0_u8; LESESTUECK];
    let mut eingabe: Vec<u8> = Vec::new();
    let mut takt = tokio::time::interval(TAKT);
    let mut shell_ende: Option<Instant> = None;
    loop {
        tokio::select! {
            gelesen = lesen(&pty.master, &mut puffer) => match gelesen {
                Ok(n) if n > 0 => {
                    let stueck = Bytes::copy_from_slice(&puffer[..n]);
                    if socket.send(Message::Binary(stueck)).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(DROSSEL).await;
                }
                _ => break,
            },
            nachricht = socket.recv() => match nachricht {
                Some(Ok(Message::Binary(daten))) => {
                    if eingabe.len() + daten.len() > MAX_EINGABE_STAU {
                        break;
                    }
                    eingabe.extend_from_slice(&daten);
                }
                Some(Ok(Message::Text(text))) => {
                    if let Some((spalten, zeilen)) = groesse_aus_text(text.as_str()) {
                        pty.groesse(spalten, zeilen);
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => break,
            },
            geschrieben = schreiben(&pty.master, &eingabe), if !eingabe.is_empty() => match geschrieben {
                Ok(n) => {
                    eingabe.drain(..n.min(eingabe.len()));
                }
                Err(_) => break,
            },
            _ = takt.tick() => {
                if !zustand.sitzungen.gueltig(sitzung) || !allgemein::terminal_erlaubt() {
                    break;
                }
                if shell_ende.is_none() && pty.gruppe.ist_beendet() {
                    shell_ende = Some(Instant::now());
                }
                if shell_ende.is_some_and(|zeit| zeit.elapsed() >= NACHLAUF) {
                    break;
                }
            }
        }
    }
    let _ = socket.send(Message::Close(None)).await;
    // Beenden blockiert kurz (TERM, Gnadenfrist, KILL, einsammeln).
    let _ = tokio::task::spawn_blocking(move || drop(pty)).await;
}

fn groesse_aus_text(text: &str) -> Option<(u16, u16)> {
    let wert: Value = serde_json::from_str(text).ok()?;
    let liste = wert.get("resize")?.as_array()?;
    let spalten = u16::try_from(liste.first()?.as_u64()?).ok()?;
    let zeilen = u16::try_from(liste.get(1)?.as_u64()?).ok()?;
    Some((spalten.clamp(1, MAX_SPALTEN), zeilen.clamp(1, MAX_ZEILEN)))
}

/// Statische Dateien von xterm.js (eingebettet, unter `/terminal/<name>`).
pub(super) fn asset(name: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match name {
        "terminal.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("terminal.js"),
        ),
        "xterm.mjs" => (
            "text/javascript; charset=utf-8",
            include_bytes!("vendor/xterm/xterm.mjs"),
        ),
        "addon-fit.mjs" => (
            "text/javascript; charset=utf-8",
            include_bytes!("vendor/xterm/addon-fit.mjs"),
        ),
        "xterm.css" => (
            "text/css; charset=utf-8",
            include_bytes!("vendor/xterm/xterm.css"),
        ),
        "LICENSE" => (
            "text/plain; charset=utf-8",
            include_bytes!("vendor/xterm/LICENSE"),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(text: &str) -> std::ffi::OsString {
        text.into()
    }

    #[test]
    fn umgebung_entfernt_schluessel_und_setzt_term() {
        let aus = shell_umgebung([
            (os("PATH"), os("/usr/bin")),
            (os("DEEPSEEK_API_KEY"), os("geheim")),
            (os("MEIN_DIENST_TOKEN"), os("geheim")),
            (os("FOO_SECRET"), os("geheim")),
            (os("KIMI_API_KEY"), os("geheim")),
            (os("TERM"), os("dumb")),
            (os("HOME"), os("/home/x")),
        ]);
        let namen: Vec<&str> = aus.iter().filter_map(|(n, _)| n.to_str()).collect();
        assert_eq!(namen, ["PATH", "HOME", "TERM", "COLORTERM"]);
        assert_eq!(aus[2].1, "xterm-256color");
    }

    #[test]
    fn groesse_wird_gelesen_und_begrenzt() {
        assert_eq!(groesse_aus_text(r#"{"resize":[100,30]}"#), Some((100, 30)));
        assert_eq!(groesse_aus_text(r#"{"resize":[9999,0]}"#), Some((500, 1)));
        assert_eq!(groesse_aus_text(r#"{"resize":[1]}"#), None);
        assert_eq!(groesse_aus_text("kein json"), None);
    }

    #[test]
    fn platz_begrenzt_auf_vier() {
        let t = Terminals::default();
        let plaetze: Vec<_> = (0..4).map(|_| t.belegen().expect("Platz")).collect();
        assert!(t.belegen().is_none());
        drop(plaetze);
        assert!(t.belegen().is_some());
    }

    #[test]
    fn assets_sind_eingebettet() {
        assert!(asset("xterm.mjs").is_some_and(|(_, b)| b.len() > 100_000));
        assert!(asset("../mod.rs").is_none());
    }
}
