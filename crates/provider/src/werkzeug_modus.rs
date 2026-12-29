//! Versteckter Werkzeug-Modus des kalnor-Binarys.
//!
//! Liest JSON-Zeilen-Anfragen von stdin und antwortet je Zeile auf stdout.
//! Alle Pfade sind relativ zum Arbeitsverzeichnis; kanonisch geprueft, kein
//! Ausbruch per `..` oder Symlink. Das Netz ist im Aufrufer (Sandbox) aus.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, PipeReader, Read, Write, pipe};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::{Regex, RegexBuilder};
use rustix::process::{DumpableBehavior, Resource, Rlimit, getrlimit, setrlimit};

use crate::fehler::ProviderFehler;
use crate::geheimnisdatei::{GESPERRT_TEXT, ist_geheimnisdatei};
use crate::profil::Zugriff;
use crate::werkzeug::{
    DIAGNOSE_NETZ, INHALT_GRENZE, WerkzeugAnfrage, WerkzeugAntwort, befehl_timeout_s,
};

/// Name des Datei-Werkzeugs.
const DATEI_LESEN: &str = "read_file";
/// Name des Verzeichnis-Werkzeugs.
const VERZEICHNIS_LISTEN: &str = "list_directory";
/// Name des Such-Werkzeugs.
const SUCHEN: &str = "search";
/// Name des Datei-Such-Werkzeugs.
const DATEIEN_FINDEN: &str = "find_files";
/// Name des Struktur- und Symbolkarten-Werkzeugs.
const REPO_MAP: &str = "repo_map";
/// Name des Schreib-Werkzeugs.
const DATEI_SCHREIBEN: &str = "write_file";
/// Name des Ersetz-Werkzeugs.
const DATEI_ERSETZEN: &str = "replace_file";
/// Name des Befehls-Werkzeugs der Ausfuehren-Stufe.
const BEFEHL_AUSFUEHREN: &str = "execute_command";
/// Pfad des bwrap-Programms der inneren Sandbox (im Kind ueber `/usr` sichtbar).
const BWRAP: &str = "/usr/bin/bwrap";
/// Bytes vom Anfang und vom Ende der Befehlsausgabe, die das Modell sieht.
const AUSGABE_TEIL: usize = 32 * 1024;
/// So lange wartet das Kind nach dem Ende des Befehls auf den Rest der Ausgabe.
const AUSGABE_NACHLAUF: Duration = Duration::from_secs(3);
/// Hoechstzahl Prozesse im Kind und im Befehl (`RLIMIT_NPROC`).
const GRENZE_PROZESSE: u64 = 512;
/// Groesste Datei, die ein Prozess schreiben darf (`RLIMIT_FSIZE`, 2 GiB).
const GRENZE_DATEIGROESSE: u64 = 2 * 1024 * 1024 * 1024;
/// Hoechstzahl offener Dateien (`RLIMIT_NOFILE`).
const GRENZE_DATEIEN: u64 = 1024;
/// Exit-Code im Ledger, wenn ein Befehl die Frist ueberschreitet (wie `timeout(1)`).
const EXIT_FRIST: i64 = 124;
/// Obergrenze fuer die Suche innerhalb einer einzelnen Datei.
const SUCHE_DATEI_GRENZE: u64 = 4 * 1024 * 1024;
pub use crate::werkzeug::{MAX_LESE_ZEILEN, STANDARD_LESE_ZEILEN};
/// Hoechstzahl angezeigter Treffer fuer `search`.
pub const MAX_SUCH_TREFFER: usize = 100;
/// Hoechstzahl angezeigter Pfade fuer `find_files`.
pub const MAX_FIND_TREFFER: usize = 200;
/// Maximale Zeilenlaenge (Zeichen) pro Suchtreffer in `search`.
pub const MAX_SUCH_ZEILE_ZEICHEN: usize = 300;
/// Maximale Laenge eines Regex-Suchmusters in Bytes (Schutz vor Ueberlast).
pub const MAX_REGEX_MUSTER_BYTES: usize = 1024;
/// Maximale kompilierte Regex-Groesse in Bytes (Schutz vor Compile-DoS).
const REGEX_SIZE_LIMIT: usize = 1024 * 1024;
/// Maximale DFA-Groesse in Bytes.
const REGEX_DFA_SIZE_LIMIT: usize = 1024 * 1024;
/// Maximale Verschachtelungstiefe fuer Regex-Muster.
const REGEX_NEST_LIMIT: u32 = 64;
/// Verzeichnisse, die `search` und `find_files` standardmaessig ueberspringen,
/// sofern der Startpfad nicht explizit darin liegt.
const STANDARD_IGNORE: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".mypy_cache",
    ".pytest_cache",
];

/// Senkt eine Ressourcengrenze auf `wert`; ein bereits niedrigerer Wert bleibt.
fn grenze_senken(ressource: Resource, wert: u64) -> Result<(), ProviderFehler> {
    let alt = getrlimit(ressource);
    let niedriger = |alt: Option<u64>| Some(alt.map_or(wert, |alt| alt.min(wert)));
    setrlimit(
        ressource,
        Rlimit {
            current: niedriger(alt.current),
            maximum: niedriger(alt.maximum),
        },
    )
    .map_err(|fehler| ProviderFehler::Io(format!("Cannot set resource limit: {fehler}")))
}

/// Haertet das Kind selbst: nicht dumpbar (kein ptrace, keine lesbaren
/// `/proc/<pid>/...`-Eintraege fuer fremde Prozesse) und feste Grenzen, die
/// jeder Kindprozess erbt. Scheitert eine Massnahme, startet das Kind nicht.
fn kind_haerten() -> Result<(), ProviderFehler> {
    rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable)
        .map_err(|fehler| ProviderFehler::Io(format!("Cannot set non-dumpable flag: {fehler}")))?;
    grenze_senken(Resource::Nproc, GRENZE_PROZESSE)?;
    grenze_senken(Resource::Fsize, GRENZE_DATEIGROESSE)?;
    grenze_senken(Resource::Nofile, GRENZE_DATEIEN)?;
    // Keine Core-Dateien: ein Absturz soll Speicherinhalt nicht auf die Platte
    // schreiben (und `oben` nicht fuellen).
    grenze_senken(Resource::Core, 0)?;
    Ok(())
}

/// Liest zusaetzliche, nur lesend freigegebene Ordner aus `KALNOR_TOOL_READ_DIRS`.
fn lese_ordner_aus_umgebung() -> Vec<(PathBuf, bool)> {
    let Some(roh) = std::env::var_os("KALNOR_TOOL_READ_DIRS") else {
        return Vec::new();
    };
    let Some(text) = roh.to_str() else {
        return Vec::new();
    };
    let Ok(liste) = serde_json::from_str::<Vec<serde_json::Value>>(text) else {
        return Vec::new();
    };
    let mut ergebnis = Vec::new();
    for eintrag in liste {
        let Some(pfad_text) = eintrag.get("path").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let rekursiv = eintrag
            .get("recursive")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let pfad = Path::new(pfad_text);
        if !pfad.is_absolute() || pfad.components().any(|k| matches!(k, Component::ParentDir)) {
            continue;
        }
        let Ok(kanonisch) = fs::canonicalize(pfad) else {
            continue;
        };
        if kanonisch.is_dir() && !ergebnis.iter().any(|(p, _)| p == &kanonisch) {
            ergebnis.push((kanonisch, rekursiv));
        }
    }
    ergebnis
}

/// Fuehrt den Werkzeug-Modus bis EOF auf stdin aus.
///
/// # Errors
///
/// Liefert `ProviderFehler`, wenn die Prozesshaertung, die Bestimmung des
/// Arbeitsverzeichnisses oder die Ein-/Ausgabe auf stdin/stdout fehlschlaegt.
pub fn werkzeug_modus_ausfuehren(zugriff: Zugriff) -> Result<(), ProviderFehler> {
    kind_haerten()?;
    // Das Kind erbt die strenge umask 077 des Hauptprozesses (dessen eigene
    // Daten sind nur fuer den Besitzer). Projektdateien, die Werkzeuge und
    // Befehle hier anlegen, sollen die ueblichen Rechte bekommen (0644/0755).
    rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o022));
    let arbeitsverzeichnis =
        std::env::current_dir().map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    let basis = fs::canonicalize(&arbeitsverzeichnis)
        .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    let lese_ordner = lese_ordner_aus_umgebung();

    let eingabe = std::io::stdin();
    let ausgabe = std::io::stdout();
    let mut leser = BufReader::new(eingabe.lock());
    let mut schreiber = BufWriter::new(ausgabe.lock());
    let mut zeile = String::new();

    loop {
        zeile.clear();
        match leser.read_line(&mut zeile) {
            Ok(0) => break,
            Ok(_) => {}
            Err(fehler) => {
                return Err(ProviderFehler::Io(fehler.to_string()));
            }
        }
        let text = zeile.trim_end_matches(['\n', '\r']).trim();
        if text.is_empty() {
            continue;
        }
        let (id, mut antwort) = match serde_json::from_str::<WerkzeugAnfrage>(text) {
            Ok(anfrage) => (
                anfrage.id,
                werkzeug_ausfuehren_mit_leseordner(&basis, &lese_ordner, zugriff, &anfrage),
            ),
            Err(fehler) => (
                0,
                WerkzeugAntwort::fehler(format!("Invalid request: {fehler}")),
            ),
        };
        antwort.id = id;
        let mut antwort_text = antwort.als_zeile()?;
        antwort_text.push('\n');
        schreiber
            .write_all(antwort_text.as_bytes())
            .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
        schreiber
            .flush()
            .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod befehlstests {
    use super::{Kuerzer, befehl_ausfuehren};
    use crate::werkzeug::{WerkzeugAnfrage, WerkzeugAntwort};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn anfrage(befehl: &str, timeout_s: u64) -> WerkzeugAnfrage {
        let mut anfrage: WerkzeugAnfrage = serde_json::from_value(serde_json::json!({
            "tool": "execute_command",
            "path": ".",
            "command": befehl
        }))
        .unwrap();
        anfrage.timeout_s = Some(timeout_s);
        anfrage
    }

    /// Die Tests laufen auf dem Host, also ohne aeussere Sandbox: sie pruefen
    /// die innere Sandbox mit echtem bwrap und werden ohne bwrap uebersprungen.
    fn lauf(befehl: &str, timeout_s: u64) -> Option<(tempfile::TempDir, PathBuf, WerkzeugAntwort)> {
        if !Path::new("/usr/bin/bwrap").is_file() {
            eprintln!("/usr/bin/bwrap fehlt, Test uebersprungen");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let antwort = befehl_ausfuehren(&basis, &anfrage(befehl, timeout_s)).unwrap();
        Some((dir, basis, antwort))
    }

    #[test]
    fn befehl_ausfuehren_mischt_stdout_und_stderr_in_entstehungsreihenfolge() {
        let Some((_d, _b, antwort)) = lauf(
            "printf 'out1\\n'; printf 'err1\\n' >&2; printf 'out2\\n'; printf 'err2\\n' >&2",
            10,
        ) else {
            return;
        };
        assert!(antwort.ok);
        let (erste, ausgabe) = antwort.inhalt.split_once('\n').unwrap();
        assert!(erste.starts_with("exit=0 dauer="), "erste Zeile: {erste}");
        assert_eq!(ausgabe, "out1\nerr1\nout2\nerr2\n");
    }

    #[test]
    fn befehl_ausfuehren_meldet_timeout_statt_exitcode() {
        let Some((_d, _b, antwort)) = lauf("sleep 10", 1) else {
            return;
        };
        assert!(!antwort.ok, "Fristablauf ist ein Fehler-Ergebnis");
        assert_eq!(antwort.exit_code, Some(124));
        let erste = antwort.inhalt.lines().next().unwrap();
        assert!(
            erste.starts_with("exit=timeout dauer="),
            "erste Zeile: {erste}"
        );
    }

    #[test]
    fn frist_beenden_zaehlt_den_erfolg_an_der_grenze() {
        // Der Prozess ist schon fertig (Zombie), die Frist schlaegt trotzdem an.
        let mut fertig = std::process::Command::new("/usr/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let status = super::frist_beenden(&mut fertig).expect("Erfolg zaehlt");
        assert_eq!(status.code(), Some(0));
        // Ein noch laufender Prozess ist ein Fristablauf.
        let mut laeuft = std::process::Command::new("/usr/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert!(super::frist_beenden(&mut laeuft).is_none());
    }

    #[test]
    fn erfolg_innerhalb_der_frist_ist_kein_fehler() {
        let Some((_d, _b, antwort)) = lauf("echo fertig", 5) else {
            return;
        };
        assert!(antwort.ok);
        assert_eq!(antwort.exit_code, None);
        assert!(
            antwort.inhalt.starts_with("exit=0 dauer="),
            "{}",
            antwort.inhalt
        );
        assert!(antwort.inhalt.contains("fertig"));
    }

    #[test]
    fn fristablauf_liefert_nie_zugleich_ausgabe_eines_erfolgs() {
        let Some((_d, _b, antwort)) = lauf("sleep 30; echo fertig", 1) else {
            return;
        };
        assert!(!antwort.ok);
        assert_eq!(antwort.exit_code, Some(124));
        assert!(
            antwort.inhalt.starts_with("exit=timeout dauer="),
            "{}",
            antwort.inhalt
        );
        assert!(!antwort.inhalt.contains("fertig"));
    }

    #[test]
    fn exit_code_und_arbeitsordner_stimmen() {
        let Some((_d, basis, antwort)) = lauf("pwd; exit 7", 10) else {
            return;
        };
        assert!(!antwort.ok, "exit != 0 muss ok=false liefern");
        assert_eq!(antwort.exit_code, Some(7));
        assert!(antwort.inhalt.starts_with("exit=7 "), "{}", antwort.inhalt);
        assert!(
            antwort.inhalt.contains(&basis.display().to_string()),
            "{}",
            antwort.inhalt
        );
    }

    #[test]
    fn grosse_ausgabe_auf_stdout_wird_gekuerzt_statt_zu_haengen() {
        let Some((_d, _b, antwort)) = lauf("head -c 200000 /dev/zero | tr '\\0' 'a'", 20) else {
            return;
        };
        assert!(
            antwort.inhalt.starts_with("exit=0 "),
            "{}",
            &antwort.inhalt[..60]
        );
        assert!(antwort.inhalt.contains("bytes truncated"));
        assert!(antwort.inhalt.contains("134464 bytes truncated"));
        assert!(antwort.inhalt.len() < 70 * 1024);
    }

    #[test]
    fn grosse_ausgabe_auf_stderr_wird_gekuerzt_statt_zu_haengen() {
        let Some((_d, _b, antwort)) = lauf("head -c 200000 /dev/zero | tr '\\0' 'b' >&2", 20)
        else {
            return;
        };
        assert!(antwort.inhalt.starts_with("exit=0 "));
        assert!(antwort.inhalt.contains("bytes truncated"));
        assert!(antwort.inhalt.len() < 70 * 1024);
    }

    #[test]
    fn ende_der_ausgabe_bleibt_erhalten() {
        let Some((_d, _b, antwort)) = lauf(
            "head -c 300000 /dev/zero | tr '\\0' 'x'; printf ENDEMARKE",
            20,
        ) else {
            return;
        };
        assert!(antwort.inhalt.ends_with("ENDEMARKE"), "Ende fehlt");
    }

    #[test]
    fn ungueltiges_utf8_wird_ersetzt_statt_die_ausgabe_zu_verwerfen() {
        let Some((_d, _b, antwort)) = lauf("printf 'vor \\377\\376 nach'", 10) else {
            return;
        };
        assert!(antwort.inhalt.starts_with("exit=0 "));
        assert!(antwort.inhalt.contains("vor "), "{}", antwort.inhalt);
        assert!(antwort.inhalt.contains(" nach"), "{}", antwort.inhalt);
        assert!(antwort.inhalt.contains('\u{fffd}'), "{}", antwort.inhalt);
    }

    #[test]
    fn befehl_sieht_den_aufrufer_nicht_und_kann_keine_fremde_zeile_schreiben() {
        let pid = std::process::id();
        let skript = format!(
            "ls /proc/{pid}/fd 2>&1; echo FALSCH > /proc/{pid}/fd/1 2>&1; \
             echo PROZESSE=$(ls /proc | grep -c '^[0-9]'); echo EINS=$(cat /proc/1/comm)"
        );
        let Some((_d, _b, antwort)) = lauf(&skript, 10) else {
            return;
        };
        let t = &antwort.inhalt;
        assert!(t.contains("PROZESSE="), "{t}");
        let anzahl: usize = t
            .split("PROZESSE=")
            .nth(1)
            .and_then(|r| r.lines().next())
            .and_then(|z| z.trim().parse().ok())
            .unwrap();
        assert!(anzahl <= 8, "zu viele sichtbare Prozesse ({anzahl}): {t}");
        assert!(t.contains("bwrap") || t.contains("EINS="), "{t}");
        assert!(
            t.contains("No such file") || t.contains("Datei oder Verzeichnis"),
            "Aufrufer-fd sichtbar: {t}"
        );
        assert!(!t.lines().any(|z| z.trim() == "1"), "{t}");
    }

    #[test]
    fn abgekoppelter_enkel_ueberlebt_den_fristablauf_nicht() {
        if !Path::new("/usr/bin/bwrap").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let antwort = befehl_ausfuehren(
            &basis,
            &anfrage(
                "setsid sh -c 'while :; do echo x >> schlag.txt; sleep 0.1; done' & sleep 30",
                1,
            ),
        )
        .unwrap();
        assert!(
            antwort.inhalt.starts_with("exit=timeout"),
            "{}",
            antwort.inhalt
        );
        let groesse = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let datei = basis.join("schlag.txt");
        std::thread::sleep(Duration::from_millis(300));
        let vorher = groesse(&datei);
        assert!(vorher > 0, "Enkel hat nie geschrieben");
        std::thread::sleep(std::time::Duration::from_millis(1000));
        assert_eq!(vorher, groesse(&datei), "Enkel lebt nach der Frist weiter");
    }

    #[test]
    fn enkel_endet_auch_wenn_der_befehl_selbst_endet() {
        if !Path::new("/usr/bin/bwrap").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let antwort = befehl_ausfuehren(
            &basis,
            &anfrage(
                "setsid sh -c 'while :; do echo x >> schlag.txt; sleep 0.1; done' & sleep 0.5; exit 0",
                10,
            ),
        )
        .unwrap();
        assert!(antwort.inhalt.starts_with("exit=0 "), "{}", antwort.inhalt);
        let groesse = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let datei = basis.join("schlag.txt");
        std::thread::sleep(Duration::from_millis(300));
        let vorher = groesse(&datei);
        std::thread::sleep(std::time::Duration::from_millis(1000));
        assert_eq!(vorher, groesse(&datei), "Hintergrundprozess lebt weiter");
    }

    #[test]
    fn befehl_kann_keine_user_namespaces_anlegen() {
        if !Path::new("/usr/bin/unshare").is_file() {
            return;
        }
        let Some((_d, _b, antwort)) = lauf("unshare -Ur id -u; echo rc=$?", 10) else {
            return;
        };
        assert!(!antwort.inhalt.contains("rc=0"), "{}", antwort.inhalt);
        assert!(antwort.inhalt.contains("rc="), "{}", antwort.inhalt);
    }

    #[test]
    fn kuerzer_behaelt_anfang_und_ende_und_zaehlt_die_mitte() {
        let mut k = Kuerzer::neu();
        for _ in 0..10 {
            k.aufnehmen(&[b'a'; 10_000]);
        }
        k.aufnehmen(b"ENDE");
        let t = k.text();
        assert!(t.starts_with("aaaa"));
        assert!(t.ends_with("ENDE"));
        assert!(t.contains("bytes truncated"));
        let kopf = 32 * 1024;
        let erwartet = 100_004 - 2 * kopf;
        assert!(
            t.contains(&format!("[{erwartet} bytes truncated]")),
            "{t:.200}"
        );
    }

    #[test]
    fn kuerzer_laesst_kurze_ausgabe_unveraendert() {
        let mut k = Kuerzer::neu();
        k.aufnehmen(b"hallo ");
        k.aufnehmen(b"welt");
        assert_eq!(k.text(), "hallo welt");
    }
}

#[cfg(test)]
fn werkzeug_ausfuehren(
    basis: &Path,
    zugriff: Zugriff,
    anfrage: &WerkzeugAnfrage,
) -> WerkzeugAntwort {
    werkzeug_ausfuehren_mit_leseordner(basis, &[], zugriff, anfrage)
}

fn werkzeug_ausfuehren_mit_leseordner(
    basis: &Path,
    lese_ordner: &[(PathBuf, bool)],
    zugriff: Zugriff,
    anfrage: &WerkzeugAnfrage,
) -> WerkzeugAntwort {
    let ergebnis = match anfrage.werkzeug.as_str() {
        DATEI_LESEN => datei_lesen_mit_leseordner(basis, lese_ordner, anfrage),
        VERZEICHNIS_LISTEN => verzeichnis_listen_mit_leseordner(basis, lese_ordner, anfrage),
        SUCHEN => suchen_mit_leseordner(basis, lese_ordner, anfrage),
        DATEIEN_FINDEN => dateien_finden_mit_leseordner(basis, lese_ordner, anfrage),
        REPO_MAP => crate::repo_map::ausfuehren(basis, anfrage),
        DATEI_SCHREIBEN if zugriff.schreibt() => datei_schreiben(basis, anfrage, zugriff),
        DATEI_ERSETZEN if zugriff.schreibt() => datei_ersetzen(basis, anfrage, zugriff),
        BEFEHL_AUSFUEHREN if zugriff.fuehrt_aus() => befehl_ausfuehren(basis, anfrage),
        DATEI_SCHREIBEN | DATEI_ERSETZEN | BEFEHL_AUSFUEHREN => {
            Err("tool is not available at this access level".to_owned())
        }
        DIAGNOSE_NETZ => netz_diagnose(),
        anderer => Err(format!("unknown tool: {anderer}")),
    };
    match ergebnis {
        Ok(mut antwort) => {
            antwort.begrenzen();
            antwort
        }
        Err(fehler) => WerkzeugAntwort::fehler(fehler),
    }
}

/// Ziel eines geprueften Lesepfads: entweder im Arbeitsverzeichnis oder in einem
/// zusaetzlichen Leseordner (mit dessen Rekursionsflag).
struct LeseZiel {
    pfad: PathBuf,
    wurzel: PathBuf,
    rekursiv: bool,
}

/// Prueft einen relativen Pfad im Arbeitsverzeichnis oder (nur wenn `lese_ordner`
/// nicht leer ist) einen absoluten Pfad innerhalb eines freigegebenen Leseordners.
fn sicherer_lesepfad(
    basis: &Path,
    lese_ordner: &[(PathBuf, bool)],
    pfad_text: &str,
) -> Result<LeseZiel, String> {
    if pfad_text.is_empty() {
        return Err("path missing".to_owned());
    }
    let pfad = Path::new(pfad_text);
    if !pfad.is_absolute() {
        let ziel = sicherer_pfad(basis, pfad_text)?;
        return Ok(LeseZiel {
            pfad: ziel,
            wurzel: basis.to_path_buf(),
            rekursiv: true,
        });
    }
    if lese_ordner.is_empty() {
        return Err("path must be relative to the working directory".to_owned());
    }
    if pfad
        .components()
        .any(|komponente| komponente == Component::ParentDir)
    {
        return Err("path must not contain a .. component".to_owned());
    }
    let kanonisch =
        fs::canonicalize(pfad).map_err(|fehler| format!("path not readable: {fehler}"))?;
    if kanonisch.starts_with(basis) {
        return Ok(LeseZiel {
            pfad: kanonisch,
            wurzel: basis.to_path_buf(),
            rekursiv: true,
        });
    }
    for (wurzel, rekursiv) in lese_ordner {
        if *rekursiv {
            if kanonisch.starts_with(wurzel) {
                return Ok(LeseZiel {
                    pfad: kanonisch,
                    wurzel: wurzel.clone(),
                    rekursiv: true,
                });
            }
        } else if kanonisch == *wurzel
            || (kanonisch.parent() == Some(wurzel.as_path()) && !kanonisch.is_dir())
        {
            return Ok(LeseZiel {
                pfad: kanonisch,
                wurzel: wurzel.clone(),
                rekursiv: false,
            });
        }
    }
    Err("path leaves the working directory".to_owned())
}

/// Liefert den kanonischen Zielpfad oder eine Fehlermeldung.
fn sicherer_pfad(basis: &Path, relativ: &str) -> Result<PathBuf, String> {
    if relativ.is_empty() {
        return Err("path missing".to_owned());
    }
    let pfad = Path::new(relativ);
    if pfad.is_absolute() {
        return Err("path must be relative to the working directory".to_owned());
    }
    if pfad
        .components()
        .any(|komponente| komponente == Component::ParentDir)
    {
        return Err("path must not contain a .. component".to_owned());
    }
    let ungeprueft = basis.join(pfad);
    let kanonisch =
        fs::canonicalize(&ungeprueft).map_err(|fehler| format!("path not readable: {fehler}"))?;
    if !kanonisch.starts_with(basis) {
        return Err("path leaves the working directory".to_owned());
    }
    Ok(kanonisch)
}

/// Liefert den Schreibzielpfad oder eine Fehlermeldung. Erlaubt sind Pfade
/// innerhalb des Arbeitsordners ohne `..`; ein Bestandteil `.git` ist immer
/// gesperrt. Punkt-Verzeichnisse auf oberster Ebene sind nicht mehr pauschal
/// gesperrt (Arbeitskopie und Uebernahme-Regeln schuetzen).
fn sicherer_schreibpfad(basis: &Path, relativ: &str) -> Result<PathBuf, String> {
    if relativ.is_empty() {
        return Err("path missing".to_owned());
    }
    let pfad = Path::new(relativ);
    if pfad.is_absolute() {
        return Err("path must be relative to the working directory".to_owned());
    }
    let mut hat_komponente = false;
    for komponente in pfad.components() {
        match komponente {
            Component::Normal(name) => {
                hat_komponente = true;
                if name == ".git" {
                    return Err("path must not contain a .git component".to_owned());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("path must not contain a .. component".to_owned());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err("path must be relative to the working directory".to_owned());
            }
        }
    }
    if !hat_komponente {
        return Err("path missing".to_owned());
    }
    let ungeprueft = basis.join(pfad);
    // Der tiefste existierende Vorfahr wird kanonisiert; darunter darf nichts
    // existieren, also kann auch kein Symlink aus dem Arbeitsverzeichnis
    // hinausfuehren, bevor die fehlenden Ordner neu angelegt werden.
    let mut existierender = ungeprueft.as_path();
    loop {
        // `symlink_metadata` sieht auch Symlinks ins Leere; `exists` wuerde
        // solche Symlinks ueberspringen und den Pfad ungeprueft freigeben.
        if fs::symlink_metadata(existierender).is_ok() {
            break;
        }
        match existierender.parent() {
            Some(eltern) => existierender = eltern,
            None => return Err("path cannot be resolved".to_owned()),
        }
    }
    let kanonisch =
        fs::canonicalize(existierender).map_err(|fehler| format!("path not readable: {fehler}"))?;
    if !kanonisch.starts_with(basis) {
        return Err("path leaves the working directory".to_owned());
    }
    Ok(ungeprueft)
}

/// Legt eine Datei an oder ueberschreibt sie; Elternordner werden angelegt.
fn datei_schreiben(
    basis: &Path,
    anfrage: &WerkzeugAnfrage,
    zugriff: Zugriff,
) -> Result<WerkzeugAntwort, String> {
    let inhalt = anfrage.inhalt.as_deref().ok_or("content missing")?;
    if inhalt.len() > INHALT_GRENZE {
        return Err("content exceeds 1 MiB".to_owned());
    }
    let pfad = sicherer_schreibpfad(basis, &anfrage.pfad)?;
    if schreibziel_gesperrt(basis, anfrage, &pfad) {
        return Err(GESPERRT_TEXT.to_owned());
    }
    if let Some(eltern) = pfad.parent()
        && !eltern.as_os_str().is_empty()
    {
        fs::create_dir_all(eltern)
            .map_err(|fehler| format!("cannot create parent directory: {fehler}"))?;
    }
    if pfad.exists() && pfad.is_dir() {
        return Err("target is a directory".to_owned());
    }
    let mut datei = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&pfad)
        .map_err(|fehler| format!("file not writable: {fehler}"))?;
    datei
        .write_all(inhalt.as_bytes())
        .map_err(|fehler| format!("file not writable: {fehler}"))?;
    datei
        .flush()
        .map_err(|fehler| format!("file not writable: {fehler}"))?;
    let mut meldung = format!("file written: {} ({} bytes)", anfrage.pfad, inhalt.len());
    if let Some(warnung) = nachpruefung_syntax(basis, &anfrage.pfad, inhalt, zugriff) {
        meldung.push_str(&warnung);
    }
    Ok(WerkzeugAntwort::erfolg(meldung))
}

/// Ersetzt `alt` durch `neu`; `alt` muss genau einmal vorkommen.
fn datei_ersetzen(
    basis: &Path,
    anfrage: &WerkzeugAnfrage,
    zugriff: Zugriff,
) -> Result<WerkzeugAntwort, String> {
    let alt = anfrage.alt.as_deref().ok_or("old missing")?;
    let neu = anfrage.neu.as_deref().ok_or("new missing")?;
    if neu.len() > INHALT_GRENZE {
        return Err("new exceeds 1 MiB".to_owned());
    }
    let pfad = sicherer_schreibpfad(basis, &anfrage.pfad)?;
    if schreibziel_gesperrt(basis, anfrage, &pfad) {
        return Err(GESPERRT_TEXT.to_owned());
    }
    if !pfad.is_file() {
        return Err("target is not a file".to_owned());
    }
    let daten = fs::read(&pfad).map_err(|fehler| format!("file not readable: {fehler}"))?;
    if daten.len() > INHALT_GRENZE {
        return Err("file exceeds 1 MiB".to_owned());
    }
    let text = String::from_utf8(daten).map_err(|_| "file is not UTF-8 text".to_owned())?;
    let treffer = text.matches(alt).count();
    if treffer == 0 {
        return Err(diagnostik_ohne_treffer(&text, alt));
    }
    if treffer > 1 {
        let zeilen: Vec<String> = text
            .match_indices(alt)
            .take(5)
            .map(|(pos, _)| {
                let zeile = 1 + text[..pos].bytes().filter(|&b| b == b'\n').count();
                zeile.to_string()
            })
            .collect();
        return Err(format!(
            "old matches multiple times ({treffer}x, e.g. from line {}): provide more surrounding context in old",
            zeilen.join(", ")
        ));
    }
    let ersetzt = text.replacen(alt, neu, 1);
    fs::write(&pfad, &ersetzt).map_err(|fehler| format!("file not writable: {fehler}"))?;
    let mut meldung = format!("file replaced: {}", anfrage.pfad);
    if let Some(warnung) = nachpruefung_syntax(basis, &anfrage.pfad, &ersetzt, zugriff) {
        meldung.push_str(&warnung);
    }
    Ok(WerkzeugAntwort::erfolg(meldung))
}

/// Optional bounded post-edit syntax check. Emits 0 bytes when valid or unsupported.
fn nachpruefung_syntax(
    basis: &Path,
    relativ: &str,
    inhalt: &str,
    zugriff: Zugriff,
) -> Option<String> {
    let endung = Path::new(relativ)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_ascii_lowercase)?;
    if endung == "json" {
        return serde_json::from_str::<serde_json::Value>(inhalt)
            .err()
            .map(|err| format!("\n[Syntax check warning: invalid JSON in {relativ}: {err}]"));
    }
    if !zugriff.fuehrt_aus() || !Path::new(BWRAP).is_file() {
        return None;
    }
    let (programm, args): (&str, Vec<&str>) = match endung.as_str() {
        "py" if Path::new("/usr/bin/python3").is_file() => (
            "/usr/bin/python3",
            vec![
                "-B",
                "-c",
                "import ast, sys\ntry:\n ast.parse(open(sys.argv[1], encoding='utf-8').read(), sys.argv[1])\nexcept SyntaxError as e:\n print(f'SyntaxError: {e.msg} (line {e.lineno})', file=sys.stderr)\n sys.exit(1)\n",
                relativ,
            ],
        ),
        "js" | "mjs" | "cjs" if Path::new("/usr/bin/node").is_file() => {
            ("/usr/bin/node", vec!["--check", "--", relativ])
        }
        _ => return None,
    };
    let ausgabe = sandbox_syntax_lauf(basis, programm, &args)?;
    let auszug = begrenze_syntax_warnung(&ausgabe);
    if auszug.is_empty() {
        return None;
    }
    Some(format!("\n[Syntax check warning ({relativ}):\n{auszug}]"))
}

fn begrenze_syntax_warnung(text: &str) -> String {
    let zeilen: String = text.trim().lines().take(5).collect::<Vec<_>>().join("\n");
    if zeilen.chars().count() <= 400 {
        return zeilen;
    }
    let mut gekuerzt = String::new();
    for (idx, ch) in zeilen.chars().enumerate() {
        if idx >= 400 {
            gekuerzt.push_str("...");
            break;
        }
        gekuerzt.push(ch);
    }
    gekuerzt
}

/// Runs a fixed syntax-checker binary directly inside the inner bwrap sandbox
/// without a shell, enforcing a strict 3-second timeout.
fn sandbox_syntax_lauf(basis: &Path, programm: &str, args: &[&str]) -> Option<String> {
    let (leser, schreiber) = pipe().ok()?;
    let schreiber_stderr = schreiber.try_clone().ok()?;
    let mut aufruf = Command::new(BWRAP);
    aufruf
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--dev-bind",
            "/",
            "/",
            "--proc",
            "/proc",
        ])
        .arg("--chdir")
        .arg(basis)
        .args(["--", programm])
        .args(args)
        .current_dir(basis)
        .stdin(Stdio::null())
        .stdout(Stdio::from(schreiber))
        .stderr(Stdio::from(schreiber_stderr));
    let mut kind = aufruf.spawn().ok()?;
    let kuerzer = Arc::new(Mutex::new(Kuerzer::neu()));
    let lese_faden = {
        let ziel = Arc::clone(&kuerzer);
        std::thread::spawn(move || lese_in_kuerzer(leser, ziel))
    };
    let start = Instant::now();
    let timeout = Duration::from_secs(3);
    let status = loop {
        if let Some(status) = kind.try_wait().ok()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            break frist_beenden(&mut kind);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let ende = Instant::now() + Duration::from_secs(1);
    while !lese_faden.is_finished() && Instant::now() < ende {
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = status?;
    if status.success() {
        return None;
    }
    kuerzer.lock().ok().map(|k| k.text())
}

fn normalisiere_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn kuerze_vorschau(text: &str, max_zeichen: usize) -> String {
    let mut gekuerzt = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_zeichen {
            gekuerzt.push_str("...");
            break;
        }
        gekuerzt.push(ch);
    }
    gekuerzt
}

fn diagnostik_ohne_treffer(text: &str, alt: &str) -> String {
    let ziel_roh = alt.lines().map(str::trim).find(|z| !z.is_empty());
    let mut kandidaten = Vec::new();
    if let Some(ziel) = ziel_roh {
        let ziel_norm = normalisiere_whitespace(ziel);
        if ziel_norm.chars().count() >= 3 {
            for (idx, zeile) in text.lines().enumerate() {
                let norm = normalisiere_whitespace(zeile);
                if norm == ziel_norm || norm.contains(&ziel_norm) {
                    let vorschau = kuerze_vorschau(zeile.trim(), 100);
                    kandidaten.push(format!("Z.{}: {vorschau}", idx + 1));
                    if kandidaten.len() >= 3 {
                        break;
                    }
                }
            }
        }
    }
    if kandidaten.is_empty() {
        "old not found\nUse read_file with line_numbers=true to inspect the exact lines.".to_owned()
    } else {
        format!(
            "old not found\nPossible nearby lines (whitespace-tolerant):\n{}",
            kandidaten.join("\n")
        )
    }
}

/// Versteckte Netz-Diagnose fuer Integrationstests: listet die im
/// Sandbox-Kind sichtbaren Schnittstellen aus `/proc/net/dev`. Ohne
/// `--share-net` ist das nur `lo`.
fn netz_diagnose() -> Result<WerkzeugAntwort, String> {
    let text = fs::read_to_string("/proc/net/dev")
        .map_err(|fehler| format!("network diagnostics not readable: {fehler}"))?;
    let mut schnittstellen: Vec<String> = text
        .lines()
        .filter_map(|zeile| {
            let zeile = zeile.trim();
            let (name, _) = zeile.split_once(':')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(name.to_owned())
        })
        .collect();
    schnittstellen.sort();
    schnittstellen.dedup();
    Ok(WerkzeugAntwort::erfolg(schnittstellen.join("\n")))
}

/// Baut den Aufruf der inneren Sandbox: ein zweites bwrap innerhalb des
/// Kinds mit eigenem User- und PID-Namespace und frischem `/proc`. Der Befehl
/// sieht damit weder das Kind noch dessen Deskriptoren (`/proc/<pid>/fd`);
/// stirbt der Namespace, sterben auch abgekoppelte Enkel (`setsid`).
/// `--disable-userns` sperrt weitere User-Namespaces im Befehl. Die Sicht
/// bleibt die des Kinds (`/` wird auf `/` gebunden, schreibbar ist nur, was
/// schon schreibbar war): kein zusaetzliches Recht. Die Ressourcengrenzen
/// erbt der Befehl vom Kind (`kind_haerten`).
fn innerer_befehl(basis: &Path, befehl: &str) -> Command {
    let mut aufruf = Command::new(BWRAP);
    aufruf
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--dev-bind",
            "/",
            "/",
            "--proc",
            "/proc",
        ])
        .arg("--chdir")
        .arg(basis)
        .args(["--", "/usr/bin/sh", "-c"])
        .arg(befehl)
        .current_dir(basis);
    aufruf
}

/// Sammelt Befehlsausgabe waehrend der Laufzeit: die ersten und die letzten
/// `AUSGABE_TEIL` Bytes, dazwischen nur ein Zaehler.
struct Kuerzer {
    kopf: Vec<u8>,
    rest: Vec<u8>,
    verworfen: u64,
}

impl Kuerzer {
    fn neu() -> Kuerzer {
        Kuerzer {
            kopf: Vec::new(),
            rest: Vec::new(),
            verworfen: 0,
        }
    }

    fn aufnehmen(&mut self, bytes: &[u8]) {
        let frei = AUSGABE_TEIL - self.kopf.len();
        let (vorn, hinten) = bytes.split_at(frei.min(bytes.len()));
        self.kopf.extend_from_slice(vorn);
        self.rest.extend_from_slice(hinten);
        if self.rest.len() > 2 * AUSGABE_TEIL {
            let weg = self.rest.len() - AUSGABE_TEIL;
            self.rest.drain(..weg);
            self.verworfen += weg as u64;
        }
    }

    /// Text aus Anfang und Ende; ungueltiges UTF-8 wird ersetzt.
    fn text(&self) -> String {
        let mut rest = self.rest.as_slice();
        let mut verworfen = self.verworfen;
        if rest.len() > AUSGABE_TEIL {
            let weg = rest.len() - AUSGABE_TEIL;
            verworfen += weg as u64;
            rest = &rest[weg..];
        }
        let mut text = String::from_utf8_lossy(&self.kopf).into_owned();
        if verworfen > 0 {
            text.push_str(&format!("\n...[{verworfen} bytes truncated]...\n"));
        }
        text.push_str(&String::from_utf8_lossy(rest));
        text
    }
}

fn lese_in_kuerzer(mut leser: PipeReader, ziel: Arc<Mutex<Kuerzer>>) {
    let mut puffer = [0_u8; 16 * 1024];
    loop {
        match leser.read(&mut puffer) {
            Ok(0) => break,
            Ok(anzahl) => {
                if let Ok(mut kuerzer) = ziel.lock() {
                    kuerzer.aufnehmen(&puffer[..anzahl]);
                }
            }
            Err(fehler) if fehler.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

/// Beendet den Prozess nach Fristablauf. Hat er sich in genau diesem Augenblick
/// von selbst beendet, liefert `wait` seinen echten Exit-Status (kein Signal):
/// dann zaehlt das Ergebnis des Befehls und es wird `Some` geliefert. `None`
/// bedeutet: Der Prozess lief noch und wurde von uns beendet (Fristablauf).
fn frist_beenden(kind: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let _ = kind.kill();
    let status = kind.wait().ok();
    status.filter(|status| status.code().is_some())
}

/// Fuehrt einen Befehl ueber `/usr/bin/sh -c` in der inneren Sandbox aus.
/// stdout und stderr teilen sich eine Pipe (Reihenfolge des Entstehens) und
/// werden waehrend der Laufzeit gelesen; das Modell sieht Anfang und Ende
/// (je 32 KiB). Bei Fristablauf wird der innere bwrap beendet; damit endet der
/// ganze Namespace samt abgekoppelter Enkel.
fn befehl_ausfuehren(basis: &Path, anfrage: &WerkzeugAnfrage) -> Result<WerkzeugAntwort, String> {
    let befehl = anfrage.befehl.as_deref().unwrap_or_default();
    if befehl.trim().is_empty() {
        return Err("command missing".to_owned());
    }
    let timeout_s = befehl_timeout_s(anfrage.timeout_s);
    let start = Instant::now();
    let (leser, schreiber) =
        pipe().map_err(|fehler| format!("cannot create output pipe: {fehler}"))?;
    let schreiber_stderr = schreiber
        .try_clone()
        .map_err(|fehler| format!("cannot duplicate output pipe: {fehler}"))?;
    // Der Command (und mit ihm die Schreibenden der Pipe im Kind) wird am Ende
    // dieser Anweisung freigegeben, sonst kaeme nie ein EOF.
    let mut kind = innerer_befehl(basis, befehl)
        .stdin(Stdio::null())
        .stdout(Stdio::from(schreiber))
        .stderr(Stdio::from(schreiber_stderr))
        .spawn()
        .map_err(|fehler| format!("cannot start inner sandbox ({BWRAP}): {fehler}"))?;

    let kuerzer = Arc::new(Mutex::new(Kuerzer::neu()));
    let lese_faden = {
        let ziel = Arc::clone(&kuerzer);
        std::thread::spawn(move || lese_in_kuerzer(leser, ziel))
    };

    let timeout = Duration::from_secs(timeout_s);
    let status = loop {
        if let Some(status) = kind
            .try_wait()
            .map_err(|fehler| format!("command status not readable: {fehler}"))?
        {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            // Der Tod des inneren bwrap reisst (--die-with-parent) dessen
            // PID-1 und damit den ganzen Namespace mit.
            break frist_beenden(&mut kind);
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Rest der Ausgabe einsammeln; haelt trotzdem ein Prozess die Pipe offen,
    // wird nicht ewig gewartet.
    let ende = Instant::now() + AUSGABE_NACHLAUF;
    while !lese_faden.is_finished() && Instant::now() < ende {
        std::thread::sleep(Duration::from_millis(10));
    }
    let ausgabe = match kuerzer.lock() {
        Ok(kuerzer) => kuerzer.text(),
        Err(_) => String::new(),
    };
    let Some(status) = status else {
        // Fristablauf ist ein Fehler-Ergebnis mit dem ueblichen Exit-Code 124.
        let mut antwort = WerkzeugAntwort::fehler(format!(
            "exit=timeout dauer={}ms\n{}",
            start.elapsed().as_millis(),
            ausgabe
        ));
        antwort.exit_code = Some(EXIT_FRIST);
        return Ok(antwort);
    };
    let code = status.code().unwrap_or(-1);
    let text = format!(
        "exit={} dauer={}ms\n{}",
        code,
        start.elapsed().as_millis(),
        ausgabe
    );
    if code == 0 {
        Ok(WerkzeugAntwort::erfolg(text))
    } else {
        let mut antwort = WerkzeugAntwort::fehler(text);
        antwort.exit_code = Some(i64::from(code));
        Ok(antwort)
    }
}

fn gesperrt(basis: &Path, angefragt: &str, aufgeloest: &Path) -> bool {
    ist_geheimnisdatei(Path::new(angefragt))
        || ist_geheimnisdatei(aufgeloest.strip_prefix(basis).unwrap_or(aufgeloest))
}

/// Bestehende Geheimnisdatei (auch ueber Symlink) als Schreibziel gesperrt?
/// Sonst waere `replace_file` ein Orakel fuer den Inhalt.
fn schreibziel_gesperrt(basis: &Path, anfrage: &WerkzeugAnfrage, pfad: &Path) -> bool {
    if anfrage.geheimnisdateien_frei || !pfad.exists() {
        return false;
    }
    let aufgeloest = fs::canonicalize(pfad).unwrap_or_else(|_| pfad.to_path_buf());
    gesperrt(basis, &anfrage.pfad, pfad) || gesperrt(basis, "", &aufgeloest)
}

#[cfg(test)]
fn datei_lesen(basis: &Path, anfrage: &WerkzeugAnfrage) -> Result<WerkzeugAntwort, String> {
    datei_lesen_mit_leseordner(basis, &[], anfrage)
}

fn datei_lesen_mit_leseordner(
    basis: &Path,
    lese_ordner: &[(PathBuf, bool)],
    anfrage: &WerkzeugAnfrage,
) -> Result<WerkzeugAntwort, String> {
    let ziel = sicherer_lesepfad(basis, lese_ordner, &anfrage.pfad)?;
    let pfad = ziel.pfad;
    if !anfrage.geheimnisdateien_frei && gesperrt(&ziel.wurzel, &anfrage.pfad, &pfad) {
        return Err(GESPERRT_TEXT.to_owned());
    }
    if !pfad.is_file() {
        return Err("target is not a file".to_owned());
    }
    let daten = fs::read(&pfad).map_err(|fehler| format!("file not readable: {fehler}"))?;
    let text = String::from_utf8_lossy(&daten);
    // offset und limit zaehlen Zeilen (so verstehen Modelle sie), nicht Bytes;
    // Zeilenenden bleiben erhalten, UTF-8 wird nie mitten im Zeichen geteilt.
    let offset = usize::try_from(anfrage.offset.unwrap_or(0))
        .map_err(|_| "offset is too large".to_owned())?;
    let (limit_u64, automatisch_begrenzt) = match anfrage.limit {
        Some(0) => return Err("limit must be at least 1".to_owned()),
        Some(limit) if limit > MAX_LESE_ZEILEN => (MAX_LESE_ZEILEN, true),
        Some(limit) => (limit, false),
        None => (STANDARD_LESE_ZEILEN, true),
    };
    let limit = usize::try_from(limit_u64).map_err(|_| "limit is too large".to_owned())?;
    let mit_zeilennummern = anfrage.line_numbers.unwrap_or(false);
    let mut gesamt = 0_usize;
    let mut gelesen = 0_usize;
    let mut auszug = String::new();
    for (index, zeile) in text.split_inclusive('\n').enumerate() {
        gesamt += 1;
        if index >= offset && gelesen < limit {
            if mit_zeilennummern {
                auszug.push_str(&format!("{:>4} | {}", index + 1, zeile));
            } else {
                auszug.push_str(zeile);
            }
            gelesen += 1;
        }
    }
    let ende = offset.saturating_add(gelesen);
    if automatisch_begrenzt && ende < gesamt {
        let start = offset.saturating_add(1);
        auszug.push_str(&format!(
            "\n[... lines {start}..{ende} of {gesamt} shown; use offset={ende} and limit for more sections]"
        ));
    }
    Ok(WerkzeugAntwort::erfolg(auszug))
}

#[cfg(test)]
fn verzeichnis_listen(basis: &Path, anfrage: &WerkzeugAnfrage) -> Result<WerkzeugAntwort, String> {
    verzeichnis_listen_mit_leseordner(basis, &[], anfrage)
}

fn verzeichnis_listen_mit_leseordner(
    basis: &Path,
    lese_ordner: &[(PathBuf, bool)],
    anfrage: &WerkzeugAnfrage,
) -> Result<WerkzeugAntwort, String> {
    let ziel = sicherer_lesepfad(basis, lese_ordner, &anfrage.pfad)?;
    let pfad = ziel.pfad;
    if !pfad.is_dir() {
        return Err("target is not a directory".to_owned());
    }
    let mut eintraege = Vec::new();
    for eintrag in
        fs::read_dir(&pfad).map_err(|fehler| format!("directory not readable: {fehler}"))?
    {
        let eintrag = eintrag.map_err(|fehler| format!("entry not readable: {fehler}"))?;
        if !ziel.rekursiv && eintrag.file_type().is_ok_and(|typ| typ.is_dir()) {
            continue;
        }
        eintraege.push(eintrag.file_name().to_string_lossy().into_owned());
    }
    eintraege.sort();
    let mut versteckt = 0_usize;
    if !anfrage.geheimnisdateien_frei {
        let vorher = eintraege.len();
        eintraege.retain(|name| !ist_geheimnisdatei(Path::new(name)));
        versteckt = vorher - eintraege.len();
    }
    let mut text = if eintraege.is_empty() {
        "(empty)".to_owned()
    } else {
        eintraege.join("\n")
    };
    if versteckt > 0 {
        text.push_str(&format!(
            "\n({versteckt} secret file(s) hidden; allow with --allow-secret-files)"
        ));
    }
    Ok(WerkzeugAntwort::erfolg(text))
}

fn ist_standard_ignore(name: &str) -> bool {
    STANDARD_IGNORE.contains(&name)
}

/// Prueft einen relativen Pfad gegen ein Glob-Muster (`*`, `?`, `**`).
/// Muster ohne `/` pruefen den Dateinamen (Basename); Muster mit `/` pruefen
/// den relativen Gesamtpfad.
pub fn glob_passt(muster: &str, pfad: &str) -> bool {
    let muster_sauber = muster
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    if muster_sauber.is_empty() {
        return true;
    }
    let pfad_sauber = pfad.trim_start_matches("./").trim_start_matches('/');
    if !muster_sauber.contains('/') {
        let dateiname = pfad_sauber.rsplit('/').next().unwrap_or(pfad_sauber);
        return segment_passt(muster_sauber, dateiname);
    }
    let p_segs: Vec<&str> = muster_sauber
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let s_segs: Vec<&str> = pfad_sauber
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    segmente_passen(&p_segs, &s_segs)
}

fn segmente_passen(muster: &[&str], pfad: &[&str]) -> bool {
    if muster.is_empty() {
        return pfad.is_empty();
    }
    if muster[0] == "**" {
        let mut weiter = 1;
        while weiter < muster.len() && muster[weiter] == "**" {
            weiter += 1;
        }
        return segmente_passen(&muster[weiter..], pfad)
            || (!pfad.is_empty() && segmente_passen(&muster[weiter - 1..], &pfad[1..]));
    }
    !pfad.is_empty()
        && segment_passt(muster[0], pfad[0])
        && segmente_passen(&muster[1..], &pfad[1..])
}

fn segment_passt(muster: &str, text: &str) -> bool {
    let p: Vec<char> = muster.chars().collect();
    let s: Vec<char> = text.chars().collect();
    let (mut pi, mut si) = (0_usize, 0_usize);
    let mut stern_pi: Option<usize> = None;
    let mut stern_si = 0_usize;

    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            stern_pi = Some(pi);
            pi += 1;
            stern_si = si;
        } else if let Some(sp) = stern_pi {
            pi = sp + 1;
            stern_si += 1;
            si = stern_si;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn verzeichnispfade_sammeln(
    basis: &Path,
    start: &Path,
    geheimnisdateien_frei: bool,
    rekursiv: bool,
) -> Result<(Vec<PathBuf>, usize), String> {
    let mut dateien = Vec::new();
    let mut uebersprungen = 0_usize;
    let mut besucht = HashSet::new();
    let mut stapel = vec![start.to_path_buf()];

    while let Some(eintrag) = stapel.pop() {
        if eintrag.is_dir() {
            if !besucht.insert(eintrag.clone()) {
                continue;
            }
            for kind in fs::read_dir(&eintrag).map_err(|fehler| {
                format!("directory not readable ({}): {fehler}", eintrag.display())
            })? {
                let kind = kind.map_err(|fehler| format!("entry not readable: {fehler}"))?;
                let kind_pfad = kind.path();
                let kanonisch = fs::canonicalize(&kind_pfad).unwrap_or_else(|_| kind_pfad.clone());
                if !kanonisch.starts_with(basis) {
                    continue;
                }
                if kanonisch.is_dir() {
                    if !rekursiv {
                        continue;
                    }
                    let ignoriert = kind_pfad
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(ist_standard_ignore)
                        || kanonisch
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(ist_standard_ignore);
                    if ignoriert {
                        continue;
                    }
                    stapel.push(kanonisch);
                } else if kanonisch.is_file() {
                    if !geheimnisdateien_frei && gesperrt(basis, "", &kanonisch) {
                        uebersprungen += 1;
                    } else {
                        dateien.push(kanonisch);
                    }
                }
            }
        } else if eintrag.is_file() {
            if !geheimnisdateien_frei && gesperrt(basis, "", &eintrag) {
                uebersprungen += 1;
            } else {
                dateien.push(eintrag);
            }
        }
    }
    dateien.sort();
    dateien.dedup();
    Ok((dateien, uebersprungen))
}

fn relativer_anzeigepfad(basis: &Path, pfad: &Path) -> String {
    pfad.strip_prefix(basis)
        .unwrap_or(pfad)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
fn dateien_finden(basis: &Path, anfrage: &WerkzeugAnfrage) -> Result<WerkzeugAntwort, String> {
    dateien_finden_mit_leseordner(basis, &[], anfrage)
}

fn dateien_finden_mit_leseordner(
    basis: &Path,
    lese_ordner: &[(PathBuf, bool)],
    anfrage: &WerkzeugAnfrage,
) -> Result<WerkzeugAntwort, String> {
    let ziel_text = if anfrage.pfad.trim().is_empty() {
        "."
    } else {
        anfrage.pfad.as_str()
    };
    let ziel = sicherer_lesepfad(basis, lese_ordner, ziel_text)?;
    let pfad = ziel.pfad;
    if !anfrage.geheimnisdateien_frei && pfad.is_file() && gesperrt(&ziel.wurzel, ziel_text, &pfad)
    {
        return Err(GESPERRT_TEXT.to_owned());
    }
    let glob_muster = anfrage
        .file_glob
        .as_deref()
        .or(anfrage.muster.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (dateien, uebersprungen) = verzeichnispfade_sammeln(
        &ziel.wurzel,
        &pfad,
        anfrage.geheimnisdateien_frei,
        ziel.rekursiv,
    )?;
    let mut treffer: Vec<String> = dateien
        .into_iter()
        .map(|d| relativer_anzeigepfad(&ziel.wurzel, &d))
        .filter(|rel| glob_muster.is_none_or(|g| glob_passt(g, rel)))
        .collect();

    let gesamt = treffer.len();
    let gekappt = gesamt > MAX_FIND_TREFFER;
    if gekappt {
        treffer.truncate(MAX_FIND_TREFFER);
    }
    let mut text = if treffer.is_empty() {
        "no files found".to_owned()
    } else {
        treffer.join("\n")
    };
    if gekappt {
        text.push_str(&format!(
            "\n[... {MAX_FIND_TREFFER} of {gesamt} files shown; narrow path or pattern]"
        ));
    }
    if uebersprungen > 0 {
        text.push_str(&format!(
            "\n({uebersprungen} secret file(s) skipped; allow with --allow-secret-files)"
        ));
    }
    Ok(WerkzeugAntwort::erfolg(text))
}

enum SuchMatcher<'a> {
    Literal(&'a str),
    LiteralKlein(String),
    Regex(Regex),
}

impl SuchMatcher<'_> {
    fn passt(&self, zeile: &str) -> bool {
        match self {
            SuchMatcher::Literal(muster) => zeile.contains(muster),
            SuchMatcher::LiteralKlein(klein) => zeile.to_lowercase().contains(klein),
            SuchMatcher::Regex(re) => re.is_match(zeile),
        }
    }
}

fn baue_regex_sicher(muster: &str, case_insensitive: bool) -> Result<Regex, String> {
    if muster.len() > MAX_REGEX_MUSTER_BYTES {
        return Err(format!(
            "regex pattern is too long (max {MAX_REGEX_MUSTER_BYTES} bytes)"
        ));
    }
    RegexBuilder::new(muster)
        .case_insensitive(case_insensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
        .nest_limit(REGEX_NEST_LIMIT)
        .build()
        .map_err(|fehler| format!("invalid regular expression: {fehler}"))
}

#[cfg(test)]
fn suchen(basis: &Path, anfrage: &WerkzeugAnfrage) -> Result<WerkzeugAntwort, String> {
    suchen_mit_leseordner(basis, &[], anfrage)
}

fn suchen_mit_leseordner(
    basis: &Path,
    lese_ordner: &[(PathBuf, bool)],
    anfrage: &WerkzeugAnfrage,
) -> Result<WerkzeugAntwort, String> {
    let ziel = sicherer_lesepfad(basis, lese_ordner, &anfrage.pfad)?;
    let pfad = ziel.pfad;
    let muster = anfrage.muster.as_deref().unwrap_or("");
    if muster.is_empty() {
        return Err("search pattern missing".to_owned());
    }
    if !anfrage.geheimnisdateien_frei
        && pfad.is_file()
        && gesperrt(&ziel.wurzel, &anfrage.pfad, &pfad)
    {
        return Err(GESPERRT_TEXT.to_owned());
    }
    let case_insensitive = anfrage.case_insensitive.unwrap_or(false);
    let ist_regex = anfrage.regex.unwrap_or(false);
    let matcher = if ist_regex {
        SuchMatcher::Regex(baue_regex_sicher(muster, case_insensitive)?)
    } else if case_insensitive {
        SuchMatcher::LiteralKlein(muster.to_lowercase())
    } else {
        SuchMatcher::Literal(muster)
    };
    let file_glob = anfrage
        .file_glob
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (dateien, uebersprungen) = verzeichnispfade_sammeln(
        &ziel.wurzel,
        &pfad,
        anfrage.geheimnisdateien_frei,
        ziel.rekursiv,
    )?;
    let mut treffer = Vec::new();
    for datei in dateien {
        let rel = relativer_anzeigepfad(&ziel.wurzel, &datei);
        if file_glob.is_some_and(|g| !glob_passt(g, &rel)) {
            continue;
        }
        if let Some(fund) = durchsuche_datei(&ziel.wurzel, &datei, &matcher) {
            treffer.extend(fund);
        }
    }
    let gesamt = treffer.len();
    let gekappt = gesamt > MAX_SUCH_TREFFER;
    if gekappt {
        treffer.truncate(MAX_SUCH_TREFFER);
    }
    let mut text = if treffer.is_empty() {
        "no matches".to_owned()
    } else {
        treffer.join("\n")
    };
    if gekappt {
        text.push_str(&format!(
            "\n[... {MAX_SUCH_TREFFER} of {gesamt} matches shown; narrow path or pattern]"
        ));
    }
    if uebersprungen > 0 {
        text.push_str(&format!(
            "\n({uebersprungen} secret file(s) skipped; allow with --allow-secret-files)"
        ));
    }
    Ok(WerkzeugAntwort::erfolg(text))
}

fn durchsuche_datei(basis: &Path, pfad: &Path, matcher: &SuchMatcher<'_>) -> Option<Vec<String>> {
    if !pfad.starts_with(basis) {
        return None;
    }
    let metadaten = fs::metadata(pfad).ok()?;
    if metadaten.len() > SUCHE_DATEI_GRENZE {
        return None;
    }
    let text = fs::read_to_string(pfad).ok()?;
    let anzeige = relativer_anzeigepfad(basis, pfad);
    let mut treffer = Vec::new();
    for (index, zeile) in text.lines().enumerate() {
        if matcher.passt(zeile) {
            let gekuerzt = kuerze_vorschau(zeile, MAX_SUCH_ZEILE_ZEICHEN);
            treffer.push(format!("{anzeige}:{}:{}", index + 1, gekuerzt));
        }
    }
    Some(treffer)
}

#[cfg(test)]
mod tests {
    use super::sicherer_pfad;

    #[test]
    fn sicherer_pfad_lehnt_ausbrueche_ab() {
        let basis = tempfile::tempdir().unwrap();
        std::fs::write(basis.path().join("a.txt"), "content").unwrap();
        assert!(sicherer_pfad(basis.path(), "a.txt").is_ok());
        assert!(sicherer_pfad(basis.path(), "../a.txt").is_err());
        assert!(sicherer_pfad(basis.path(), "/etc/passwd").is_err());
    }

    #[test]
    fn sicherer_pfad_lehnt_symlink_ausbruch_ab() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let aussen = tempfile::tempdir().unwrap();
        let ziel = aussen.path().join("aussen.txt");
        std::fs::write(&ziel, "geheim").unwrap();
        symlink(&ziel, temp.path().join("link")).unwrap();
        assert!(sicherer_pfad(temp.path(), "link").is_err());
    }
}

#[cfg(test)]
mod datei_lesen_zeilen_tests {
    use super::{MAX_LESE_ZEILEN, MAX_SUCH_TREFFER, STANDARD_LESE_ZEILEN, datei_lesen, suchen};
    use crate::werkzeug::WerkzeugAnfrage;

    fn anfrage(offset: Option<u64>, limit: Option<u64>) -> WerkzeugAnfrage {
        let mut a: WerkzeugAnfrage =
            serde_json::from_value(serde_json::json!({"tool": "read_file", "path": "a.md"}))
                .unwrap();
        a.offset = offset;
        a.limit = limit;
        a
    }

    fn zeilen_inhalt(anzahl: usize) -> String {
        (1..=anzahl)
            .map(|i| format!("zeile-{i}\n"))
            .collect::<String>()
    }

    #[test]
    fn offset_und_limit_zaehlen_zeilen() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.md"),
            "# Titel\n\nÄrger über Umlaute\nEnde",
        )
        .unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let eins = datei_lesen(&basis, &anfrage(None, Some(1))).unwrap();
        assert_eq!(eins.inhalt, "# Titel\n");
        let mitte = datei_lesen(&basis, &anfrage(Some(2), Some(1))).unwrap();
        assert_eq!(mitte.inhalt, "Ärger über Umlaute\n");
        let alles = datei_lesen(&basis, &anfrage(None, None)).unwrap();
        assert_eq!(alles.inhalt, "# Titel\n\nÄrger über Umlaute\nEnde");
        assert!(datei_lesen(&basis, &anfrage(None, Some(0))).is_err());
    }

    #[test]
    fn read_file_begrenzt_standard_auf_250_zeilen_mit_footer_und_nahtlosem_folgeaufruf() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();

        // Genau 250 Zeilen: ohne limit kein Footer.
        let genau_250 = zeilen_inhalt(STANDARD_LESE_ZEILEN as usize);
        std::fs::write(basis.join("a.md"), &genau_250).unwrap();
        let antwort_250 = datei_lesen(&basis, &anfrage(None, None)).unwrap();
        assert_eq!(antwort_250.inhalt, genau_250);
        assert!(!antwort_250.inhalt.contains("use offset="));

        // 400 Zeilen ohne limit -> 250 Zeilen + Footer mit offset=250.
        let voll_400 = zeilen_inhalt(400);
        std::fs::write(basis.join("a.md"), &voll_400).unwrap();
        let teil1 = datei_lesen(&basis, &anfrage(None, None)).unwrap();
        let erwartet_teil1 = format!(
            "{}\n[... lines 1..250 of 400 shown; use offset=250 and limit for more sections]",
            zeilen_inhalt(250)
        );
        assert_eq!(teil1.inhalt, erwartet_teil1);

        // Folgeaufruf mit offset=250 und limit=150 liefert exakt den Rest ohne Footer.
        let teil2 = datei_lesen(&basis, &anfrage(Some(250), Some(150))).unwrap();
        let erwartet_teil2: String = (251..=400).map(|i| format!("zeile-{i}\n")).collect();
        assert_eq!(teil2.inhalt, erwartet_teil2);
        assert!(!teil2.inhalt.contains("use offset="));

        // Explizites limit > MAX_LESE_ZEILEN (2000) wird gekappt und bekommt Footer.
        let voll_2100 = zeilen_inhalt(2100);
        std::fs::write(basis.join("a.md"), &voll_2100).unwrap();
        let gekappt = datei_lesen(&basis, &anfrage(None, Some(MAX_LESE_ZEILEN + 500))).unwrap();
        assert!(gekappt.inhalt.starts_with(&zeilen_inhalt(2000)));
        assert!(gekappt.inhalt.ends_with(
            "\n[... lines 1..2000 of 2100 shown; use offset=2000 and limit for more sections]"
        ));
    }

    #[test]
    fn search_kappt_bei_max_treffern_mit_footer() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let such_anfrage = |muster: &str| -> WerkzeugAnfrage {
            serde_json::from_value(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": muster
            }))
            .unwrap()
        };

        // Genau 100 Treffer -> kein Footer.
        let hundert: String = (1..=MAX_SUCH_TREFFER)
            .map(|i| format!("TREFFER_100_{i}\n"))
            .collect();
        std::fs::write(basis.join("hundert.txt"), hundert).unwrap();
        let ok = suchen(&basis, &such_anfrage("TREFFER_100_")).unwrap();
        assert_eq!(ok.inhalt.lines().count(), MAX_SUCH_TREFFER);
        assert!(!ok.inhalt.contains("matches shown"));

        // 120 Treffer -> genau 100 Zeilen Treffer + Footer-Zeile.
        let mehr: String = (1..=120).map(|i| format!("TREFFER_VIEL_{i}\n")).collect();
        std::fs::write(basis.join("viel.txt"), mehr).unwrap();
        let gekappt = suchen(&basis, &such_anfrage("TREFFER_VIEL_")).unwrap();
        let zeilen: Vec<&str> = gekappt.inhalt.lines().collect();
        assert_eq!(zeilen.len(), MAX_SUCH_TREFFER + 1);
        assert_eq!(
            zeilen[MAX_SUCH_TREFFER],
            "[... 100 of 120 matches shown; narrow path or pattern]"
        );
    }
}

#[cfg(test)]
mod schreibwerkzeug_tests {
    use super::{datei_ersetzen, datei_schreiben, sicherer_schreibpfad};
    use crate::werkzeug::WerkzeugAnfrage;

    fn anfrage(werkzeug: &str, pfad: &str) -> WerkzeugAnfrage {
        let mut a: WerkzeugAnfrage = serde_json::from_value(serde_json::json!({
            "tool": werkzeug,
            "path": pfad
        }))
        .unwrap();
        a.inhalt = Some("neuer inhalt".to_owned());
        a.alt = Some("old".to_owned());
        a.neu = Some("new".to_owned());
        a
    }

    #[test]
    fn datei_schreiben_legt_datei_an() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let antwort = datei_schreiben(
            &basis,
            &anfrage("write_file", "unter/a.txt"),
            crate::profil::Zugriff::Schreiben,
        )
        .unwrap();
        assert!(antwort.ok);
        assert_eq!(
            std::fs::read_to_string(basis.join("unter/a.txt")).unwrap(),
            "neuer inhalt"
        );
    }

    #[test]
    fn datei_schreiben_lehnt_ausbruch_und_punktordner_ab() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        assert!(
            datei_schreiben(
                &basis,
                &anfrage("write_file", "../a.txt"),
                crate::profil::Zugriff::Schreiben,
            )
            .is_err()
        );
        assert!(
            datei_schreiben(
                &basis,
                &anfrage("write_file", "/tmp/a.txt"),
                crate::profil::Zugriff::Schreiben,
            )
            .is_err()
        );
        assert!(
            datei_schreiben(
                &basis,
                &anfrage("write_file", ".git/a.txt"),
                crate::profil::Zugriff::Schreiben,
            )
            .is_err()
        );
        assert!(
            datei_schreiben(
                &basis,
                &anfrage("write_file", ".gitignore"),
                crate::profil::Zugriff::Schreiben,
            )
            .is_ok()
        );
    }

    #[test]
    fn datei_schreiben_lehnt_symlink_ausbruch_ab() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let aussen = tempfile::tempdir().unwrap();
        symlink(aussen.path(), temp.path().join("link")).unwrap();
        let basis = temp.path().canonicalize().unwrap();
        assert!(
            datei_schreiben(
                &basis,
                &anfrage("write_file", "link/a.txt"),
                crate::profil::Zugriff::Schreiben,
            )
            .is_err()
        );
    }

    #[test]
    fn datei_schreiben_lehnt_symlink_ins_leere_ab() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let aussen = tempfile::tempdir().unwrap();
        let ziel = aussen.path().join("fehlt.txt");
        symlink(&ziel, temp.path().join("haengend")).unwrap();
        let basis = temp.path().canonicalize().unwrap();
        assert!(
            datei_schreiben(
                &basis,
                &anfrage("write_file", "haengend"),
                crate::profil::Zugriff::Schreiben,
            )
            .is_err()
        );
    }

    #[test]
    fn datei_schreiben_begrenzt_inhalt() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        let mut a = anfrage("write_file", "a.txt");
        a.inhalt = Some("x".repeat(1024 * 1024 + 1));
        assert!(datei_schreiben(&basis, &a, crate::profil::Zugriff::Schreiben).is_err());
    }

    #[test]
    fn datei_ersetzen_verlangt_genau_einen_treffer() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        std::fs::write(basis.join("a.txt"), "vor old nach").unwrap();
        let mut a = anfrage("replace_file", "a.txt");
        a.alt = Some("old".to_owned());
        a.neu = Some("new".to_owned());
        assert!(datei_ersetzen(&basis, &a, crate::profil::Zugriff::Schreiben).is_ok());
        assert_eq!(
            std::fs::read_to_string(basis.join("a.txt")).unwrap(),
            "vor new nach"
        );

        std::fs::write(basis.join("b.txt"), "kein treffer").unwrap();
        let mut b = anfrage("replace_file", "b.txt");
        b.alt = Some("old".to_owned());
        assert!(datei_ersetzen(&basis, &b, crate::profil::Zugriff::Schreiben).is_err());

        std::fs::write(basis.join("c.txt"), "old old").unwrap();
        let mut c = anfrage("replace_file", "c.txt");
        c.alt = Some("old".to_owned());
        assert!(datei_ersetzen(&basis, &c, crate::profil::Zugriff::Schreiben).is_err());
    }

    #[test]
    fn sicherer_schreibpfad_kanonisiert_eltern() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        assert!(sicherer_schreibpfad(&basis, "neu/datei.txt").is_ok());
        assert!(sicherer_schreibpfad(&basis, "../x").is_err());
        assert!(sicherer_schreibpfad(&basis, "a/./b").is_ok());
    }
}

#[cfg(test)]
mod geheimnisdatei_tests {
    use super::{
        WerkzeugAnfrage, datei_ersetzen, datei_lesen, datei_schreiben, suchen, verzeichnis_listen,
    };
    use crate::geheimnisdatei::GESPERRT_TEXT;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn anfrage(werkzeug: &str, pfad: &str, frei: bool) -> WerkzeugAnfrage {
        serde_json::from_value(serde_json::json!({
            "tool": werkzeug, "path": pfad, "pattern": "TOPSECRET", "allow_secret_files": frei
        }))
        .unwrap()
    }

    fn projekt() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".env"), "KEY=TOPSECRET\n").unwrap();
        fs::write(t.path().join(".env.example"), "KEY=TOPSECRET-beispiel\n").unwrap();
        fs::write(t.path().join("a.txt"), "TOPSECRET normal\n").unwrap();
        fs::create_dir(t.path().join("tls")).unwrap();
        fs::write(t.path().join("tls/server.pem"), "TOPSECRET\n").unwrap();
        symlink(".env", t.path().join("harmlos.txt")).unwrap();
        t
    }

    #[test]
    fn lesen_sperrt_geheimnisdateien_auch_ueber_symlink() {
        let t = projekt();
        let basis = fs::canonicalize(t.path()).unwrap();
        for pfad in [".env", "tls/server.pem", "harmlos.txt"] {
            let fehler = datei_lesen(&basis, &anfrage("read_file", pfad, false)).unwrap_err();
            assert_eq!(fehler, GESPERRT_TEXT, "{pfad}");
            let ok = datei_lesen(&basis, &anfrage("read_file", pfad, true)).unwrap();
            assert!(ok.inhalt.contains("TOPSECRET"), "{pfad}");
        }
        let ok = datei_lesen(&basis, &anfrage("read_file", ".env.example", false)).unwrap();
        assert!(ok.inhalt.contains("beispiel"));
        assert!(datei_lesen(&basis, &anfrage("read_file", "a.txt", false)).is_ok());
    }

    #[test]
    fn suchen_und_listen_blenden_geheimnisdateien_aus() {
        let t = projekt();
        let basis = fs::canonicalize(t.path()).unwrap();
        let s = suchen(&basis, &anfrage("search", ".", false))
            .unwrap()
            .inhalt;
        assert!(s.contains("a.txt:1") && s.contains(".env.example:1"), "{s}");
        assert!(!s.contains("\n.env:") && !s.starts_with(".env:"), "{s}");
        assert!(!s.contains("server.pem") && s.contains("skipped"), "{s}");
        let s = suchen(&basis, &anfrage("search", ".", true))
            .unwrap()
            .inhalt;
        assert!(s.contains("server.pem:1") && !s.contains("skipped"), "{s}");
        let l = verzeichnis_listen(&basis, &anfrage("list_directory", ".", false))
            .unwrap()
            .inhalt;
        assert!(
            l.lines().any(|z| z == "a.txt") && !l.lines().any(|z| z == ".env"),
            "{l}"
        );
        assert!(l.contains("hidden"), "{l}");
        let l = verzeichnis_listen(&basis, &anfrage("list_directory", ".", true))
            .unwrap()
            .inhalt;
        assert!(l.lines().any(|z| z == ".env"), "{l}");
    }

    #[test]
    fn ersetzen_und_ueberschreiben_sind_kein_orakel_fuer_geheimnisdateien() {
        let t = projekt();
        let basis = fs::canonicalize(t.path()).unwrap();
        let ersetzen = |pfad: &str, alt: &str, frei: bool| -> WerkzeugAnfrage {
            serde_json::from_value(serde_json::json!({
                "tool": "replace_file", "path": pfad, "old": alt, "new": "x",
                "allow_secret_files": frei
            }))
            .unwrap()
        };
        for alt in ["TOPSECRET", "kommt-nicht-vor", "KEY"] {
            for pfad in [".env", "harmlos.txt", "tls/server.pem"] {
                let f = datei_ersetzen(
                    &basis,
                    &ersetzen(pfad, alt, false),
                    crate::profil::Zugriff::Schreiben,
                )
                .unwrap_err();
                assert_eq!(f, GESPERRT_TEXT, "{pfad} {alt}");
            }
        }
        let schreiben = |pfad: &str, frei: bool| -> WerkzeugAnfrage {
            serde_json::from_value(serde_json::json!({
                "tool": "write_file", "path": pfad, "content": "neu", "allow_secret_files": frei
            }))
            .unwrap()
        };
        assert_eq!(
            datei_schreiben(
                &basis,
                &schreiben(".env", false),
                crate::profil::Zugriff::Schreiben,
            )
            .unwrap_err(),
            GESPERRT_TEXT
        );
        assert_eq!(
            fs::read_to_string(basis.join(".env")).unwrap(),
            "KEY=TOPSECRET\n"
        );
        // Neu anlegen bleibt moeglich; mit Freigabe geht auch das Ueberschreiben.
        assert!(
            datei_schreiben(
                &basis,
                &schreiben("neu/.env.local", false),
                crate::profil::Zugriff::Schreiben,
            )
            .is_ok()
        );
        assert!(
            datei_schreiben(
                &basis,
                &schreiben(".env", true),
                crate::profil::Zugriff::Schreiben,
            )
            .is_ok()
        );
    }
}

#[cfg(test)]
mod stage_a_tests {
    use super::{
        MAX_FIND_TREFFER, MAX_SUCH_ZEILE_ZEICHEN, WerkzeugAnfrage, datei_ersetzen, datei_lesen,
        dateien_finden, glob_passt, suchen,
    };
    use crate::geheimnisdatei::GESPERRT_TEXT;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn anfrage(json_wert: serde_json::Value) -> WerkzeugAnfrage {
        serde_json::from_value(json_wert).unwrap()
    }

    #[test]
    fn glob_passt_beherrscht_basename_rekursion_fragezeichen_und_unicode() {
        assert!(glob_passt("*.rs", "crates/provider/src/lib.rs"));
        assert!(!glob_passt("*.rs", "crates/provider/Cargo.toml"));
        assert!(glob_passt("crates/**/*.rs", "crates/provider/src/lib.rs"));
        assert!(glob_passt("crates/**/*.rs", "crates/lib.rs"));
        assert!(!glob_passt("crates/*.rs", "crates/provider/src/lib.rs"));
        assert!(glob_passt("test_?.txt", "unter/test_ä.txt"));
        assert!(!glob_passt("test_?.txt", "unter/test_ab.txt"));
        assert!(glob_passt("übung/*.md", "übung/notiz.md"));
    }

    #[test]
    fn find_files_ignoriert_standardordner_filtert_glob_und_kappt_deterministisch() {
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        fs::create_dir_all(basis.join(".git/objects")).unwrap();
        fs::write(basis.join(".git/objects/x"), "x").unwrap();
        fs::create_dir_all(basis.join("target/debug")).unwrap();
        fs::write(basis.join("target/debug/bin"), "x").unwrap();
        fs::create_dir_all(basis.join("node_modules/pkg")).unwrap();
        fs::write(basis.join("node_modules/pkg/index.js"), "x").unwrap();
        fs::create_dir_all(basis.join("src")).unwrap();
        fs::write(basis.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(basis.join("README.md"), "# Doc\n").unwrap();
        fs::write(basis.join(".env"), "SECRET=1\n").unwrap();

        let alle = dateien_finden(
            &basis,
            &anfrage(serde_json::json!({"tool": "find_files", "path": "."})),
        )
        .unwrap()
        .inhalt;
        assert!(alle.contains("src/main.rs"), "{alle}");
        assert!(alle.contains("README.md"), "{alle}");
        assert!(!alle.contains(".git/"), "{alle}");
        assert!(!alle.contains("target/"), "{alle}");
        assert!(!alle.contains("node_modules/"), "{alle}");
        assert!(!alle.contains(".env\n"), "{alle}");
        assert!(alle.contains("skipped"), "{alle}");

        // Expliziter Start in target betritt den Ordner trotzdem.
        let in_target = dateien_finden(
            &basis,
            &anfrage(serde_json::json!({"tool": "find_files", "path": "target"})),
        )
        .unwrap()
        .inhalt;
        assert!(in_target.contains("target/debug/bin"), "{in_target}");

        // Direktzugriff auf gesperrte .env wird verweigert.
        let err = dateien_finden(
            &basis,
            &anfrage(serde_json::json!({"tool": "find_files", "path": ".env"})),
        )
        .unwrap_err();
        assert_eq!(err, GESPERRT_TEXT);

        // Glob-Filterung.
        let nur_rs = dateien_finden(
            &basis,
            &anfrage(serde_json::json!({"tool": "find_files", "path": ".", "pattern": "*.rs"})),
        )
        .unwrap()
        .inhalt;
        assert_eq!(nur_rs.lines().next().unwrap(), "src/main.rs");
        assert!(!nur_rs.contains("README.md"));

        // Mehr als MAX_FIND_TREFFER werden gekappt und mit Footer gemeldet.
        fs::create_dir_all(basis.join("viel")).unwrap();
        for i in 0..=MAX_FIND_TREFFER + 5 {
            fs::write(basis.join(format!("viel/d_{i:03}.txt")), "x").unwrap();
        }
        let gekappt = dateien_finden(
            &basis,
            &anfrage(serde_json::json!({"tool": "find_files", "path": "viel"})),
        )
        .unwrap()
        .inhalt;
        assert!(
            gekappt.contains(&format!("{MAX_FIND_TREFFER} of")),
            "{gekappt}"
        );
    }

    #[test]
    fn find_files_blockiert_symlink_zyklus_und_ausbruch() {
        let aussen = tempfile::tempdir().unwrap();
        fs::write(aussen.path().join("geheim.txt"), "x").unwrap();
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        fs::create_dir_all(basis.join("a")).unwrap();
        fs::write(basis.join("a/ok.txt"), "ok").unwrap();
        symlink(aussen.path(), basis.join("a/out")).unwrap();
        symlink(basis.join("a"), basis.join("a/loop")).unwrap();

        let ant = dateien_finden(
            &basis,
            &anfrage(serde_json::json!({"tool": "find_files", "path": "."})),
        )
        .unwrap()
        .inhalt;
        assert!(ant.contains("a/ok.txt"), "{ant}");
        assert!(!ant.contains("geheim.txt"), "{ant}");
    }

    #[test]
    fn search_ignoriert_standardordner_filtert_glob_case_und_kappt_zeilen() {
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        fs::create_dir_all(basis.join("target")).unwrap();
        fs::write(basis.join("target/hit.rs"), "NEEDLE_TARGET\n").unwrap();
        fs::write(basis.join("a.rs"), "needle_case\n").unwrap();
        fs::write(basis.join("b.txt"), "needle_case\n").unwrap();
        let lang = format!("NEEDLE_LONG_{}", "ä".repeat(MAX_SUCH_ZEILE_ZEICHEN + 50));
        fs::write(basis.join("lang.rs"), &lang).unwrap();

        let treffer = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": "NEEDLE_",
                "case_insensitive": true,
                "file_glob": "*.rs"
            })),
        )
        .unwrap()
        .inhalt;
        assert!(!treffer.contains("target/hit.rs"), "{treffer}");
        assert!(treffer.contains("a.rs:1:needle_case"), "{treffer}");
        assert!(!treffer.contains("b.txt"), "{treffer}");
        let lang_zeile = treffer
            .lines()
            .find(|z| z.starts_with("lang.rs:1:"))
            .unwrap();
        assert!(lang_zeile.ends_with("..."), "{lang_zeile}");
        let inhalt_teil = lang_zeile.split_once("lang.rs:1:").unwrap().1;
        assert!(inhalt_teil.chars().count() <= MAX_SUCH_ZEILE_ZEICHEN + 3);
    }

    #[test]
    fn read_file_unterstuetzt_optionale_zeilennummern_mit_offset() {
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        let text: String = (1..=15).map(|i| format!("zeile {i}\n")).collect();
        fs::write(basis.join("code.rs"), text).unwrap();

        let roh = datei_lesen(
            &basis,
            &anfrage(serde_json::json!({"tool": "read_file", "path": "code.rs", "limit": 2})),
        )
        .unwrap()
        .inhalt;
        assert!(roh.starts_with("zeile 1\nzeile 2\n"), "{roh}");

        let nummeriert = datei_lesen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "read_file",
                "path": "code.rs",
                "offset": 9,
                "limit": 2,
                "line_numbers": true
            })),
        )
        .unwrap()
        .inhalt;
        assert!(
            nummeriert.starts_with("  10 | zeile 10\n  11 | zeile 11\n"),
            "{nummeriert}"
        );
    }

    #[test]
    fn replace_file_liefert_diagnostik_ohne_die_praefixe_zu_brechen() {
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        fs::write(
            basis.join("a.rs"),
            "fn foo() {\n    let   x   =   1;\n}\nfn bar() {\n    let x = 2;\n    let x = 2;\n}\n",
        )
        .unwrap();

        let err0 = datei_ersetzen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "replace_file",
                "path": "a.rs",
                "old": "let x = 1;",
                "new": "let x = 9;"
            })),
            crate::profil::Zugriff::Schreiben,
        )
        .unwrap_err();
        assert!(err0.starts_with("old not found"), "{err0}");
        assert!(err0.contains("Z.2:"), "{err0}");

        let err_multi = datei_ersetzen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "replace_file",
                "path": "a.rs",
                "old": "let x = 2;",
                "new": "let x = 3;"
            })),
            crate::profil::Zugriff::Schreiben,
        )
        .unwrap_err();
        assert!(
            err_multi.starts_with("old matches multiple times"),
            "{err_multi}"
        );
        assert!(err_multi.contains("5, 6"), "{err_multi}");
    }

    #[test]
    fn search_unterstuetzt_optionalen_regex_und_schuetzt_gegen_ungueltige_oder_uebergrosse_muster()
    {
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        fs::write(
            basis.join("src.rs"),
            "pub fn run_task(id: u32) {}\nfn helper_42() {}\n// RUN_TASK\n",
        )
        .unwrap();

        // Standard (regex=false): literal sucht buchstaeblich `fn\s+\w+` -> kein Treffer.
        let lit = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": "fn\\s+\\w+"
            })),
        )
        .unwrap()
        .inhalt;
        assert_eq!(lit, "no matches");

        // Mit regex=true: findet beide Funktionszeilen.
        let re = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": "fn\\s+\\w+\\(",
                "regex": true
            })),
        )
        .unwrap()
        .inhalt;
        assert!(re.contains("src.rs:1:pub fn run_task"), "{re}");
        assert!(re.contains("src.rs:2:fn helper_42"), "{re}");
        assert!(!re.contains("RUN_TASK"), "{re}");

        // Mit regex=true + case_insensitive=true.
        let re_ci = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": "run_task",
                "regex": true,
                "case_insensitive": true
            })),
        )
        .unwrap()
        .inhalt;
        assert!(re_ci.contains("src.rs:1:"), "{re_ci}");
        assert!(re_ci.contains("src.rs:3:"), "{re_ci}");

        // Ungueltiges Regex-Muster liefert klaren Fehler.
        let err_syntax = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": "[unclosed",
                "regex": true
            })),
        )
        .unwrap_err();
        assert!(
            err_syntax.contains("invalid regular expression"),
            "{err_syntax}"
        );

        // Uebergrosses Muster wird vor dem Kompilieren abgelehnt.
        let zu_lang = "a".repeat(super::MAX_REGEX_MUSTER_BYTES + 1);
        let err_lang = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": zu_lang,
                "regex": true
            })),
        )
        .unwrap_err();
        assert!(err_lang.contains("too long"), "{err_lang}");

        // Aufgeblaehte Wiederholung wird ueber size_limit abgelehnt (Compile-DoS-Schutz).
        let err_limit = suchen(
            &basis,
            &anfrage(serde_json::json!({
                "tool": "search",
                "path": ".",
                "pattern": "a{1000000}",
                "regex": true
            })),
        )
        .unwrap_err();
        assert!(
            err_limit.contains("invalid regular expression"),
            "{err_limit}"
        );
    }

    #[test]
    fn werkzeug_dispatch_bedient_repo_map_in_allen_lesestufen() {
        let t = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(t.path()).unwrap();
        fs::write(basis.join("lib.rs"), "pub struct Kern;\npub fn boot() {}\n").unwrap();

        let antwort = super::werkzeug_ausfuehren(
            &basis,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "repo_map",
                "path": ".",
                "max_chars": 4096
            })),
        );
        assert!(antwort.ok, "{}", antwort.inhalt);
        assert!(antwort.inhalt.contains("lib.rs"), "{}", antwort.inhalt);
        assert!(
            antwort.inhalt.contains("pub struct Kern"),
            "{}",
            antwort.inhalt
        );
        assert!(
            antwort.inhalt.contains("pub fn boot()"),
            "{}",
            antwort.inhalt
        );
    }

    #[test]
    fn lese_ordner_respektieren_rekursiv_flag_und_sperren_schreiben() {
        let work = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let basis = fs::canonicalize(work.path()).unwrap();
        let extra_basis = fs::canonicalize(extra.path()).unwrap();
        let sub = extra_basis.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(extra_basis.join("top.txt"), "MARKER_TOP").unwrap();
        fs::write(sub.join("deep.txt"), "MARKER_DEEP").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(basis.join("nonexistent"), extra_basis.join("escape")).unwrap();

        let flach = vec![(extra_basis.clone(), false)];
        let tief = vec![(extra_basis.clone(), true)];

        // Nicht-rekursiv: Top-Level lesbar, Unterordner und Datei darin abgelehnt
        let ok_top = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &flach,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "read_file",
                "path": extra_basis.join("top.txt").to_string_lossy()
            })),
        );
        assert!(ok_top.ok && ok_top.inhalt.contains("MARKER_TOP"));

        let deny_deep = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &flach,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "read_file",
                "path": sub.join("deep.txt").to_string_lossy()
            })),
        );
        assert!(!deny_deep.ok);

        let deny_sub_list = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &flach,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "list_directory",
                "path": sub.to_string_lossy()
            })),
        );
        assert!(!deny_sub_list.ok);

        let list_flach = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &flach,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "list_directory",
                "path": extra_basis.to_string_lossy()
            })),
        );
        assert!(list_flach.ok && list_flach.inhalt.contains("top.txt"));
        assert!(!list_flach.inhalt.contains("sub"));

        // Rekursiv: Unterordner lesbar
        let ok_deep = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &tief,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "read_file",
                "path": sub.join("deep.txt").to_string_lossy()
            })),
        );
        assert!(ok_deep.ok && ok_deep.inhalt.contains("MARKER_DEEP"));

        // Schreiben in Zusatzordner bleibt immer verboten
        let deny_write = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &tief,
            crate::profil::Zugriff::Schreiben,
            &anfrage(serde_json::json!({
                "tool": "write_file",
                "path": extra_basis.join("pwn.txt").to_string_lossy(),
                "content": "nope"
            })),
        );
        assert!(!deny_write.ok);

        // Symlink-Ausbruch bleibt verboten
        let deny_escape = super::werkzeug_ausfuehren_mit_leseordner(
            &basis,
            &tief,
            crate::profil::Zugriff::Lesen,
            &anfrage(serde_json::json!({
                "tool": "read_file",
                "path": "/etc/passwd"
            })),
        );
        assert!(!deny_escape.ok);
    }

    #[test]
    fn nachpruefung_syntax_prueft_json_und_python_sicher() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();

        let json_ok = super::werkzeug_ausfuehren(
            &basis,
            crate::profil::Zugriff::Schreiben,
            &anfrage(serde_json::json!({
                "tool": "write_file",
                "path": "ok.json",
                "content": "{\"a\": 1}"
            })),
        );
        assert!(json_ok.ok && !json_ok.inhalt.contains("Syntax check warning"));

        let json_bad = super::werkzeug_ausfuehren(
            &basis,
            crate::profil::Zugriff::Schreiben,
            &anfrage(serde_json::json!({
                "tool": "write_file",
                "path": "bad.json",
                "content": "{broken"
            })),
        );
        assert!(json_bad.ok && json_bad.inhalt.contains("invalid JSON"));

        if !std::path::Path::new(super::BWRAP).is_file()
            || !std::path::Path::new("/usr/bin/python3").is_file()
        {
            return;
        }
        let py_ok = super::werkzeug_ausfuehren(
            &basis,
            crate::profil::Zugriff::Ausfuehren,
            &anfrage(serde_json::json!({
                "tool": "write_file",
                "path": "ok.py",
                "content": "def f(x):\n    return x + 1\n"
            })),
        );
        assert!(py_ok.ok && !py_ok.inhalt.contains("Syntax check warning"));
        assert!(!basis.join("__pycache__").exists());

        let py_bad = super::werkzeug_ausfuehren(
            &basis,
            crate::profil::Zugriff::Ausfuehren,
            &anfrage(serde_json::json!({
                "tool": "write_file",
                "path": "bad.py",
                "content": "def f(:\n    pass\n"
            })),
        );
        assert!(
            py_bad.ok && py_bad.inhalt.contains("SyntaxError"),
            "{}",
            py_bad.inhalt
        );
        assert!(!basis.join("__pycache__").exists());

        let weird = "a'b$(touch pwned).py";
        let py_weird = super::werkzeug_ausfuehren(
            &basis,
            crate::profil::Zugriff::Ausfuehren,
            &anfrage(serde_json::json!({
                "tool": "write_file",
                "path": weird,
                "content": "x = 1\n"
            })),
        );
        assert!(py_weird.ok && !py_weird.inhalt.contains("Syntax check warning"));
        assert!(!basis.join("pwned").exists());
    }
}
