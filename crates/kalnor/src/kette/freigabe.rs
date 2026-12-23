//! Schrittfreigabe (Spec "Schrittberechtigung"): eine Kommandozeilenoption allein
//! ist keine Berechtigung.
//!
//! **Supervisor-Seite** ([`freigabe_ausstellen`]): schreibt
//! `chains/<chain_run_id>/steps/<step_run_id>.grant` (atomar, 0600) und legt eine
//! Pipe mit der Nonce an. Das Kind bekommt das Leseende als **stdin**.
//!
//! **Kind-Seite** ([`freigabe_einloesen`]): liest die Nonce, benennt die Freigabe
//! atomar per `renameat2(RENAME_NOREPLACE)` in `.claimed` um (genau ein Gewinner),
//! vergleicht alle Felder mit den eigenen Startparametern und prueft Abbruch,
//! Owner und Lease-Epoche.
//!
//! Entscheidung zur Deskriptor-Vererbung (siehe Spec, "Entscheidungen bei der
//! Umsetzung (R21a)"): `std::process::Command` gibt ohne `unsafe` (`pre_exec`)
//! nur stdin, stdout und stderr gezielt an das Kind weiter; jeder andere
//! Deskriptor ist `CLOEXEC`. Der Kanal ist deshalb stdin des Kindes
//! (`--step-grant-fd 0`). Das Kind liest nur die Zeile mit der Nonce; folgt der
//! Prompt (`--prompt-stdin`), liest `run` ihn danach vom selben Strom.

use std::fs;
use std::io::{BufRead, PipeWriter, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use kalnor_protocol::RunId;
use kalnor_protocol::kanonisch::hash_wert;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dateien::{
    Owner, OwnerLeben, abbruch_angefordert, atomar_schreiben, ketten_verzeichnis, ordner_anlegen,
    zufall_hex,
};

/// Rollen eines Schrittlaufs.
pub const ROLLEN: [&str; 4] = ["plan", "implement", "repair", "review"];
/// Zugriffsstufen (wie `--access`).
const ZUGRIFFE: [&str; 4] = ["none", "read", "write", "exec"];
/// Klassen (wie `--class`).
const KLASSEN: [&str; 3] = ["local", "subscription", "external"];
/// Laenge der Nonce in Bytes (Hex: doppelt so lang).
const NONCE_BYTES: usize = 32;
/// Hoechstlaenge der Nonce-Zeile.
const ZEILE_MAX: u64 = 512;

/// Fehler bei Ausstellen und Einloesen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FreigabeFehler {
    /// Ungueltige Werte (Format, Rolle, Zugriff, ...).
    Ungueltig(String),
    /// Es gibt keine Freigabe (fehlt oder anderer Ort).
    Fehlt,
    /// Die Freigabe wurde schon eingeloest.
    SchonEingeloest,
    /// Ein Feld der Freigabe weicht von den Startparametern ab.
    Abweichung(String),
    /// Abbruch der Kette ist angefordert.
    Abgebrochen,
    /// Der Owner der Kette lebt nicht mehr.
    OwnerTot,
    /// Der Owner ist nicht feststellbar.
    OwnerUnbekannt,
    /// Die Lease-Epoche der Freigabe ist veraltet.
    VeralteteEpoche,
    /// Die Nonce passt nicht.
    NonceFalsch,
    /// Dateisystemfehler.
    Io(String),
}

impl std::fmt::Display for FreigabeFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ungueltig(text) => write!(f, "Schrittfreigabe ungültig: {text}"),
            Self::Fehlt => write!(f, "Schrittfreigabe fehlt"),
            Self::SchonEingeloest => write!(f, "Schrittfreigabe wurde bereits eingelöst"),
            Self::Abweichung(feld) => write!(
                f,
                "Schrittfreigabe passt nicht zu den Startparametern: {feld} weicht ab"
            ),
            Self::Abgebrochen => write!(f, "Die Kette wurde abgebrochen"),
            Self::OwnerTot => write!(f, "Der Supervisor der Kette lebt nicht mehr"),
            Self::OwnerUnbekannt => write!(f, "Der Supervisor der Kette ist nicht feststellbar"),
            Self::VeralteteEpoche => write!(f, "Die Lease-Epoche der Schrittfreigabe ist veraltet"),
            Self::NonceFalsch => write!(f, "Die Nonce der Schrittfreigabe passt nicht"),
            Self::Io(text) => write!(f, "Schrittfreigabe: {text}"),
        }
    }
}

impl std::error::Error for FreigabeFehler {}

impl From<std::io::Error> for FreigabeFehler {
    fn from(fehler: std::io::Error) -> Self {
        Self::Io(fehler.to_string())
    }
}

/// Inhalt einer Freigabe ohne Nonce: das, was ein Schrittlauf bindend bekommt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreigabeInhalt {
    /// Lauf-ID der Kette.
    pub chain_run_id: String,
    /// Lauf-ID des Schrittlaufs (wird die `run_id` des Laufs).
    pub step_run_id: String,
    /// `plan`, `implement`, `repair` oder `review`.
    pub role: String,
    /// Arbeitskopie-ID der Kette (`wc_...`).
    pub workcopy_id: String,
    /// Kanonischer echter Arbeitsordner.
    pub basis: String,
    /// `none`, `read`, `write` oder `exec`.
    pub access: String,
    /// `local`, `subscription` oder `external`.
    pub class: String,
    /// Backend-Name.
    pub backend: String,
    /// Modell; `None` heisst Standardmodell des Backends.
    pub model: Option<String>,
    /// Effort (`low|medium|high|xhigh|max`); `None` heisst Standard des Backends. Bindend.
    pub effort: Option<String>,
    /// Lease-Epoche der Kette zum Ausstellen.
    pub lease_epoch: u64,
    /// Restbudget in Mikro-USD zum Start des Schritts; `None` heisst kein Budget.
    /// Bindend: der Provider-Pfad prueft vor jedem weiteren Request die bisher
    /// bekannten Kosten des Laufs dagegen (claude und codex laufen im Abo mit 0 USD
    /// und brauchen es nicht).
    #[serde(default)]
    pub budget_rest_micro_usd: Option<u64>,
}

/// Dateiform: Inhalt plus Nonce.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Datei {
    #[serde(flatten)]
    inhalt: FreigabeInhalt,
    nonce: String,
}

/// Rolle und Zugriff muessen zusammenpassen: Planen und Review nur lesend,
/// Umsetzen und Reparieren mit `write` oder `exec`.
fn rolle_zugriff_pruefen(rolle: &str, zugriff: &str) -> Result<(), FreigabeFehler> {
    let ok = match rolle {
        "plan" | "review" => matches!(zugriff, "none" | "read"),
        "implement" | "repair" => matches!(zugriff, "write" | "exec"),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(FreigabeFehler::Ungueltig(format!(
            "Rolle {rolle} verträgt den Zugriff {zugriff} nicht"
        )))
    }
}

impl FreigabeInhalt {
    /// Prueft alle Werte (Formate, Aufzaehlungen, Rolle zu Zugriff, codex nie mit exec).
    ///
    /// # Errors
    ///
    /// Gibt [`FreigabeFehler::Ungueltig`] zurueck, wenn ein Feld oder die Kombination aus Rolle und Zugriff ungueltig ist.
    pub fn pruefen(&self) -> Result<(), FreigabeFehler> {
        let ungueltig = |text: String| Err(FreigabeFehler::Ungueltig(text));
        if RunId::parse(&self.chain_run_id).is_err() {
            return ungueltig(format!("chain_run_id {}", self.chain_run_id));
        }
        if RunId::parse(&self.step_run_id).is_err() {
            return ungueltig(format!("step_run_id {}", self.step_run_id));
        }
        if !kalnor_workcopy::workcopy_id_gueltig(&self.workcopy_id) {
            return ungueltig(format!("workcopy_id {}", self.workcopy_id));
        }
        if !Path::new(&self.basis).is_absolute() || self.basis.contains('\0') {
            return ungueltig("basis ist kein absoluter Pfad".to_owned());
        }
        for (name, wert, erlaubt) in [
            ("role", self.role.as_str(), &ROLLEN[..]),
            ("access", self.access.as_str(), &ZUGRIFFE[..]),
            ("class", self.class.as_str(), &KLASSEN[..]),
        ] {
            if !erlaubt.contains(&wert) {
                return ungueltig(format!("{name} {wert}"));
            }
        }
        // Backends wie `--backend`: fest oder aus der Registry (`local`, nicht `lokal`).
        if !crate::backend::Backend::namen().contains(&self.backend.as_str()) {
            return ungueltig(format!("backend {}", self.backend));
        }
        if self
            .model
            .as_deref()
            .is_some_and(|m| m.is_empty() || m.starts_with('-') || m.contains('\0'))
        {
            return ungueltig("model".to_owned());
        }
        if let Some(effort) = &self.effort {
            let backend = crate::backend::Backend::parsen(Some(&self.backend))
                .map_err(|f| FreigabeFehler::Ungueltig(f.to_string()))?;
            crate::effort::pruefen(backend, effort)
                .map_err(|f| FreigabeFehler::Ungueltig(f.to_string()))?;
        }
        rolle_zugriff_pruefen(&self.role, &self.access)?;
        Ok(())
    }

    /// `grant_sha256`: kanonischer Hash des Inhalts ohne Nonce. Nur dieser Hash
    /// steht im Ledger.
    ///
    /// # Errors
    ///
    /// Gibt [`FreigabeFehler::Io`] zurueck, wenn Serialisierung oder Hash-Bildung fehlschlaegt.
    pub fn sha256(&self) -> Result<String, FreigabeFehler> {
        let wert =
            serde_json::to_value(self).map_err(|fehler| FreigabeFehler::Io(fehler.to_string()))?;
        hash_wert(&wert).map_err(|fehler| FreigabeFehler::Io(fehler.to_string()))
    }
}

/// Ordner der Freigaben einer Kette.
fn schritt_ordner(daten: &Path, chain_run_id: &str) -> Result<PathBuf, FreigabeFehler> {
    Ok(ketten_verzeichnis(daten, chain_run_id)
        .map_err(FreigabeFehler::Ungueltig)?
        .join("steps"))
}

/// Eine ausgestellte Freigabe (Supervisor-Seite).
pub struct AusgestellteFreigabe {
    /// Der Inhalt (ohne Nonce).
    pub inhalt: FreigabeInhalt,
    /// `grant_sha256` fuer `chain_step_started`.
    pub grant_sha256: String,
    /// Pfad der `.grant`-Datei.
    pub pfad: PathBuf,
    /// Leseende der Pipe: wird als `stdin` des Kindes uebergeben
    /// (`Command::stdin(Stdio::from(...))`); nur das direkte Kind erbt es.
    pub kind_stdin: OwnedFd,
    /// Schreibende des Supervisors: danach ggf. der Prompt (`--prompt-stdin`),
    /// dann schliessen.
    pub schreiber: PipeWriter,
}

/// Stellt eine Freigabe aus: Datei atomar mit Rechten 0600, Pipe mit der Nonce.
///
/// Eine bereits ausgestellte oder eingeloeste Freigabe fuer denselben Schritt
/// ist ein Fehler.
///
/// # Errors
///
/// Gibt einen [`FreigabeFehler`] zurueck bei ungueltigem Inhalt, bereits vorhandener Freigabe oder Dateisystem-/Pipe-Fehler.
pub fn freigabe_ausstellen(
    daten: &Path,
    inhalt: FreigabeInhalt,
) -> Result<AusgestellteFreigabe, FreigabeFehler> {
    inhalt.pruefen()?;
    let ordner = schritt_ordner(daten, &inhalt.chain_run_id)?;
    ordner_anlegen(&ordner)?;
    let grant = ordner.join(format!("{}.grant", inhalt.step_run_id));
    let claimed = ordner.join(format!("{}.claimed", inhalt.step_run_id));
    if grant.exists() || claimed.exists() {
        return Err(FreigabeFehler::Ungueltig(
            "für diesen Schritt gibt es schon eine Freigabe".to_owned(),
        ));
    }
    let nonce = zufall_hex(NONCE_BYTES)?;
    let datei = Datei {
        inhalt: inhalt.clone(),
        nonce: nonce.clone(),
    };
    let text =
        serde_json::to_vec(&datei).map_err(|fehler| FreigabeFehler::Io(fehler.to_string()))?;
    atomar_schreiben(&grant, &text)?;
    // `std::io::pipe` legt beide Enden mit CLOEXEC an: nur das Leseende, das
    // der Aufrufer ausdruecklich als stdin uebergibt, erreicht das Kind.
    let (leser, mut schreiber) = std::io::pipe()?;
    // Eine Zeile passt weit in den Pipe-Puffer: kein Blockieren.
    writeln!(
        schreiber,
        "grant {} {} {nonce}",
        inhalt.chain_run_id, inhalt.step_run_id
    )?;
    schreiber.flush()?;
    let grant_sha256 = inhalt.sha256()?;
    Ok(AusgestellteFreigabe {
        inhalt,
        grant_sha256,
        pfad: grant,
        kind_stdin: OwnedFd::from(leser),
        schreiber,
    })
}

/// Startparameter des Schrittlaufs, gegen die die Freigabe verglichen wird.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Startwerte {
    /// Kanonischer Arbeitsordner (`--cwd`).
    pub basis: String,
    /// `--access` (immer ausdruecklich).
    pub access: String,
    /// `--class`.
    pub class: String,
    /// `--backend`.
    pub backend: String,
    /// `--model`.
    pub model: Option<String>,
    /// `--effort`.
    pub effort: Option<String>,
}

/// Eine eingeloeste Freigabe. Nur [`freigabe_einloesen`] erzeugt sie; sie ist der
/// einzige Nachweis, mit dem ein Lauf eine `wc_`-Arbeitskopie oeffnen oder
/// eine vorgegebene `run_id` verwenden darf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EingeloesteFreigabe {
    inhalt: FreigabeInhalt,
    grant_sha256: String,
}

impl EingeloesteFreigabe {
    /// Bindende Werte der Freigabe.
    #[must_use]
    pub fn inhalt(&self) -> &FreigabeInhalt {
        &self.inhalt
    }

    /// `grant_sha256`.
    #[must_use]
    pub fn grant_sha256(&self) -> &str {
        &self.grant_sha256
    }

    /// Arbeitskopie-ID der Kette.
    #[must_use]
    pub fn workcopy_id(&self) -> &str {
        &self.inhalt.workcopy_id
    }

    /// Lauf-ID des Schrittlaufs.
    ///
    /// # Errors
    ///
    /// Gibt [`FreigabeFehler::Ungueltig`] zurueck, wenn `step_run_id` keine gueltige Lauf-ID ist.
    pub fn run_id(&self) -> Result<RunId, FreigabeFehler> {
        RunId::parse(&self.inhalt.step_run_id)
            .map_err(|fehler| FreigabeFehler::Ungueltig(fehler.to_string()))
    }

    /// Lauf-ID der Kette (`parent_run_id` des Schrittlaufs).
    #[must_use]
    pub fn chain_run_id(&self) -> &str {
        &self.inhalt.chain_run_id
    }
}

/// Liest die Zeile `grant <chain_run_id> <step_run_id> <nonce>` aus dem Strom.
fn zeile_lesen(quelle: &mut dyn BufRead) -> Result<(String, String, String), FreigabeFehler> {
    let mut puffer = Vec::new();
    let mut begrenzt = std::io::Read::take(&mut *quelle, ZEILE_MAX);
    begrenzt.read_until(b'\n', &mut puffer)?;
    if puffer.last() != Some(&b'\n') {
        return Err(FreigabeFehler::Ungueltig(
            "Nonce-Zeile fehlt oder ist zu lang".to_owned(),
        ));
    }
    let text = String::from_utf8(puffer)
        .map_err(|_| FreigabeFehler::Ungueltig("Nonce-Zeile ist kein Text".to_owned()))?;
    let teile: Vec<&str> = text.split_whitespace().collect();
    match teile.as_slice() {
        ["grant", kette, schritt, nonce]
            if nonce.len() == NONCE_BYTES * 2 && nonce.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Ok((
                (*kette).to_owned(),
                (*schritt).to_owned(),
                (*nonce).to_owned(),
            ))
        }
        _ => Err(FreigabeFehler::Ungueltig("Nonce-Zeile".to_owned())),
    }
}

/// Loest eine Freigabe ein (Kind-Seite).
///
/// Reihenfolge: Nonce-Zeile lesen, Freigabe atomar auf `.claimed` umbenennen
/// (nie ersetzen; genau ein Gewinner), Datei lesen, Nonce vergleichen, dann
/// alle Felder gegen `start` pruefen, Abbruch, Owner (PID plus Startzeit) und
/// Lease-Epoche. Nach dem Einloesen existiert die `.grant`-Datei nicht mehr; die
/// Nonce ist verbraucht (der Strom wurde gelesen).
///
/// # Errors
///
/// Gibt einen [`FreigabeFehler`] zurueck bei fehlender, bereits eingeloesteter, manipulierter, abweichender oder abgelaufener Freigabe sowie bei I/O-Fehlern.
pub fn freigabe_einloesen(
    daten: &Path,
    quelle: &mut dyn BufRead,
    start: &Startwerte,
) -> Result<EingeloesteFreigabe, FreigabeFehler> {
    let (kette, schritt, nonce) = zeile_lesen(quelle)?;
    if RunId::parse(&kette).is_err() || RunId::parse(&schritt).is_err() {
        return Err(FreigabeFehler::Ungueltig("Nonce-Zeile".to_owned()));
    }
    let ordner = schritt_ordner(daten, &kette)?;
    let grant = ordner.join(format!("{schritt}.grant"));
    let claimed = ordner.join(format!("{schritt}.claimed"));
    match renameat_with(CWD, &grant, CWD, &claimed, RenameFlags::NOREPLACE) {
        Ok(()) => {}
        Err(Errno::EXIST) => return Err(FreigabeFehler::SchonEingeloest),
        Err(Errno::NOENT) => {
            return Err(if claimed.exists() {
                FreigabeFehler::SchonEingeloest
            } else {
                FreigabeFehler::Fehlt
            });
        }
        Err(fehler) => return Err(FreigabeFehler::Io(fehler.to_string())),
    }
    let text = fs::read_to_string(&claimed)?;
    let datei: Datei = serde_json::from_str(&text)
        .map_err(|fehler| FreigabeFehler::Ungueltig(fehler.to_string()))?;
    if !kalnor_security::crypto::constant_time_eq(datei.nonce.as_bytes(), nonce.as_bytes()) {
        return Err(FreigabeFehler::NonceFalsch);
    }
    let inhalt = datei.inhalt;
    inhalt.pruefen()?;
    if inhalt.chain_run_id != kette || inhalt.step_run_id != schritt {
        return Err(FreigabeFehler::Abweichung("Lauf-IDs".to_owned()));
    }
    let abweichungen = [
        ("basis", inhalt.basis == start.basis),
        ("access", inhalt.access == start.access),
        ("class", inhalt.class == start.class),
        ("backend", inhalt.backend == start.backend),
        ("model", inhalt.model == start.model),
        ("effort", inhalt.effort == start.effort),
    ];
    if let Some((feld, _)) = abweichungen.iter().find(|(_, gleich)| !gleich) {
        return Err(FreigabeFehler::Abweichung((*feld).to_owned()));
    }
    if abbruch_angefordert(daten, &kette) {
        return Err(FreigabeFehler::Abgebrochen);
    }
    let owner = Owner::lesen(daten, &kette)
        .map_err(FreigabeFehler::Io)?
        .ok_or(FreigabeFehler::OwnerTot)?;
    match owner.lebt() {
        OwnerLeben::Lebt => {}
        OwnerLeben::Tot => return Err(FreigabeFehler::OwnerTot),
        OwnerLeben::Unbekannt => return Err(FreigabeFehler::OwnerUnbekannt),
    }
    if owner.lease_epoch != inhalt.lease_epoch {
        return Err(FreigabeFehler::VeralteteEpoche);
    }
    let grant_sha256 = inhalt.sha256()?;
    Ok(EingeloesteFreigabe {
        inhalt,
        grant_sha256,
    })
}

/// Testhaken des Schritt-Kindes (nur mit `debug_assertions`): mit
/// `KALNOR_CHAIN_TEST_CHILD_PAUSE_DIR=<Ordner>` legt das Kind vor dem Einloesen der
/// Schrittfreigabe `kind.before_grant.reached` (Inhalt: seine PID) an und wartet
/// (hoechstens 30 s) auf `kind.before_grant.go`. Anders als `KALNOR_CHAIN_TEST_PAUSE`
/// reicht der Supervisor diese Variable an das Kind weiter.
pub fn test_pause_vor_einloesen() {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(ordner) = std::env::var("KALNOR_CHAIN_TEST_CHILD_PAUSE_DIR") else {
        return;
    };
    let ordner = Path::new(&ordner);
    let _ = fs::write(
        ordner.join("kind.before_grant.reached"),
        std::process::id().to_string(),
    );
    let go = ordner.join("kind.before_grant.go");
    let ende = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !go.exists() && std::time::Instant::now() < ende {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Entfernt die Freigaben eines Schritts (`.grant` und `.claimed`); fehlende
/// Dateien sind kein Fehler.
pub fn freigabe_entfernen(daten: &Path, chain_run_id: &str, step_run_id: &str) {
    if let Ok(ordner) = schritt_ordner(daten, chain_run_id) {
        for endung in ["grant", "claimed"] {
            let _ = fs::remove_file(ordner.join(format!("{step_run_id}.{endung}")));
        }
    }
}

/// Hilfsfunktion fuer Tests und Diagnose: Inhalt einer Freigabedatei als JSON
/// (ohne Nonce).
#[must_use]
pub fn datei_ohne_nonce(pfad: &Path) -> Option<Value> {
    let text = fs::read_to_string(pfad).ok()?;
    let mut wert: Value = serde_json::from_str(&text).ok()?;
    wert.as_object_mut()?.remove("nonce");
    Some(wert)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use std::os::unix::fs::PermissionsExt;

    const KETTE: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SCHRITT: &str = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const WC: &str = "wc_cccccccccccccccccccccccccccccccc";

    fn inhalt(epoche: u64) -> FreigabeInhalt {
        FreigabeInhalt {
            chain_run_id: KETTE.to_owned(),
            step_run_id: SCHRITT.to_owned(),
            role: "implement".to_owned(),
            workcopy_id: WC.to_owned(),
            basis: "/projekt".to_owned(),
            access: "write".to_owned(),
            class: "subscription".to_owned(),
            backend: "claude".to_owned(),
            model: Some("claude-sonnet-5-5".to_owned()),
            effort: Some("medium".to_owned()),
            lease_epoch: epoche,
            budget_rest_micro_usd: None,
        }
    }

    fn start(i: &FreigabeInhalt) -> Startwerte {
        Startwerte {
            basis: i.basis.clone(),
            access: i.access.clone(),
            class: i.class.clone(),
            backend: i.backend.clone(),
            model: i.model.clone(),
            effort: i.effort.clone(),
        }
    }

    /// Daten mit lebendem Owner (dieser Testprozess), Epoche 1.
    fn neue_daten() -> tempfile::TempDir {
        let daten = tempfile::tempdir().unwrap();
        Owner::aktuell(1)
            .unwrap()
            .schreiben(daten.path(), KETTE)
            .unwrap();
        daten
    }

    /// Liest die Zeile, die das Kind aus seiner stdin-Pipe bekaeme.
    fn kind_leser(a: AusgestellteFreigabe) -> BufReader<fs::File> {
        drop(a.schreiber);
        BufReader::new(fs::File::from(a.kind_stdin))
    }

    #[test]
    fn ausstellen_schreibt_0600_ohne_nonce_im_hash_und_einloesen_gelingt_einmal() {
        let daten = neue_daten();
        let i = inhalt(1);
        let a = freigabe_ausstellen(daten.path(), i.clone()).unwrap();
        let rechte = fs::metadata(&a.pfad).unwrap().permissions().mode() & 0o777;
        assert_eq!(rechte, 0o600);
        assert_eq!(a.grant_sha256, i.sha256().unwrap());
        assert!(datei_ohne_nonce(&a.pfad).unwrap().get("nonce").is_none());
        let sha = a.grant_sha256.clone();
        let mut leser = kind_leser(a);
        let frei = freigabe_einloesen(daten.path(), &mut leser, &start(&i)).unwrap();
        assert_eq!(frei.inhalt(), &i);
        assert_eq!(frei.grant_sha256(), sha);
        assert_eq!(frei.run_id().unwrap().as_str(), SCHRITT);
        assert_eq!(frei.workcopy_id(), WC);
        // Die Datei heisst nun .claimed; .grant ist weg.
        let ordner = daten.path().join("chains").join(KETTE).join("steps");
        assert!(!ordner.join(format!("{SCHRITT}.grant")).exists());
        assert!(ordner.join(format!("{SCHRITT}.claimed")).exists());
    }

    #[test]
    fn doppeltes_einloesen_wird_abgelehnt() {
        let daten = neue_daten();
        let i = inhalt(1);
        let a = freigabe_ausstellen(daten.path(), i.clone()).unwrap();
        let zeile = format!("grant {KETTE} {SCHRITT} {}\n", {
            let t = fs::read_to_string(&a.pfad).unwrap();
            serde_json::from_str::<Value>(&t).unwrap()["nonce"]
                .as_str()
                .unwrap()
                .to_owned()
        });
        let mut leser = kind_leser(a);
        freigabe_einloesen(daten.path(), &mut leser, &start(&i)).unwrap();
        let mut zweites = BufReader::new(zeile.as_bytes());
        assert_eq!(
            freigabe_einloesen(daten.path(), &mut zweites, &start(&i)).unwrap_err(),
            FreigabeFehler::SchonEingeloest
        );
    }

    #[test]
    fn ohne_freigabe_mit_falscher_nonce_und_kaputter_zeile_wird_abgelehnt() {
        let daten = neue_daten();
        let i = inhalt(1);
        // Keine Freigabe ausgestellt.
        let nonce = "a".repeat(64);
        let mut ohne = BufReader::new(
            format!("grant {KETTE} {SCHRITT} {nonce}\n")
                .into_bytes()
                .leak() as &[u8],
        );
        assert_eq!(
            freigabe_einloesen(daten.path(), &mut ohne, &start(&i)).unwrap_err(),
            FreigabeFehler::Fehlt
        );
        // Falsche Nonce: die Freigabe ist danach trotzdem verbraucht.
        let _a = freigabe_ausstellen(daten.path(), i.clone()).unwrap();
        let mut falsch = BufReader::new(
            format!("grant {KETTE} {SCHRITT} {nonce}\n")
                .into_bytes()
                .leak() as &[u8],
        );
        assert_eq!(
            freigabe_einloesen(daten.path(), &mut falsch, &start(&i)).unwrap_err(),
            FreigabeFehler::NonceFalsch
        );
        for kaputt in [
            "",
            "grant\n",
            "hallo welt\n",
            "grant x y z\n",
            "ohne Zeilenende",
        ] {
            let mut leser = BufReader::new(kaputt.as_bytes());
            assert!(matches!(
                freigabe_einloesen(daten.path(), &mut leser, &start(&i)),
                Err(FreigabeFehler::Ungueltig(_))
            ));
        }
    }

    #[test]
    fn jedes_abweichende_feld_wird_abgelehnt() {
        let i = inhalt(1);
        type Aender = Box<dyn Fn(&mut Startwerte)>;
        let aenderungen: Vec<(&str, Aender)> = vec![
            ("basis", Box::new(|s| s.basis = "/anderes".to_owned())),
            ("access", Box::new(|s| s.access = "exec".to_owned())),
            ("class", Box::new(|s| s.class = "external".to_owned())),
            ("backend", Box::new(|s| s.backend = "codex".to_owned())),
            ("model", Box::new(|s| s.model = None)),
            ("model", Box::new(|s| s.model = Some("anderes".to_owned()))),
            ("effort", Box::new(|s| s.effort = None)),
            ("effort", Box::new(|s| s.effort = Some("high".to_owned()))),
        ];
        for (feld, aendern) in aenderungen {
            let daten = neue_daten();
            let a = freigabe_ausstellen(daten.path(), i.clone()).unwrap();
            let mut s = start(&i);
            aendern(&mut s);
            let mut leser = kind_leser(a);
            assert_eq!(
                freigabe_einloesen(daten.path(), &mut leser, &s).unwrap_err(),
                FreigabeFehler::Abweichung(feld.to_owned())
            );
        }
    }

    #[test]
    fn nach_abbruch_bei_totem_owner_und_veralteter_epoche_wird_abgelehnt() {
        let i = inhalt(1);
        // Abbruch angefordert.
        let daten = neue_daten();
        let a = freigabe_ausstellen(daten.path(), i.clone()).unwrap();
        super::super::dateien::abbruch_anfordern(daten.path(), KETTE).unwrap();
        let mut leser = kind_leser(a);
        assert_eq!(
            freigabe_einloesen(daten.path(), &mut leser, &start(&i)).unwrap_err(),
            FreigabeFehler::Abgebrochen
        );
        // Toter Owner (Startzeit passt nicht zur PID).
        let daten = neue_daten();
        let owner = Owner::aktuell(1).unwrap();
        Owner {
            startzeit: owner.startzeit + 1,
            ..owner
        }
        .schreiben(daten.path(), KETTE)
        .unwrap();
        let a = freigabe_ausstellen(daten.path(), i.clone()).unwrap();
        let mut leser = kind_leser(a);
        assert_eq!(
            freigabe_einloesen(daten.path(), &mut leser, &start(&i)).unwrap_err(),
            FreigabeFehler::OwnerTot
        );
        // Fehlender Owner gilt als tot.
        let leer = tempfile::tempdir().unwrap();
        let a = freigabe_ausstellen(leer.path(), i.clone()).unwrap();
        let mut leser = kind_leser(a);
        assert_eq!(
            freigabe_einloesen(leer.path(), &mut leser, &start(&i)).unwrap_err(),
            FreigabeFehler::OwnerTot
        );
        // Veraltete Epoche.
        let daten = neue_daten();
        let a = freigabe_ausstellen(daten.path(), inhalt(0)).unwrap();
        let mut leser = kind_leser(a);
        assert_eq!(
            freigabe_einloesen(daten.path(), &mut leser, &start(&inhalt(0))).unwrap_err(),
            FreigabeFehler::VeralteteEpoche
        );
    }

    #[test]
    fn ausstellen_prueft_werte_und_lehnt_zweite_freigabe_ab() {
        let daten = neue_daten();
        for kaputt in [
            FreigabeInhalt {
                role: "boss".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                role: "plan".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                access: "write".into(),
                role: "review".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                workcopy_id: "sess_x".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                basis: "relativ".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                backend: "gpt".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                class: "geheim".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                model: Some("-x".into()),
                ..inhalt(1)
            },
            FreigabeInhalt {
                access: "read".into(),
                ..inhalt(1)
            },
            FreigabeInhalt {
                chain_run_id: "../x".into(),
                ..inhalt(1)
            },
        ] {
            assert!(matches!(
                freigabe_ausstellen(daten.path(), kaputt),
                Err(FreigabeFehler::Ungueltig(_))
            ),);
        }
        let daten_codex = neue_daten();
        assert!(
            freigabe_ausstellen(
                daten_codex.path(),
                FreigabeInhalt {
                    backend: "codex".into(),
                    access: "exec".into(),
                    ..inhalt(1)
                },
            )
            .is_ok()
        );
        let _ok = freigabe_ausstellen(daten.path(), inhalt(1)).unwrap();
        assert!(freigabe_ausstellen(daten.path(), inhalt(1)).is_err());
    }

    #[test]
    fn leseende_erreicht_nur_das_kind_ueber_stdin() {
        // Ein echtes Kind: stdin ist die Pipe, andere Deskriptoren erbt es nicht.
        let daten = neue_daten();
        let i = inhalt(1);
        let a = freigabe_ausstellen(daten.path(), i).unwrap();
        let mut kind = std::process::Command::new("/usr/bin/sh")
            .args(["-c", "head -n 1; ls /proc/$$/fd | tr '\\n' ' '"])
            .stdin(std::process::Stdio::from(a.kind_stdin))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut schreiber = a.schreiber;
        writeln!(schreiber, "Prompt nach der Nonce").unwrap();
        drop(schreiber);
        let aus = {
            use std::io::Read as _;
            let mut text = String::new();
            kind.stdout
                .take()
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            text
        };
        kind.wait().unwrap();
        assert!(aus.starts_with("grant "), "{aus}");
        let fds = aus.lines().last().unwrap();
        // 0 (stdin), 1 (stdout), 2 (stderr) und der fd von `ls` selbst; nichts darueber hinaus
        // ausser dem Verzeichnis-fd von ls.
        let anzahl = fds.split_whitespace().count();
        assert!(anzahl <= 5, "zu viele geerbte Deskriptoren: {fds}");
    }
}
