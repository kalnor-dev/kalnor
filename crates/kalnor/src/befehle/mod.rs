//! Umsetzung der Unterbefehle.

mod admin;
mod report;
mod run;
mod status;
#[cfg(test)]
mod tests;
mod workcopy;

pub(crate) use admin::kontingent_werte_text;
pub use admin::{local, provider, quota, settings, statusline, usage};
pub(crate) use report::{bericht_json, billing_modus, feld_summe, gemeldete_laufkosten};
pub use report::{dateien, exportieren, ordner_oeffnen, report};
pub use run::run;
pub(crate) use run::{MAX_BILD_ANHAENGE, claude_programm, live_aufraeumen};
pub use status::{approve, events, kill, recover, resolve, search, status};
pub(crate) use status::{
    ist_aufloesungszustand, ist_terminal_zustand, letzte_fehlerursache, letzter_assistent_text,
};
pub(crate) use workcopy::offene_aenderungen_anzahl;
pub use workcopy::{
    aenderungen, arbeitskopie_fuer_run_in_ledger, uebernehmen, verwerfen, worktree,
    worktree_fuer_run_in_ledger,
};

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kalnor_ledger::SqliteLedger;
use kalnor_protocol::RunId;
use kalnor_provider::sitzungs_verzeichnis;

use crate::backend::Backend;
use crate::fehler::Fehler;
use crate::konfig;

pub(crate) const LEASE_MS: u64 = 60_000;
pub(super) const KILL_FRIST: Duration = Duration::from_secs(30);
pub(super) const RECOVER_FRIST: Duration = Duration::from_secs(120);
pub(super) const STANDARD_MODELL: &str = "claude-haiku-5-5";
pub(super) const STANDARD_TIMEOUT: u64 = 1800;

/// Zeigt und prueft den Werkzeugkatalog.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck, wenn der Werkzeugkatalog nicht geladen, geprueft oder ausgegeben werden kann.
pub fn katalog(args: crate::cli::KatalogArgs) -> Result<i32, Fehler> {
    crate::katalog::ausfuehren(args.json, args.pruefen, args.abgleich)
}

/// Zeigt die gemeinsame Modellliste von Web und Terminal-Chat.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei unbekanntem Backend, Preistabellen-, Backend-Listen- oder Ausgabefehler.
pub fn modelle(args: crate::cli::ModelsArgs) -> Result<i32, Fehler> {
    use crate::terminal::{stdout_zeile, terminal_sicher_zeile};

    let backend = args
        .backend
        .as_deref()
        .map(|name| Backend::parsen(Some(name)))
        .transpose()?;
    let liste = crate::web::backend_liste_sync(&konfig::preise_geladen()?, backend)?;
    if args.json {
        stdout_zeile(serde_json::to_string_pretty(&liste)?)?;
        return Ok(0);
    }
    for (index, eintrag) in liste.iter().enumerate() {
        let name = eintrag["backend"].as_str().unwrap_or("?");
        let status = if eintrag["startable"].as_bool() == Some(true) {
            "startbereit"
        } else {
            eintrag["reason"].as_str().unwrap_or("nicht startbar")
        };
        let abstand = if index == 0 { "" } else { "\n" };
        if !stdout_zeile(format_args!(
            "{abstand}{} · {}",
            terminal_sicher_zeile(name),
            terminal_sicher_zeile(status)
        ))? {
            break;
        }
        let standard = eintrag["default_model"].as_str();
        let modelle = eintrag["models"].as_array().into_iter().flatten();
        for id in modelle.filter_map(|modell| modell["id"].as_str()) {
            let zusatz = if Some(id) == standard {
                "  (Standard)"
            } else {
                ""
            };
            if !stdout_zeile(format_args!("  {}{zusatz}", terminal_sicher_zeile(id)))? {
                return Ok(0);
            }
        }
    }
    Ok(0)
}

/// Schreibt fehlertolerant auf stderr; eine geschlossene Pipe darf nie panicken.
/// Die Meldungen enthalten auch Fremdtext (Fehler aus Hilfsprogrammen, Dateinamen,
/// Serverantworten): Steuerzeichen und Escape-Sequenzen werden entfernt, Folgezeilen
/// mehrzeiliger Meldungen eingerueckt (`terminal::meldung_sicher`).
pub(super) fn schreibe_stderr(text: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "{}",
        crate::terminal::meldung_sicher(text)
    );
}

/// Schreibt fehlertolerant auf stdout; eine geschlossene Pipe darf nie panicken.
/// Auf einem Terminal wird gefiltert (die Antwort stammt vom Modell); in einer Pipe
/// oder Datei bleibt der Text byte-genau erhalten, denn dort ist er Nutzlast.
pub(super) fn schreibe_stdout(text: &str) {
    use std::io::IsTerminal;
    let stdout = std::io::stdout();
    let _ = writeln!(stdout.lock(), "{}", stdout_text(text, stdout.is_terminal()));
}

/// Text fuer stdout: auf einem Terminal gefiltert, sonst unveraendert.
pub(super) fn stdout_text(text: &str, terminal: bool) -> std::borrow::Cow<'_, str> {
    if terminal {
        crate::terminal::terminal_sicher(text)
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Datenorte eines geoeffneten Datenverzeichnisses.
pub(crate) struct Daten {
    pub(crate) wurzel: PathBuf,
    pub(crate) ledger: Arc<SqliteLedger>,
    pid_dir: PathBuf,
    roh_dir: PathBuf,
    pub(crate) sitzungen_dir: PathBuf,
}

/// Oeffnet das Datenverzeichnis und legt Unterverzeichnisse an.
pub(crate) fn daten_oeffnen() -> Result<Daten, Fehler> {
    let wurzel = konfig::daten_verzeichnis()?;
    daten_oeffnen_unter(&wurzel)
}

/// Oeffnet ein Datenverzeichnis und stellt Nur-Owner-Rechte sicher.
pub(super) fn daten_oeffnen_unter(wurzel: &Path) -> Result<Daten, Fehler> {
    std::fs::create_dir_all(wurzel)?;
    let pid_dir = wurzel.join("pid");
    let roh_dir = wurzel.join("roh");
    let sitzungen_dir = sitzungs_verzeichnis(wurzel);
    std::fs::create_dir_all(&pid_dir)?;
    std::fs::create_dir_all(&roh_dir)?;
    std::fs::create_dir_all(&sitzungen_dir)?;
    verzeichnis_rechte(wurzel);
    verzeichnis_rechte(&pid_dir);
    verzeichnis_rechte(&roh_dir);
    verzeichnis_rechte(&sitzungen_dir);
    let ledger_pfad = wurzel.join("ledger.sqlite");
    let ledger = Arc::new(SqliteLedger::oeffnen(&ledger_pfad)?);
    datei_rechte(&ledger_pfad);
    Ok(Daten {
        wurzel: wurzel.to_path_buf(),
        ledger,
        pid_dir,
        roh_dir,
        sitzungen_dir,
    })
}

/// Oeffnet das Datenverzeichnis ausschliesslich lesend und legt nichts an.
pub(crate) fn daten_nur_lesen() -> Result<Daten, Fehler> {
    let wurzel = konfig::daten_verzeichnis()?;
    daten_nur_lesen_unter(&wurzel)
}

/// Oeffnet eine bestehende Datenbank lesend; fehlt sie, gibt es eine klare Meldung.
pub(super) fn daten_nur_lesen_unter(wurzel: &Path) -> Result<Daten, Fehler> {
    let ledger_pfad = wurzel.join("ledger.sqlite");
    let ledger = Arc::new(SqliteLedger::oeffnen_nur_lesen(&ledger_pfad)?);
    Ok(Daten {
        wurzel: wurzel.to_path_buf(),
        ledger,
        pid_dir: wurzel.join("pid"),
        roh_dir: wurzel.join("roh"),
        sitzungen_dir: sitzungs_verzeichnis(wurzel),
    })
}

/// Setzt ein Verzeichnis auf `0700`; schlaegt das fehl, wird gewarnt.
pub(super) fn verzeichnis_rechte(pfad: &Path) {
    if let Err(fehler) = std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o700)) {
        schreibe_stderr(&format!(
            "Warning: could not set mode 0700 on {}: {fehler}",
            crate::terminal::terminal_sicher_zeile(&pfad.display().to_string())
        ));
    }
}

/// Setzt eine Datei auf `0600`; schlaegt das fehl, wird gewarnt.
pub(super) fn datei_rechte(pfad: &Path) {
    if let Err(fehler) = std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o600)) {
        schreibe_stderr(&format!(
            "Warning: could not set mode 0600 on {}: {fehler}",
            crate::terminal::terminal_sicher_zeile(&pfad.display().to_string())
        ));
    }
}

/// Obergrenze des Prompts von stdin (`run --prompt-stdin`).
pub(super) const PROMPT_STDIN_MAX: u64 = 4 * 1024 * 1024;

/// Liest den Prompt von stdin (`run --prompt-stdin`); abschliessende
/// Zeilenenden fallen weg.
pub(crate) fn prompt_von_stdin() -> Result<String, Fehler> {
    use std::io::Read as _;
    let mut text = String::new();
    std::io::stdin()
        .lock()
        .take(PROMPT_STDIN_MAX + 1)
        .read_to_string(&mut text)
        .map_err(|fehler| Fehler::Bedienung(format!("run: stdin not readable: {fehler}")))?;
    if text.len() as u64 > PROMPT_STDIN_MAX {
        return Err(Fehler::Bedienung(
            "run: prompt from stdin exceeds 4 MiB".to_owned(),
        ));
    }
    Ok(text.trim_end_matches(['\n', '\r']).to_owned())
}

/// Fuehrt `kalnor report` aus.
pub(crate) fn jetzt_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |dauer| dauer.as_secs())
}

/// Parst eine Lauf-ID oder meldet einen Bedienfehler.
pub(super) fn parse_run_id(run: &str) -> Result<RunId, Fehler> {
    RunId::parse(run).map_err(|_| Fehler::Bedienung(format!("invalid run ID: {run}")))
}
