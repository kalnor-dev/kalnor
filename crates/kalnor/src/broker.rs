//! MCP-Broker fuer claude und codex, im Prozess von `kalnor run`.
//!
//! Kalnor ist immer der MCP-Client der echten Server. claude und codex sehen
//! nur einen Server `kalnor`: `kalnor mcp-proxy --socket <pfad>`, ein reines
//! Byte-Relay zu diesem Broker. Alles Entscheidende liegt hier, im vertrauten
//! Prozess ausserhalb jeder Modell-Sandbox: Werkzeugsatz, Server-Start,
//! Schwaerzen, Trifecta, Freigabezustand. Die Auswahl kommt ausschliesslich aus
//! den Laufoptionen, nie aus Argumenten, die das Modell beeinflussen kann.
//!
//! Wer sich mit dem Socket verbindet (auch das Modell selbst, wenn es den Ordner
//! sieht), bekommt genau die Rechte des Laufs: Lesewerkzeuge plus
//! freigabepflichtige Schreibwerkzeuge. Mehr gibt es nicht.
//!
//! Ledger: Der Broker ist Teil des Laufs. Freigaben gehen ueber einen
//! In-Prozess-Kanal an den Lauf-Kern, der sie ins Ledger schreibt. Es gibt keine
//! Datei, die ein Modell faelschen koennte. `tool_call`/`tool_result` meldet nur
//! der Strom von claude bzw. codex.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, CWD, Mode, OFlags, fchmod, fstat, mkdirat, openat, unlinkat};

use base64::Engine as _;
use kalnor_protocol::Wert;
use kalnor_protocol::ereignis::{
    FreigabeAngefragt, FreigabeEntscheidung, FreigabeEntschieden, WerkzeugAufruf, WerkzeugErgebnis,
};
use kalnor_protocol::{BildVerweis, RunId};
use kalnor_provider::{LaufErweiterung, ProviderFehler, freigabe};
use kalnor_runner::{Abbruch, FreigabeEmpfaenger, SeitenAnfrage, SeitenEreignis};
use kalnor_sandbox::Vertraulichkeitsklasse;
use serde_json::{Value, json};

use crate::bilder::{self, Bild};
use crate::fehler::Fehler;
use crate::werkzeugsatz::{
    Auswahl, DESKTOP_SERVER, DESKTOP_STAND_DATEI, DESKTOP_STOPP_DATEI, DesktopSitzung,
    TARGET_STAND_DATEI, TARGET_STOPP_DATEI, Werkzeugsatz, ZielSitzung, ziel_passt,
};

/// Protokollversionen, die der Broker spricht (neueste zuletzt).
const VERSIONEN: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

/// Abfrageintervall fuer Freigaben und den Accept-Faden.
const POLL: Duration = Duration::from_millis(100);

/// Laenge einer Unix-Socket-Adresse (`sun_path`) unter Linux minus Reserve.
const SOCKET_PFAD_MAX: usize = 100;

/// Hoechstens so viele gleichzeitige Verbindungen zum Socket.
pub const MAX_VERBINDUNGEN: usize = 4;

/// Laenge einer Zeile (einer JSON-RPC-Nachricht) in Bytes.
pub const MAX_ZEILE: usize = 1024 * 1024;

/// Leerlauf, nach dem eine Verbindung geschlossen wird.
const LEERLAUF_STANDARD: Duration = Duration::from_secs(30 * 60);

/// Frist, in der der Lauf ein Ereignis ins Ledger schreiben und quittieren muss.
const QUITTUNG_FRIST: Duration = Duration::from_secs(30);

/// Basisordner fuer Lauf-Dateien im sicheren Runtime-Ordner, ausserhalb des Datenordners
/// und ausserhalb von `/tmp`: `KALNOR_RUNTIME_DIR`, sonst `$XDG_RUNTIME_DIR/kalnor`,
/// sonst `~/.cache/kalnor/run`.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn weder `KALNOR_RUNTIME_DIR`, `XDG_RUNTIME_DIR`
/// noch `HOME` gesetzt ist.
pub fn runtime_basis() -> Result<PathBuf, Fehler> {
    let wert = |name: &str| {
        std::env::var_os(name)
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
    };
    if let Some(p) = wert("KALNOR_RUNTIME_DIR") {
        Ok(p)
    } else if let Some(p) = wert("XDG_RUNTIME_DIR") {
        Ok(p.join("kalnor"))
    } else {
        Ok(wert("HOME")
            .ok_or_else(|| Fehler::Bedienung("run: HOME not set".to_owned()))?
            .join(".cache/kalnor/run"))
    }
}

/// Ordner fuer Socket und Hilfsdateien des Laufs, ausserhalb des Datenordners
/// und ausserhalb von `/tmp`: `KALNOR_RUNTIME_DIR`, sonst `$XDG_RUNTIME_DIR`,
/// sonst `~/.cache/kalnor/run`; darunter `kalnor/<run_id>` bzw. `<run_id>`.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn die Runtime-Basis fehlt oder der Socket-Pfad
/// das Plattformlimit überschreitet.
pub fn lauf_ordner(run_id: &RunId) -> Result<PathBuf, Fehler> {
    let basis = runtime_basis()?;
    let ordner = basis.join(run_id.as_str());
    if ordner.join("b.sock").as_os_str().len() > SOCKET_PFAD_MAX {
        return Err(Fehler::Bedienung(format!(
            "run: socket path too long (over {SOCKET_PFAD_MAX} chars): {}; \
             choose a shorter KALNOR_RUNTIME_DIR",
            ordner.display()
        )));
    }
    Ok(ordner)
}

/// Socket des Brokers im Lauf-Ordner.
#[must_use]
pub fn socket_pfad(ordner: &Path) -> PathBuf {
    ordner.join("b.sock")
}

/// Der Dienst hinter dem Broker: ein gestarteter Werkzeugsatz und die
/// Freigabe-Regeln des Laufs.
pub struct Dienst {
    satz: Option<Werkzeugsatz>,
    run_id: RunId,
    daten: PathBuf,
    freigabe_extern: bool,
    freigabe_frist: Duration,
    ereignisse: Mutex<Sender<SeitenAnfrage>>,
    abbruch: Abbruch,
    stopp: Arc<AtomicBool>,
    /// Aufrufe nacheinander: es ist hoechstens eine Freigabe offen.
    aufruf_sperre: Mutex<()>,
    zaehler: Mutex<u64>,
    /// Die eine Zustimmung je Auftrag fuer den Server `desktop` (App und Ende).
    desktop: Option<DesktopFreigabe>,
    /// Die eine zielgebundene Sitzungsfreigabe fuer einen MCP-Server (Server, Ziel, Ende, Stopp).
    ziel: Option<ZielFreigabe>,
}

/// Sitzungsfreigabe im Broker: gilt nur fuer den Server `desktop`, nur fuer diese App
/// und nur bis `ende`. Danach gilt wieder die Freigabe je Aufruf.
struct DesktopFreigabe {
    app_id: String,
    ende: Instant,
}

/// Zielgebundene Sitzungsfreigabe im Broker (`--target-session`): gilt nur fuer genau einen
/// Server, genau ein Ziel in den Argumenten, bis `ende` und ohne aktive Not-Aus-Datei.
struct ZielFreigabe {
    bindungen: BTreeMap<String, String>,
    server: String,
    ziel: String,
    ende: Instant,
    stopp_datei: PathBuf,
}

impl Dienst {
    fn initialize(&self, params: Option<&Value>) -> Value {
        let gewuenscht = params
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str);
        let version = gewuenscht
            .filter(|v| VERSIONEN.contains(v))
            .unwrap_or(VERSIONEN[VERSIONEN.len() - 2]);
        let mut antwort = json!({
            "protocolVersion": version,
            // Der Werkzeugsatz steht nach dem Start fest (`list_changed` entfaellt).
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "kalnor", "version": env!("CARGO_PKG_VERSION")},
        });
        if let Some(satz) = &self.satz {
            let hinweise = satz.hinweise();
            if !hinweise.is_empty() {
                antwort["instructions"] = json!(hinweise);
            }
        }
        antwort
    }

    fn tools_list(&self) -> Value {
        let mut werkzeuge = Vec::new();
        if let Some(satz) = &self.satz {
            for d in satz.definitionen() {
                let f = &d["function"];
                let Some(name) = f.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let lesend = satz.freigabe(name).is_none();
                werkzeuge.push(json!({
                    "name": name,
                    "description": f.get("description").cloned().unwrap_or(json!("")),
                    "inputSchema": f.get("parameters").cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    "annotations": {"readOnlyHint": lesend},
                }));
            }
        }
        json!({"tools": werkzeuge})
    }

    fn tools_call(&self, id: &Value, params: Option<&Value>) -> Value {
        let ergebnis = |text: &str, fehler: bool| json!({"content": [{"type": "text", "text": text}], "isError": fehler});
        let Some(satz) = &self.satz else {
            return ergebnis("Unknown tool", true);
        };
        let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
            return ergebnis("Argument name is missing", true);
        };
        let argumente = params
            .and_then(|p| p.get("arguments"))
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let call_id = params
            .and_then(|p| p.pointer("/_meta/claudecode~1toolUseId"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty() && t.len() <= 200 && !t.chars().any(char::is_control))
            .map_or_else(|| self.naechste_call_id(id), str::to_owned);
        // Audit zuerst: der Aufruf steht im Ledger, bevor irgendetwas passiert. Schlaegt
        // das fehl, wird nichts ausgefuehrt.
        let ledger_name = satz.ledger_name(name);
        if let Err(text) = self.melden(SeitenEreignis::Aufruf(WerkzeugAufruf {
            call_id: call_id.clone(),
            name: ledger_name,
            input: satz.schwaerzen(&argumente),
        })) {
            return ergebnis(
                &format!("Ledger not writable, nothing executed: {text}"),
                true,
            );
        }
        let (text, fehler, bilder) = self.ausfuehren(&call_id, name, &argumente);
        let (text, verweise, bilder) = self.bilder_ablegen(text, bilder);
        // Das Ergebnis ist schon geschwaerzt (Werkzeugsatz); ein Fehler beim Schreiben
        // aendert nichts mehr an einem ausgefuehrten Aufruf. Das Ledger bekommt nur den
        // Verweis auf jedes Bild, nie die Bilddaten.
        let _ = self.melden(SeitenEreignis::Ergebnis(WerkzeugErgebnis {
            call_id,
            output: text.clone(),
            is_error: Wert::Bekannt(fehler),
            exit_code: Wert::Unbekannt,
            images: verweise,
        }));
        let mut antwort = ergebnis(&text, fehler);
        // Die Bilder gehen als MCP-Bildinhalt 1:1 an den Client (claude, codex).
        if let Some(inhalt) = antwort["content"].as_array_mut() {
            for bild in &bilder {
                inhalt.push(json!({
                    "type": "image",
                    "data": base64::engine::general_purpose::STANDARD.encode(&bild.daten),
                    "mimeType": bild.mime,
                }));
            }
        }
        antwort
    }

    /// Legt die Bilder eines Ergebnisses im Datenordner ab. Ein Bild, das nicht abgelegt
    /// werden kann, geht nicht an das Modell (nichts ohne Beleg); der Text sagt es.
    fn bilder_ablegen(
        &self,
        mut text: String,
        bilder: Vec<Bild>,
    ) -> (String, Vec<BildVerweis>, Vec<Bild>) {
        let mut verweise = Vec::new();
        let mut abgelegt = Vec::new();
        for bild in bilder {
            match bilder::ablegen(&self.daten, &self.run_id, &bild) {
                Ok(verweis) => {
                    verweise.push(verweis);
                    abgelegt.push(bild);
                }
                Err(grund) => {
                    text.push_str(&format!(
                        "\n[Image {} not saved and not passed to the model: {grund}]",
                        bild.nr
                    ));
                }
            }
        }
        (text, verweise, abgelegt)
    }

    /// Freigabe (bei Schreibwerkzeugen) und Ausfuehrung; liefert Text, Fehlerflag und Bilder.
    fn ausfuehren(
        &self,
        call_id: &str,
        name: &str,
        argumente: &Value,
    ) -> (String, bool, Vec<Bild>) {
        let ohne = |text: String| (text, true, Vec::new());
        let Some(satz) = &self.satz else {
            return ohne("Unknown tool".to_owned());
        };
        if !satz.gehoert(name) {
            return ohne(format!("Unknown tool: {name}"));
        }
        if let Some((server, werkzeug)) = satz.freigabe(name) {
            // Schreibende Aufrufe nacheinander: hoechstens eine Freigabe ist offen, und
            // Freigabe plus Ausfuehrung bleiben zusammen. Lesende Aufrufe warten nicht.
            let Ok(_sperre) = self.aufruf_sperre.lock() else {
                return ohne("Broker locked".to_owned());
            };
            if let Some(text) = self.desktop_start_abgelehnt(&server, &werkzeug, argumente) {
                return ohne(text);
            }
            // Contextual Policy: wurde in dieser Sitzung bereits fremder/unvertrauter Inhalt
            // gelesen (`taint_fremd`), gilt keine stille Sitzungsfreigabe mehr — jeder Aufruf
            // braucht dann ausdrueckliche Einzelfreigabe (`ASK`).
            let entscheidung = if self.sitzungsfreigabe_gilt(&server, &werkzeug, argumente)
                && !satz.ist_fremd_kontaminiert()
            {
                self.sitzungsfreigabe_protokollieren(call_id, &server, &werkzeug, argumente)
            } else {
                self.freigabe_einholen(call_id, &server, &werkzeug, argumente)
            };
            match entscheidung {
                Ok(FreigabeEntscheidung::Allow) => {}
                Ok(FreigabeEntscheidung::Deny) => {
                    return ohne("Approval denied: the call was not executed.".to_owned());
                }
                Err(text) => return ohne(format!("Approval not possible: {text}")),
            }
        }
        let (r, bilder) = satz.ausfuehren_mit_bildern(name, argumente, &self.abbruch);
        match r.fehler {
            Some(text) => (text, true, bilder),
            None => (r.inhalt, false, bilder),
        }
    }

    fn naechste_call_id(&self, id: &Value) -> String {
        let z = self.zaehler.lock().map_or(1, |mut z| {
            *z += 1;
            *z
        });
        let roh = match id {
            Value::String(t) => t.clone(),
            anderes => anderes.to_string(),
        };
        let roh: String = roh
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(40)
            .collect();
        format!("gw_{z}_{roh}")
    }

    /// Gibt ein Ereignis an den Lauf und wartet, bis die Ledger-Transaktion erfolgreich
    /// war. Jeder Fehler (Lauf weg, Ledger, Frist) ist ein `Err`; der Aufrufer fuehrt dann
    /// nichts aus.
    fn melden(&self, e: SeitenEreignis) -> Result<(), String> {
        let (quittung, antwort) = channel();
        self.ereignisse
            .lock()
            .map_err(|_| "Channel locked".to_owned())?
            .send(SeitenAnfrage {
                ereignis: e,
                quittung,
            })
            .map_err(|_| "Run no longer accepts events".to_owned())?;
        match antwort.recv_timeout(QUITTUNG_FRIST) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(text)) => Err(format!("Ledger: {text}")),
            Err(_) => Err("Ledger did not acknowledge".to_owned()),
        }
    }

    /// Gilt die Sitzungsfreigabe fuer diesen Aufruf? Nur `desktop` (bis `ende`) oder
    /// ein per `--target-session` freigegebener Server bei exaktem Ziel-Match ohne Stopp-Datei.
    fn sitzungsfreigabe_gilt(&self, server: &str, werkzeug: &str, argumente: &Value) -> bool {
        if server == DESKTOP_SERVER
            && self
                .desktop
                .as_ref()
                .is_some_and(|d| Instant::now() < d.ende)
        {
            return true;
        }
        self.ziel.as_ref().is_some_and(|z| {
            z.server == server
                && Instant::now() < z.ende
                && z.stopp_datei
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && z.bindungen
                    .get(werkzeug)
                    .is_some_and(|feld| argumente.get(feld).is_some())
                && ziel_passt(&z.ziel, argumente)
        })
    }

    /// `desktop_start` mit einer anderen App als der des Auftrags wird ohne jede Freigabe
    /// abgelehnt (der Server prueft es unabhaengig davon noch einmal).
    fn desktop_start_abgelehnt(
        &self,
        server: &str,
        werkzeug: &str,
        argumente: &Value,
    ) -> Option<String> {
        let d = self.desktop.as_ref()?;
        if server != DESKTOP_SERVER || werkzeug != "desktop_start" {
            return None;
        }
        let app = argumente
            .get("app_id")
            .and_then(Value::as_str)
            .map(|a| a.trim().to_lowercase());
        if app.as_deref() == Some(d.app_id.as_str()) {
            return None;
        }
        Some(format!(
            "desktop_start rejected: this run may only control '{}' (set by task).",
            d.app_id
        ))
    }

    /// Ersetzt die Freigabe je Aufruf: Die Zustimmung zum Auftrag steht im Ledger als
    /// `approval_requested` und `approval_decided` (`policy`), je Aufruf mit Argumenten.
    fn sitzungsfreigabe_protokollieren(
        &self,
        call_id: &str,
        server: &str,
        werkzeug: &str,
        argumente: &Value,
    ) -> Result<FreigabeEntscheidung, String> {
        let approval_id = freigabe::neue_id().map_err(|f| f.to_string())?;
        self.melden(SeitenEreignis::Angefragt(FreigabeAngefragt {
            approval_id: approval_id.clone(),
            call_id: call_id.to_owned(),
            server: server.to_owned(),
            tool: werkzeug.to_owned(),
            input: argumente.clone(),
        }))?;
        self.melden(SeitenEreignis::Entschieden(FreigabeEntschieden {
            approval_id,
            decision: FreigabeEntscheidung::Allow,
            decided_by: "policy".to_owned(),
        }))?;
        Ok(FreigabeEntscheidung::Allow)
    }

    /// Freigabe je Aufruf ueber dieselben Dateien wie im Provider-Pfad (der
    /// Datenordner ist fuer das Modell nicht schreibbar, siehe Ueberschneidungspruefung
    /// und Huelle); die Ereignisse gehen ueber den Kanal direkt an den Lauf.
    fn freigabe_einholen(
        &self,
        call_id: &str,
        server: &str,
        werkzeug: &str,
        argumente: &Value,
    ) -> Result<FreigabeEntscheidung, String> {
        let approval_id = freigabe::neue_id().map_err(|f| f.to_string())?;
        let angefragt = FreigabeAngefragt {
            approval_id: approval_id.clone(),
            call_id: call_id.to_owned(),
            server: server.to_owned(),
            tool: werkzeug.to_owned(),
            input: argumente.clone(),
        };
        let entschieden = |entscheidung, von: &str| FreigabeEntschieden {
            approval_id: approval_id.clone(),
            decision: entscheidung,
            decided_by: von.to_owned(),
        };
        if !self.freigabe_extern {
            self.melden(SeitenEreignis::Angefragt(angefragt))?;
            self.melden(SeitenEreignis::Entschieden(entschieden(
                FreigabeEntscheidung::Deny,
                "policy",
            )))?;
            return Ok(FreigabeEntscheidung::Deny);
        }
        let ablauf_ms = freigabe::jetzt_ms()
            .saturating_add(u64::try_from(self.freigabe_frist.as_millis()).unwrap_or(u64::MAX));
        // Erst im Ledger, dann entscheidbar: ohne Persistenz gibt es keine Anfragedatei.
        self.melden(SeitenEreignis::Angefragt(angefragt))?;
        freigabe::anfrage_ablegen(&self.daten, &self.run_id, &approval_id, ablauf_ms)
            .map_err(|f| f.to_string())?;
        // Server- und Werkzeugname stammen vom MCP-Server: einzeilig filtern.
        eprintln!(
            "Approval required: {} / {}; decide with: kalnor approve {} {approval_id} --allow|--deny",
            crate::terminal::terminal_sicher_zeile(server),
            crate::terminal::terminal_sicher_zeile(werkzeug),
            self.run_id.as_str()
        );
        let (entscheidung, von) = freigabe::abwarten(
            &self.daten,
            &self.run_id,
            &approval_id,
            ablauf_ms,
            &self.abbruch,
            &mut || {
                if self.stopp.load(Ordering::SeqCst) {
                    return Err(ProviderFehler::Abgebrochen);
                }
                std::thread::sleep(POLL);
                Ok(())
            },
        )
        .map_err(|f: ProviderFehler| f.to_string())?;
        self.melden(SeitenEreignis::Entschieden(entschieden(entscheidung, &von)))?;
        Ok(entscheidung)
    }

    /// Bearbeitet eine JSON-RPC-Nachricht; `None` bei Benachrichtigungen.
    pub fn nachricht(&self, eingang: &Value) -> Option<Value> {
        let methode = eingang.get("method").and_then(Value::as_str)?;
        let id = eingang.get("id").cloned()?;
        let antwort = match methode {
            "initialize" => Ok(self.initialize(eingang.get("params"))),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.tools_list()),
            "tools/call" => Ok(self.tools_call(&id, eingang.get("params"))),
            _ => Err((-32601, format!("Method not found: {methode}"))),
        };
        Some(match antwort {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        })
    }
}

/// Gemerkte Verbindungen (Nummer, Strom); eine beendete Verbindung entfernt sich selbst.
type Verbindungen = Arc<Mutex<Vec<(u64, UnixStream)>>>;

/// Laufender Broker: Dienst, Socket und Accept-Faden.
pub struct Broker {
    dienst: Arc<Dienst>,
    ordner: PathBuf,
    run_id: String,
    /// Gehaltene Verzeichnis-fds: der Lauf-Ordner wurde relativ zu ihnen angelegt und
    /// wird relativ zu ihnen entfernt (kein Austausch durch Symlinks dazwischen).
    basis_fd: OwnedFd,
    lauf_fd: OwnedFd,
    stopp: Arc<AtomicBool>,
    verbindungen: Verbindungen,
    accept: Option<JoinHandle<()>>,
}

/// Einstellungen eines Brokers.
pub struct BrokerEinstellung<'a> {
    /// Auftragstext des Laufs (für Browser-Anker).
    pub prompt: &'a str,
    /// Gewählte MCP-Server, Schreibrechte und Skills.
    pub auswahl: &'a Auswahl,
    /// Vertraulichkeitsklasse des Laufs.
    pub klasse: Vertraulichkeitsklasse,
    /// Eindeutige Lauf-ID.
    pub run_id: RunId,
    /// Kalnor-Datenordner.
    pub daten: PathBuf,
    /// Lauf-Ordner für Socket und Sitzungsdateien.
    pub ordner: PathBuf,
    /// Pfad zum aktuellen Kalnor-Binary für Kindprozesse.
    pub programm: PathBuf,
    /// Ob Freigaben extern (z. B. über CLI/Web) beantwortet werden dürfen.
    pub freigabe_extern: bool,
    /// Abbruchsignal des Laufs.
    pub abbruch: Abbruch,
    /// Sitzungsfreigabe fuer den Server `desktop` (`--desktop-session`).
    pub desktop: Option<DesktopSitzung>,
    /// Zielgebundene Sitzungsfreigabe fuer einen MCP-Server (`--target-session`).
    pub ziel: Option<ZielSitzung>,
    /// Ob der Lauf schon beim Start private/interne Notizen im Prompt traegt (`taint_privat`).
    pub privat_vorbelastet: bool,
}

fn io_fehler(was: &str, f: impl std::fmt::Display) -> Fehler {
    Fehler::Bedienung(format!("run: Broker-Socket: {was}: {f}"))
}

/// Oeffnet die Runtime-Basis (sie wird bei Bedarf mit 0700 angelegt) und prueft:
/// kein Symlink auf dem Weg, gehoert der eigenen UID, Modus 0700. Liefert den fd.
fn basis_oeffnen(basis: &Path) -> Result<OwnedFd, Fehler> {
    let absolut = std::path::absolute(basis).map_err(|f| io_fehler("Pfad", f))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&absolut)
        .map_err(|f| io_fehler("Cannot create runtime directory", f))?;
    let kanonisch = std::fs::canonicalize(&absolut).map_err(|f| io_fehler("Pfad", f))?;
    if kanonisch != absolut {
        return Err(io_fehler(
            "Runtime directory is or lies behind a symlink",
            absolut.display(),
        ));
    }
    let fd = openat(
        CWD,
        &absolut,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|f| io_fehler("Runtime directory is not open", f))?;
    ordner_pruefen(&fd, &absolut)?;
    Ok(fd)
}

/// Schreibt den Stand der Desktop-Sitzung (App, Ende) fuer die Arbeitsflaeche in den
/// Lauf-Ordner; relativ zum gehaltenen fd, ohne Symlinks, Modus 0600.
fn desktop_stand_schreiben(lauf_fd: &OwnedFd, d: &DesktopSitzung) -> Result<(), Fehler> {
    use std::io::Write as _;
    let fd = openat(
        lauf_fd,
        DESKTOP_STAND_DATEI,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|f| io_fehler("Cannot create desktop state directory", f))?;
    let mut datei = std::fs::File::from(fd);
    let stand = json!({"app": d.app_id, "minuten": d.minuten, "ende_epoch_s": d.ende_epoch_s});
    writeln!(datei, "{stand}").map_err(|f| io_fehler("Desktop-Stand", f))
}

/// Entfernt Stand- und Stopp-Datei der Desktop-Sitzung (Ende des Laufs).
fn desktop_dateien_entfernen(lauf_fd: &OwnedFd) {
    for name in [DESKTOP_STAND_DATEI, DESKTOP_STOPP_DATEI] {
        let _ = unlinkat(lauf_fd, name, AtFlags::empty());
    }
}

/// Schreibt den Stand einer zielgebundenen Sitzung (`--target-session`) in den Lauf-Ordner
/// (relativ zum gehaltenen fd, ohne Symlinks, Modus 0600).
fn ziel_stand_schreiben(lauf_fd: &OwnedFd, z: &ZielSitzung) -> Result<(), Fehler> {
    use std::io::Write as _;
    let fd = openat(
        lauf_fd,
        TARGET_STAND_DATEI,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|f| io_fehler("Cannot create target state directory", f))?;
    let mut datei = std::fs::File::from(fd);
    let stand = json!({
        "server": z.server,
        "target": z.ziel,
        "minuten": z.minuten,
        "ende_epoch_s": z.ende_epoch_s,
    });
    writeln!(datei, "{stand}").map_err(|f| io_fehler("Ziel-Stand", f))
}

/// Entfernt Stand- und Stopp-Datei einer zielgebundenen Sitzung (Ende des Laufs).
fn target_dateien_entfernen(lauf_fd: &OwnedFd) {
    for name in [TARGET_STAND_DATEI, TARGET_STOPP_DATEI] {
        let _ = unlinkat(lauf_fd, name, AtFlags::empty());
    }
}

/// Gehoert der Ordner der eigenen UID und hat er genau Modus 0700?
fn ordner_pruefen(fd: &OwnedFd, pfad: &Path) -> Result<(), Fehler> {
    let st = fstat(fd).map_err(|f| io_fehler("fstat", f))?;
    if st.st_uid != rustix::process::getuid().as_raw() || st.st_mode & 0o777 != 0o700 {
        return Err(io_fehler(
            "Directory is not owned by the current UID or is not mode 0700",
            pfad.display(),
        ));
    }
    Ok(())
}

impl Broker {
    fn socket_ordner_vorbereiten(
        ordner: &Path,
        run_name: &str,
        desktop: Option<&DesktopSitzung>,
        ziel: Option<&ZielSitzung>,
    ) -> Result<(OwnedFd, OwnedFd, UnixListener), Fehler> {
        let basis = ordner
            .parent()
            .ok_or_else(|| io_fehler("Pfad", "No parent directory"))?;
        let basis_fd = basis_oeffnen(basis)?;
        mkdirat(&basis_fd, run_name, Mode::from_raw_mode(0o700))
            .map_err(|f| io_fehler("Cannot create run directory", f))?;
        let lauf_fd = openat(
            &basis_fd,
            run_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|f| io_fehler("Run directory is not open", f))?;
        fchmod(&lauf_fd, Mode::from_raw_mode(0o700)).map_err(|f| io_fehler("chmod", f))?;
        ordner_pruefen(&lauf_fd, ordner)?;
        let aufraeumen = |basis_fd: &OwnedFd| {
            let _ = unlinkat(basis_fd, run_name, AtFlags::REMOVEDIR);
        };
        if let Some(d) = desktop
            && let Err(f) = desktop_stand_schreiben(&lauf_fd, d)
        {
            aufraeumen(&basis_fd);
            return Err(f);
        }
        if let Some(z) = ziel
            && let Err(f) = ziel_stand_schreiben(&lauf_fd, z)
        {
            desktop_dateien_entfernen(&lauf_fd);
            aufraeumen(&basis_fd);
            return Err(f);
        }
        // Bind ueber den gehaltenen fd: der Pfad `/proc/self/fd/N/b.sock` loest immer in
        // genau diesen Ordner auf, auch wenn der Pfad darueber inzwischen ersetzt wurde.
        let listener =
            match UnixListener::bind(format!("/proc/self/fd/{}/b.sock", lauf_fd.as_raw_fd()))
                .and_then(|l| l.set_nonblocking(true).map(|()| l))
            {
                Ok(l) => l,
                Err(f) => {
                    desktop_dateien_entfernen(&lauf_fd);
                    target_dateien_entfernen(&lauf_fd);
                    aufraeumen(&basis_fd);
                    return Err(io_fehler("bind", f));
                }
            };
        Ok((basis_fd, lauf_fd, listener))
    }

    /// Prueft die Auswahl (Einstufung, Trifecta, Klassenregel), startet die echten
    /// Server und oeffnet den Socket. Liefert den Broker und den Empfaenger der
    /// Ereignisse fuer den Lauf-Kern. `Ok(None)`: weder Server noch Skills.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn Werkzeugauswahl oder Vertraulichkeitsprüfung
    /// fehlschlagen, der Socket-Ordner nicht sicher angelegt oder ein MCP-Server nicht
    /// gestartet werden kann.
    pub fn starten(e: BrokerEinstellung<'_>) -> Result<Option<(Self, FreigabeEmpfaenger)>, Fehler> {
        let Some(satz) = Werkzeugsatz::vorbereiten(e.auswahl, e.klasse, e.programm)? else {
            return Ok(None);
        };
        let mut satz = satz
            .fuer_gateway()
            .mit_browser_ankern(e.prompt)
            .mit_elicitation(e.daten.to_path_buf(), e.run_id.clone());
        if e.privat_vorbelastet {
            satz.markiere_privat_gelesen();
        }
        let desktop = e.desktop;
        let ziel = e.ziel;
        if let Some(d) = &desktop {
            satz = satz.mit_desktop_sitzung(d.clone());
        }
        // Zuerst den Socket-Ordner sichern, dann erst Server mit Geheimnissen starten.
        let ordner = e.ordner;
        let run_name = e.run_id.as_str().to_owned();
        let (basis_fd, lauf_fd, listener) =
            Self::socket_ordner_vorbereiten(&ordner, &run_name, desktop.as_ref(), ziel.as_ref())?;
        if let Err(f) = satz.starten(None, &e.abbruch) {
            let _ = unlinkat(&lauf_fd, "b.sock", AtFlags::empty());
            desktop_dateien_entfernen(&lauf_fd);
            target_dateien_entfernen(&lauf_fd);
            let _ = unlinkat(&basis_fd, run_name.as_str(), AtFlags::REMOVEDIR);
            let _ = satz.beenden();
            return Err(Fehler::Bedienung(format!("run: MCP-Server: {f}")));
        }
        let mut frist = freigabe::FRIST_STANDARD;
        // Testhaken wie bei `run`.
        if let Ok(wert) = std::env::var("KALNOR_TEST_APPROVAL_TIMEOUT_MS")
            && let Ok(ms) = wert.parse::<u64>()
        {
            frist = Duration::from_millis(ms);
        }
        let leerlauf = std::env::var("KALNOR_TEST_BROKER_IDLE_MS")
            .ok()
            .and_then(|w| w.parse::<u64>().ok())
            .map_or(LEERLAUF_STANDARD, Duration::from_millis);
        let (sender, empfaenger) = channel();
        let stopp = Arc::new(AtomicBool::new(false));
        let ziel = ziel.map(|z| ZielFreigabe {
            bindungen: satz.zielbindungen(&z.server),
            server: z.server,
            ziel: z.ziel,
            ende: Instant::now() + Duration::from_secs(u64::from(z.minuten) * 60),
            stopp_datei: z.stopp_datei,
        });
        let dienst = Arc::new(Dienst {
            satz: Some(satz),
            run_id: e.run_id,
            daten: e.daten,
            freigabe_extern: e.freigabe_extern,
            freigabe_frist: frist,
            ereignisse: Mutex::new(sender),
            abbruch: e.abbruch,
            stopp: Arc::clone(&stopp),
            aufruf_sperre: Mutex::new(()),
            zaehler: Mutex::new(0),
            desktop: desktop.map(|d| DesktopFreigabe {
                app_id: d.app_id,
                ende: Instant::now() + Duration::from_secs(u64::from(d.minuten) * 60),
            }),
            ziel,
        });
        let verbindungen: Verbindungen = Arc::new(Mutex::new(Vec::new()));
        let accept = {
            let dienst = Arc::clone(&dienst);
            let stopp = Arc::clone(&stopp);
            let verbindungen = Arc::clone(&verbindungen);
            std::thread::spawn(move || {
                accept_schleife(&listener, &dienst, &stopp, &verbindungen, leerlauf)
            })
        };
        Ok(Some((
            Self {
                dienst,
                ordner,
                run_id: run_name,
                basis_fd,
                lauf_fd,
                stopp,
                verbindungen,
                accept: Some(accept),
            },
            Arc::new(Mutex::new(empfaenger)),
        )))
    }

    /// Socket des Brokers.
    #[must_use]
    pub fn socket(&self) -> PathBuf {
        socket_pfad(&self.ordner)
    }

    /// Anzahl der offenen Verbindungen (Tests).
    #[must_use]
    pub fn verbindungen(&self) -> usize {
        self.verbindungen.lock().map_or(0, |v| v.len())
    }

    /// Schliesst Socket und Verbindungen, beendet die Server samt Prozessgruppen
    /// und entfernt den Lauf-Ordner.
    pub fn beenden(mut self) {
        self.herunterfahren();
    }

    fn herunterfahren(&mut self) {
        self.stopp.store(true, Ordering::SeqCst);
        if let Some(a) = self.accept.take() {
            let _ = a.join();
        }
        if let Ok(v) = self.verbindungen.lock() {
            for (_, s) in v.iter() {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }
        self.dienst.beenden();
        // Relativ zu den gehaltenen fds entfernen.
        let _ = unlinkat(&self.lauf_fd, "b.sock", AtFlags::empty());
        desktop_dateien_entfernen(&self.lauf_fd);
        target_dateien_entfernen(&self.lauf_fd);
        let _ = unlinkat(&self.basis_fd, self.run_id.as_str(), AtFlags::REMOVEDIR);
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.herunterfahren();
    }
}

impl Dienst {
    /// Beendet die echten Server samt Prozessgruppen.
    fn beenden(&self) {
        if let Some(satz) = &self.satz {
            let _ = satz.beenden();
        }
    }
}

/// Nimmt Verbindungen an: nur von der eigenen UID (`SO_PEERCRED`), hoechstens
/// [`MAX_VERBINDUNGEN`] gleichzeitig.
fn accept_schleife(
    listener: &UnixListener,
    dienst: &Arc<Dienst>,
    stopp: &AtomicBool,
    verbindungen: &Verbindungen,
    leerlauf: Duration,
) {
    let naechste = AtomicU64::new(1);
    while !stopp.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((strom, _)) => {
                let _ = strom.set_nonblocking(false);
                let eigene = rustix::net::sockopt::socket_peercred(&strom)
                    .is_ok_and(|c| c.uid == rustix::process::getuid());
                let Ok(mut v) = verbindungen.lock() else {
                    break;
                };
                if !eigene || v.len() >= MAX_VERBINDUNGEN {
                    let _ = strom.shutdown(std::net::Shutdown::Both);
                    continue;
                }
                let Ok(kopie) = strom.try_clone() else {
                    continue;
                };
                let id = naechste.fetch_add(1, Ordering::SeqCst);
                v.push((id, kopie));
                drop(v);
                let _ = strom.set_read_timeout(Some(leerlauf));
                // Ein Client, der keine Antworten liest, darf den Platz nicht ewig halten.
                let _ = strom.set_write_timeout(Some(Duration::from_secs(30)));
                let dienst = Arc::clone(dienst);
                let verbindungen = Arc::clone(verbindungen);
                std::thread::spawn(move || {
                    verbindung_bedienen(&dienst, strom);
                    if let Ok(mut v) = verbindungen.lock() {
                        v.retain(|(i, _)| *i != id);
                    }
                });
            }
            Err(f) if f.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
}

/// Bedient eine Verbindung (ein Proxy) bis zum Ende.
fn verbindung_bedienen(dienst: &Dienst, strom: UnixStream) {
    let Ok(schreiber) = strom.try_clone() else {
        return;
    };
    let mut leser = BufReader::new(strom);
    verbindung_schleife(dienst, &mut leser, schreiber);
    // Auch die in `verbindungen` gemerkte Kopie haelt den Socket offen: ausdruecklich
    // schliessen, damit der Proxy das Ende sieht.
    let _ = leser.get_ref().shutdown(std::net::Shutdown::Both);
}

fn verbindung_schleife(
    dienst: &Dienst,
    leser: &mut BufReader<UnixStream>,
    mut schreiber: UnixStream,
) {
    loop {
        // Eine Zeile hoechstens MAX_ZEILE Bytes; eine laengere schliesst die Verbindung.
        // Ein Leerlauf-Timeout (Lesefehler) schliesst sie ebenfalls.
        let mut zeile = Vec::new();
        let n = match leser
            .by_ref()
            .take(MAX_ZEILE as u64 + 1)
            .read_until(b'\n', &mut zeile)
        {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if n > MAX_ZEILE || zeile.last() != Some(&b'\n') {
            return;
        }
        let Ok(text) = std::str::from_utf8(&zeile) else {
            return;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let antwort = match serde_json::from_str::<Value>(text) {
            Ok(w) if w.is_object() => dienst.nachricht(&w),
            Ok(_) => Some(json!({"jsonrpc": "2.0", "id": null,
                "error": {"code": -32600, "message": "Invalid Request"}})),
            Err(_) => Some(json!({"jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": "Parse error"}})),
        };
        if let Some(a) = antwort
            && schreiber
                .write_all(format!("{a}\n").as_bytes())
                .and_then(|()| schreiber.flush())
                .is_err()
        {
            return;
        }
    }
}

/// `kalnor mcp-proxy --socket PFAD`: reines Byte-Relay stdio <-> Unix-Socket.
/// Ohne Konfiguration, Auswahl oder Geheimnisse; die Rechte hat allein der Broker.
/// Verbindet nur, wenn der Ordner des Sockets der eigenen UID gehoert und 0700 hat.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn der Socket-Pfad nicht absolut ist, der
/// Socket-Ordner falsche Rechte oder Eigentümer hat oder die Verbindung fehlschlägt.
pub fn proxy(socket: &Path) -> Result<i32, Fehler> {
    if !socket.is_absolute() {
        return Err(Fehler::Bedienung(
            "mcp-proxy: --socket must be an absolute path".to_owned(),
        ));
    }
    let ordner = socket
        .parent()
        .ok_or_else(|| Fehler::Bedienung("mcp-proxy: socket has no parent directory".to_owned()))?;
    let meta = std::fs::symlink_metadata(ordner)
        .map_err(|f| Fehler::Bedienung(format!("mcp-proxy: cannot read socket directory: {f}")))?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o777 != 0o700
    {
        return Err(Fehler::Bedienung(
            "mcp-proxy: socket directory is not owned by the current UID or is not mode 0700; \
             refusing to connect"
                .to_owned(),
        ));
    }
    let strom = UnixStream::connect(socket)
        .map_err(|f| Fehler::Bedienung(format!("mcp-proxy: cannot connect to broker: {f}")))?;
    let mut zum_broker = strom.try_clone()?;
    let hin = std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let _ = std::io::copy(&mut stdin, &mut zum_broker);
        let _ = zum_broker.shutdown(std::net::Shutdown::Write);
    });
    let mut vom_broker = strom;
    let mut stdout = std::io::stdout().lock();
    let mut puffer = [0_u8; 8192];
    loop {
        match vom_broker.read(&mut puffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stdout
                    .write_all(&puffer[..n])
                    .and_then(|()| stdout.flush())
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    drop(hin);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dienst(desktop: Option<DesktopFreigabe>) -> Dienst {
        let (sender, _empfaenger) = channel();
        Dienst {
            satz: None,
            run_id: RunId::parse("run_00000000000000000000000000000001").unwrap(),
            daten: PathBuf::new(),
            freigabe_extern: true,
            freigabe_frist: Duration::from_secs(1),
            ereignisse: Mutex::new(sender),
            abbruch: Abbruch::neu(),
            stopp: Arc::new(AtomicBool::new(false)),
            aufruf_sperre: Mutex::new(()),
            zaehler: Mutex::new(0),
            desktop,
            ziel: None,
        }
    }

    fn sitzung(ende: Instant) -> Option<DesktopFreigabe> {
        Some(DesktopFreigabe {
            app_id: "org.kde.kcalc".to_owned(),
            ende,
        })
    }

    #[test]
    fn sitzungsfreigabe_gilt_nur_fuer_desktop_und_nur_bis_zum_ende() {
        let d = dienst(sitzung(Instant::now() + Duration::from_secs(60)));
        assert!(d.sitzungsfreigabe_gilt("desktop", "desktop_click", &json!({})));
        // Andere Server (auch mit aehnlichem Namen) bleiben bei der Freigabe je Aufruf.
        for fremd in ["fakemcp", "desktop2", "Desktop", "", "playwright"] {
            assert!(
                !d.sitzungsfreigabe_gilt(fremd, "desktop_click", &json!({})),
                "{fremd}"
            );
        }
        // Ende erreicht: wieder Freigabe je Aufruf.
        let abgelaufen = dienst(sitzung(Instant::now()));
        std::thread::sleep(Duration::from_millis(5));
        assert!(!abgelaufen.sitzungsfreigabe_gilt("desktop", "desktop_click", &json!({})));
        // Ohne --desktop-session gibt es nie eine Sitzungsfreigabe.
        assert!(!dienst(None).sitzungsfreigabe_gilt("desktop", "desktop_click", &json!({})));
    }

    #[test]
    fn ziel_sitzungsfreigabe_erzwingt_exaktes_ziel_stopp_datei_und_ablauf() {
        let tmp = tempfile::tempdir().unwrap();
        let stopp = tmp.path().join(TARGET_STOPP_DATEI);
        let mut d = dienst(None);
        d.ziel = Some(ZielFreigabe {
            bindungen: BTreeMap::from([("start".to_owned(), "host".to_owned())]),
            server: "proxmox".to_owned(),
            ziel: "pve-node1".to_owned(),
            ende: Instant::now() + Duration::from_secs(60),
            stopp_datei: stopp.clone(),
        });
        let korrekt = json!({"host": "pve-node1"});
        assert!(d.sitzungsfreigabe_gilt("proxmox", "start", &korrekt));
        assert!(!d.sitzungsfreigabe_gilt("anderer", "start", &korrekt));
        assert!(!d.sitzungsfreigabe_gilt("proxmox", "anderes", &korrekt));
        for argumente in [
            json!({}),
            json!({"host":"pve-node2"}),
            json!({"node":"pve-node1"}),
            json!({"host":"pve-node1", "destination":"pve-node2"}),
            json!({"host":"pve-node1", "target":"pve-node1"}),
        ] {
            assert!(!d.sitzungsfreigabe_gilt("proxmox", "start", &argumente));
        }
        std::fs::write(&stopp, b"").unwrap();
        assert!(!d.sitzungsfreigabe_gilt("proxmox", "start", &korrekt));
        std::fs::remove_file(&stopp).unwrap();
        d.ziel.as_mut().unwrap().ende = Instant::now();
        assert!(!d.sitzungsfreigabe_gilt("proxmox", "start", &korrekt));
    }

    #[test]
    fn desktop_start_mit_anderer_app_wird_ohne_freigabe_abgelehnt() {
        let d = dienst(sitzung(Instant::now() + Duration::from_secs(60)));
        let abgelehnt = |server: &str, werkzeug: &str, a: Value| {
            d.desktop_start_abgelehnt(server, werkzeug, &a)
        };
        assert!(
            abgelehnt(
                "desktop",
                "desktop_start",
                json!({"app_id": "org.kde.kate"})
            )
            .is_some()
        );
        assert!(abgelehnt("desktop", "desktop_start", json!({})).is_some());
        assert!(abgelehnt("desktop", "desktop_start", json!({"app_id": 7})).is_some());
        let t = abgelehnt("desktop", "desktop_start", json!({"app_id": "firefox"})).unwrap();
        assert!(t.contains("only control 'org.kde.kcalc'"), "{t}");
        // Die gewaehlte App (auch anders geschrieben) und andere Werkzeuge/Server: nicht beanstandet.
        assert!(
            abgelehnt(
                "desktop",
                "desktop_start",
                json!({"app_id": " Org.KDE.kcalc "})
            )
            .is_none()
        );
        assert!(abgelehnt("desktop", "desktop_aktion", json!({})).is_none());
        assert!(abgelehnt("fakemcp", "desktop_start", json!({"app_id": "x"})).is_none());
        assert!(
            dienst(None)
                .desktop_start_abgelehnt("desktop", "desktop_start", &json!({"app_id": "x"}))
                .is_none()
        );
    }

    #[test]
    fn desktop_dateien_liegen_im_lauf_ordner_und_verschwinden_mit_dem_lauf() {
        let ort = tempfile::tempdir().unwrap();
        let wurzel = std::fs::canonicalize(ort.path()).unwrap();
        let ordner = wurzel.join("lauf");
        std::fs::create_dir(&ordner).unwrap();
        std::fs::set_permissions(&ordner, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fd = openat(
            CWD,
            &ordner,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        let d = DesktopSitzung::neu("Org.KDE.kcalc", 5, &ordner);
        assert_eq!(d.app_id, "org.kde.kcalc");
        assert_eq!(d.stopp_datei, ordner.join(DESKTOP_STOPP_DATEI));
        desktop_stand_schreiben(&fd, &d).unwrap();
        let stand: Value = serde_json::from_str(
            &std::fs::read_to_string(ordner.join(DESKTOP_STAND_DATEI)).unwrap(),
        )
        .unwrap();
        assert_eq!(stand["app"], "org.kde.kcalc");
        assert_eq!(stand["minuten"], 5);
        assert_eq!(
            std::fs::metadata(ordner.join(DESKTOP_STAND_DATEI))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        // Zweites Anlegen scheitert (kein Ueberschreiben), Entfernen raeumt beide Dateien.
        assert!(desktop_stand_schreiben(&fd, &d).is_err());
        std::fs::write(ordner.join(DESKTOP_STOPP_DATEI), b"").unwrap();
        desktop_dateien_entfernen(&fd);
        assert_eq!(std::fs::read_dir(&ordner).unwrap().count(), 0);
        // Ungueltige App-IDs (Pfad, Leerzeichen, Muster) gibt es nicht.
        for schlecht in ["", "a b", "../x", "a/b", "a*", &"x".repeat(129)] {
            assert!(DesktopSitzung::app_pruefen(schlecht).is_err(), "{schlecht}");
        }
        assert!(DesktopSitzung::app_pruefen("org.kde.kcalc").is_ok());
    }

    #[test]
    fn runtime_basis_wird_geprueft() {
        let ort = tempfile::tempdir().unwrap();
        let wurzel = std::fs::canonicalize(ort.path()).unwrap();
        // Neu angelegt: 0700, der eigenen UID.
        let basis = wurzel.join("a/b");
        assert!(basis_oeffnen(&basis).is_ok());
        assert_eq!(
            std::fs::metadata(&basis).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // Zu offene Rechte werden abgelehnt.
        let offen = wurzel.join("offen");
        std::fs::create_dir(&offen).unwrap();
        std::fs::set_permissions(&offen, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = basis_oeffnen(&offen).unwrap_err().to_string();
        assert!(f.contains("0700"), "{f}");
        // Ein Symlink auf dem Weg wird abgelehnt (Vorfahre wie Blatt).
        let echt = wurzel.join("echt");
        std::fs::create_dir(&echt).unwrap();
        std::fs::set_permissions(&echt, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&echt, wurzel.join("link")).unwrap();
        for pfad in [wurzel.join("link"), wurzel.join("link/unter")] {
            let f = basis_oeffnen(&pfad).unwrap_err().to_string();
            assert!(f.contains("symlink"), "{f}");
        }
    }

    #[test]
    fn proxy_verbindet_nur_in_eigene_0700_ordner() {
        let ort = tempfile::tempdir().unwrap();
        let wurzel = std::fs::canonicalize(ort.path()).unwrap();
        let ordner = wurzel.join("lauf");
        std::fs::create_dir(&ordner).unwrap();
        std::fs::set_permissions(&ordner, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = proxy(&ordner.join("b.sock")).unwrap_err().to_string();
        assert!(f.contains("0700"), "{f}");
        // Relative Pfade und Symlink-Ordner gibt es nicht.
        assert!(proxy(Path::new("relativ/b.sock")).is_err());
        std::fs::set_permissions(&ordner, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&ordner, wurzel.join("link")).unwrap();
        let f = proxy(&wurzel.join("link/b.sock")).unwrap_err().to_string();
        assert!(f.contains("0700") || f.contains("nicht lesbar"), "{f}");
        // Ohne Broker dahinter: keine Verbindung.
        let f = proxy(&ordner.join("b.sock")).unwrap_err().to_string();
        assert!(f.contains("cannot connect"), "{f}");
    }
}
