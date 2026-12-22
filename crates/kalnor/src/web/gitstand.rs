//! Git-Stand des Zielordners fuer den Reiter "Aenderungen": Branch, sauber oder nicht,
//! voraus/zurueck. Nur lesend, ohne Shell, mit leerer Umgebung (bis auf `PATH`, `HOME`),
//! Frist und Ausgabegrenze; ein einziger Aufruf `git status --porcelain=v2 --branch -z`.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Hoechstdauer des Aufrufs.
const FRIST: Duration = Duration::from_secs(3);
/// So viel Ausgabe wird hoechstens gelesen.
const AUSGABE_MAX: u64 = 1024 * 1024;
/// Ergebnis bleibt so lange gueltig (die Liste wird oft neu geladen).
const GUELTIG: Duration = Duration::from_secs(3);

type Zwischenspeicher = Option<(std::path::PathBuf, Instant, Value)>;
static ZWISCHENSPEICHER: Mutex<Zwischenspeicher> = Mutex::new(None);

/// Git-Stand von `basis` als JSON: `{repo, branch, detached, upstream, ahead, behind,
/// changed, clean, truncated, timed_out}`; ohne Repository `{repo: false}`.
pub(super) fn git_stand(basis: &Path) -> Value {
    if let Ok(speicher) = ZWISCHENSPEICHER.lock()
        && let Some((pfad, zeit, wert)) = speicher.as_ref()
        && pfad == basis
        && zeit.elapsed() < GUELTIG
    {
        return wert.clone();
    }
    let wert = ermitteln(basis);
    if let Ok(mut speicher) = ZWISCHENSPEICHER.lock() {
        *speicher = Some((basis.to_path_buf(), Instant::now(), wert.clone()));
    }
    wert
}

/// Verwirft den Zwischenspeicher (nach Uebernehmen oder Rueckgaengig).
pub(super) fn zuruecksetzen() {
    if let Ok(mut speicher) = ZWISCHENSPEICHER.lock() {
        *speicher = None;
    }
}

fn ermitteln(basis: &Path) -> Value {
    let mut befehl = Command::new("git");
    befehl
        .arg("-C")
        .arg(basis)
        .args([
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
        ])
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in ["PATH", "HOME"] {
        if let Some(wert) = std::env::var_os(name) {
            befehl.env(name, wert);
        }
    }
    let Ok(mut kind) = befehl.spawn() else {
        return json!({"repo": false});
    };
    let Some(mut ausgabe) = kind.stdout.take() else {
        let _ = kind.kill();
        let _ = kind.wait();
        return json!({"repo": false});
    };
    let leser = std::thread::spawn(move || {
        let mut puffer = Vec::new();
        let _ = (&mut ausgabe)
            .take(AUSGABE_MAX + 1)
            .read_to_end(&mut puffer);
        // Rest verwerfen, damit git nicht an einer vollen Pipe haengt.
        let _ = std::io::copy(&mut ausgabe, &mut std::io::sink());
        puffer
    });
    let start = Instant::now();
    let status = loop {
        match kind.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < FRIST => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = kind.kill();
                let _ = kind.wait();
                break None;
            }
        }
    };
    let puffer = leser.join().unwrap_or_default();
    let Some(status) = status else {
        return json!({"repo": true, "timed_out": true});
    };
    if !status.success() {
        return json!({"repo": false});
    }
    auswerten(&puffer)
}

/// Wertet die Ausgabe von `status --porcelain=v2 --branch -z` aus.
pub(super) fn auswerten(roh: &[u8]) -> Value {
    let abgeschnitten = roh.len() as u64 > AUSGABE_MAX;
    let roh = &roh[..roh.len().min(AUSGABE_MAX as usize)];
    let mut branch: Option<String> = None;
    let mut upstream: Option<String> = None;
    let (mut voraus, mut zurueck): (Option<u64>, Option<u64>) = (None, None);
    let mut geaendert = 0_u64;
    let mut teile = roh.split(|b| *b == 0).filter(|t| !t.is_empty());
    while let Some(teil) = teile.next() {
        let text = String::from_utf8_lossy(teil);
        if let Some(rest) = text.strip_prefix("# branch.head ") {
            branch = Some(rest.to_owned());
        } else if let Some(rest) = text.strip_prefix("# branch.upstream ") {
            upstream = Some(rest.to_owned());
        } else if let Some(rest) = text.strip_prefix("# branch.ab ") {
            let mut zahlen = rest.split(' ');
            voraus = zahlen
                .next()
                .and_then(|z| z.trim_start_matches('+').parse().ok());
            zurueck = zahlen
                .next()
                .and_then(|z| z.trim_start_matches('-').parse().ok());
        } else if text.starts_with('#') {
        } else {
            geaendert += 1;
            // Umbenennungen tragen den alten Pfad als eigenes Feld.
            if text.starts_with("2 ") {
                let _ = teile.next();
            }
        }
    }
    let abgetrennt = branch.as_deref() == Some("(detached)");
    json!({
        "repo": true,
        "branch": if abgetrennt { Value::Null } else { json!(branch) },
        "detached": abgetrennt,
        "upstream": upstream,
        "ahead": voraus,
        "behind": zurueck,
        "changed": geaendert,
        "clean": geaendert == 0,
        "truncated": abgeschnitten,
    })
}

#[cfg(test)]
mod tests {
    use super::auswerten;

    #[test]
    fn wertet_branch_voraus_zurueck_und_aenderungen_aus() {
        let roh = b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 a b datei.txt\0\
2 R. N... 100644 100644 100644 a b R100 neu.txt\0alt.txt\0\
? unversioniert.txt\0";
        let wert = auswerten(roh);
        assert_eq!(wert["branch"], "main");
        assert_eq!(wert["upstream"], "origin/main");
        assert_eq!(wert["ahead"], 2);
        assert_eq!(wert["behind"], 1);
        assert_eq!(wert["changed"], 3);
        assert_eq!(wert["clean"], false);
    }

    #[test]
    fn sauberer_detached_head_ohne_upstream() {
        let wert = auswerten(b"# branch.oid abc\0# branch.head (detached)\0");
        assert_eq!(wert["detached"], true);
        assert_eq!(wert["branch"], serde_json::Value::Null);
        assert_eq!(wert["ahead"], serde_json::Value::Null);
        assert_eq!(wert["clean"], true);
    }
}
