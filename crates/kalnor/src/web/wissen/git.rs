//! Fremdprogramm des Schreibwegs: `git` ohne Shell.
//! Leere Umgebung (bis auf `PATH` und `HOME`), Frist, Ausgabegrenze. Ein Aufruf je Befehl
//! (`add` und `commit` einzeln, wie die Repo-Regel es verlangt). Kein Push: das Veroeffentlichen
//! bleibt beim Nutzer.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FRIST: Duration = Duration::from_secs(30);
const AUSGABE_MAX: u64 = 4 * 1024 * 1024;

pub(super) struct Git {
    pub wurzel: PathBuf,
}

pub(super) struct Ergebnis {
    pub ok: bool,
    pub aus: Vec<u8>,
    pub fehler: String,
}

/// Fuehrt einen vorbereiteten Befehl mit Frist aus; stdout und stderr werden begrenzt gelesen.
pub(super) fn ausfuehren(mut befehl: Command, frist: Duration) -> std::io::Result<Ergebnis> {
    befehl
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in ["PATH", "HOME", "GIT_CONFIG_GLOBAL", "XDG_CONFIG_HOME"] {
        if let Some(wert) = std::env::var_os(name) {
            befehl.env(name, wert);
        }
    }
    let mut kind = befehl.spawn()?;
    let mut aus_rohr = kind.stdout.take();
    let mut fehler_rohr = kind.stderr.take();
    let leser_aus = std::thread::spawn(move || {
        let mut puffer = Vec::new();
        if let Some(r) = aus_rohr.as_mut() {
            let _ = r.take(AUSGABE_MAX).read_to_end(&mut puffer);
        }
        puffer
    });
    let leser_fehler = std::thread::spawn(move || {
        let mut puffer = Vec::new();
        if let Some(r) = fehler_rohr.as_mut() {
            let _ = r.take(64 * 1024).read_to_end(&mut puffer);
        }
        puffer
    });
    let ende = Instant::now() + frist;
    let status = loop {
        if let Some(s) = kind.try_wait()? {
            break s;
        }
        if Instant::now() >= ende {
            let _ = kind.kill();
            let _ = kind.wait();
            return Err(std::io::Error::other("Frist ueberschritten"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let aus = leser_aus.join().unwrap_or_default();
    let fehler = String::from_utf8_lossy(&leser_fehler.join().unwrap_or_default()).into_owned();
    Ok(Ergebnis {
        ok: status.success(),
        aus,
        fehler,
    })
}

impl Git {
    pub fn neu(wurzel: &Path) -> Git {
        Git {
            wurzel: wurzel.to_path_buf(),
        }
    }

    pub fn lauf(&self, args: &[&str]) -> std::io::Result<Ergebnis> {
        let mut befehl = Command::new("git");
        befehl
            .arg("-C")
            .arg(&self.wurzel)
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.quotepath=off",
            ])
            .args(args);
        ausfuehren(befehl, FRIST)
    }

    /// Ausgabe als Text, wenn der Befehl gelang.
    pub fn text(&self, args: &[&str]) -> Option<String> {
        self.lauf(args)
            .ok()
            .filter(|e| e.ok)
            .map(|e| String::from_utf8_lossy(&e.aus).trim_end().to_owned())
    }

    /// Aktueller Zweig; `None` bei losgeloestem HEAD.
    pub fn zweig(&self) -> Option<String> {
        self.text(&["symbolic-ref", "--short", "-q", "HEAD"])
            .filter(|z| !z.is_empty())
    }

    /// Laeuft gerade ein Merge, Rebase, Cherry-pick oder Revert, oder sperrt ein Lock?
    pub fn mitten_in_vorgang(&self) -> bool {
        let Some(git_dir) = self.text(&["rev-parse", "--git-dir"]) else {
            return true;
        };
        let dir = if Path::new(&git_dir).is_absolute() {
            PathBuf::from(git_dir)
        } else {
            self.wurzel.join(git_dir)
        };
        [
            "MERGE_HEAD",
            "rebase-merge",
            "rebase-apply",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "index.lock",
        ]
        .iter()
        .any(|n| dir.join(n).exists())
    }

    /// Pfade mit offenen Aenderungen (modifiziert, gestaged, unversioniert) unter `pfade`.
    pub fn offen(&self, pfade: &[String]) -> std::io::Result<Vec<String>> {
        let mut args: Vec<&str> = vec![
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
        ];
        args.extend(pfade.iter().map(String::as_str));
        let e = self.lauf(&args)?;
        if !e.ok {
            return Err(std::io::Error::other("git status fehlgeschlagen"));
        }
        let mut aus = Vec::new();
        let mut teile = e.aus.split(|b| *b == 0).filter(|t| !t.is_empty());
        while let Some(eintrag) = teile.next() {
            if eintrag.len() < 4 {
                continue;
            }
            aus.push(String::from_utf8_lossy(&eintrag[3..]).into_owned());
            // Umbenennung: der zweite Pfad folgt als eigener Eintrag.
            if matches!(eintrag[0], b'R' | b'C') {
                let _ = teile.next();
            }
        }
        Ok(aus)
    }
}
