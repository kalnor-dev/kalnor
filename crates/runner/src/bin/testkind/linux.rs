//! Test-Hilfsbinary fuer die Integrationstests des Supervisors.

use std::env;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use kalnor_runner::{
    Abbruch, RunId, Supervisor, SupervisorKonfiguration, TRAMPOLIN_MARKER, Zeile, ZeilenZiel,
    trampolin_ausfuehren,
};

pub(super) fn main() {
    let argumente: Vec<String> = env::args().collect();
    if argumente.get(1).map(String::as_str) == Some(TRAMPOLIN_MARKER) {
        let os_argumente: Vec<OsString> = env::args_os().collect();
        trampolin_ausfuehren(os_argumente);
    }
    if let Err(fehler) = laufen(&argumente) {
        eprintln!("testkind: {fehler}");
        std::process::exit(1);
    }
}

fn laufen(argumente: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match argumente.get(1).map(String::as_str) {
        Some("schreibe") => schreibe(
            argumente
                .get(2)
                .map(String::as_str)
                .unwrap_or("0")
                .parse()?,
        ),
        Some("schreibe_dann_haengt") => schreibe_dann_haengt(
            argumente
                .get(2)
                .map(String::as_str)
                .unwrap_or("0")
                .parse()?,
        ),
        Some("haengt") => haengt(),
        Some("term_exit_42") => term_exit_42(argumente.get(2).map(String::as_str)),
        Some("haengt_ignoriert_term") => {
            haengt_ignoriert_term(argumente.get(2).map(String::as_str))
        }
        Some("enkel_setsid") => enkel_setsid(argumente.get(2).map(String::as_str)),
        Some("enkel_dann_exit") => enkel_dann_exit(argumente.get(2).map(String::as_str)),
        Some("enkel_ignoriert_term") => enkel_ignoriert_term(argumente.get(2).map(String::as_str)),
        Some("schreibe_lange_zeile") => schreibe_lange_zeile(
            argumente
                .get(2)
                .map(String::as_str)
                .unwrap_or("0")
                .parse()?,
        ),
        Some("zeile_dann_haengt") => zeile_dann_haengt(),
        Some("env") => drucke_env(),
        Some("rohstrom_test") => rohstrom_test(),
        Some("kurz_ohne_newline") => kurz_ohne_newline(),
        Some("exit") => {
            let code: i32 = argumente
                .get(2)
                .map(String::as_str)
                .unwrap_or("0")
                .parse()?;
            std::process::exit(code);
        }
        Some("supervisor") => supervisor(argumente),
        Some("supervisor_env") => supervisor_env(argumente),
        _ => {
            eprintln!("unknown mode");
            std::process::exit(2);
        }
    }
}

fn schreibe(ziel: u64) -> Result<(), Box<dyn std::error::Error>> {
    schreibe_nummeriert(ziel.div_ceil(80))
}

/// Schreibt `zeilen` nummerierte Zeilen und `ENDE <zeilen>` auf stdout.
fn schreibe_nummeriert(zeilen: u64) -> Result<(), Box<dyn std::error::Error>> {
    let stdout = io::stdout();
    let mut ausgabe = BufWriter::new(stdout.lock());
    for zaehler in 0..zeilen {
        writeln!(ausgabe, "{zaehler:016} {}", "a".repeat(62))?;
    }
    writeln!(ausgabe, "ENDE {zeilen}")?;
    ausgabe.flush()?;
    Ok(())
}

/// Wie `schreibe`, haengt danach aber, statt zu enden.
fn schreibe_dann_haengt(ziel: u64) -> Result<(), Box<dyn std::error::Error>> {
    schreibe_nummeriert(ziel.div_ceil(80))?;
    haengt()
}

fn zeile_dann_haengt() -> Result<(), Box<dyn std::error::Error>> {
    println!("ZEILE");
    io::stdout().flush()?;
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

fn schreibe_lange_zeile(laenge: usize) -> Result<(), Box<dyn std::error::Error>> {
    let stdout = io::stdout();
    let mut ausgabe = BufWriter::new(stdout.lock());
    ausgabe.write_all(&vec![b'a'; laenge])?;
    ausgabe.write_all(b"\n")?;
    ausgabe.flush()?;
    Ok(())
}

fn haengt() -> Result<(), Box<dyn std::error::Error>> {
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

/// Faengt SIGTERM mit einem eigenen Exitcode (42), quittiert per Datei.
fn term_exit_42(bereit: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::process::CommandExt;
    let fehler = Command::new("/bin/sh")
        .arg("-c")
        .arg("trap 'exit 42' TERM; : > \"$1\"; while :; do sleep 0.05; done")
        .arg("sh")
        .arg(bereit.unwrap_or("/dev/null"))
        .exec();
    Err(Box::new(fehler))
}

/// Ignoriert SIGTERM, quittiert per Datei und haengt (ersetzt den Prozess
/// durch `sleep`; ignorierte Signale bleiben ueber exec erhalten).
fn haengt_ignoriert_term(bereit: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::process::CommandExt;
    let fehler = Command::new("/bin/sh")
        .arg("-c")
        .arg("trap '' TERM; : > \"$1\"; exec sleep 3600")
        .arg("sh")
        .arg(bereit.unwrap_or("/dev/null"))
        .exec();
    Err(Box::new(fehler))
}

fn enkel_setsid(pid_datei: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let pid = starte_enkel("haengt")?;
    if let Some(pfad) = pid_datei {
        schreibe_enkel(pfad, pid)?;
    }
    println!("ENKEL {pid}");
    io::stdout().flush()?;
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

/// Startet einen Enkel, der auf SIGTERM endet, und beendet sich sofort.
fn enkel_dann_exit(pid_datei: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let pid = starte_enkel("haengt")?;
    if let Some(pfad) = pid_datei {
        schreibe_enkel(pfad, pid)?;
    }
    std::process::exit(0);
}

fn enkel_ignoriert_term(pid_datei: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let pid = starte_enkel_ignoriert_term()?;
    if let Some(pfad) = pid_datei {
        schreibe_enkel(pfad, pid)?;
    }
    std::process::exit(0);
}

fn starte_enkel(modus: &str) -> io::Result<u32> {
    let eigenes = env::current_exe()?;
    let child = Command::new("/usr/bin/setsid")
        .arg(eigenes)
        .arg(modus)
        .spawn()?;
    Ok(child.id())
}

/// Startet einen Enkel, der SIGTERM ignoriert, und kehrt erst zurueck, wenn
/// die Shell `trap '' TERM` ausgefuehrt hat. Ohne diese Quittung kann das
/// SIGTERM des Supervisors unter Last vor dem `trap` eintreffen und den Enkel
/// regulaer beenden; dann waere kein `cgroup.kill` noetig.
fn starte_enkel_ignoriert_term() -> io::Result<u32> {
    let mut child = Command::new("/usr/bin/setsid")
        .arg("/bin/sh")
        .arg("-c")
        .arg("trap '' TERM; echo bereit; exec sleep 3600 >/dev/null")
        .stdout(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let mut quittung = String::new();
    if let Some(stdout) = child.stdout.take() {
        io::BufReader::new(stdout).read_line(&mut quittung)?;
    }
    if quittung.trim_end() != "bereit" {
        return Err(io::Error::other("grandchild did not acknowledge trap"));
    }
    Ok(pid)
}

fn schreibe_enkel(pfad: &str, pid: u32) -> Result<(), Box<dyn std::error::Error>> {
    let mut datei = OpenOptions::new().create(true).append(true).open(pfad)?;
    writeln!(datei, "ENKEL {pid}")?;
    Ok(())
}

fn rohstrom_test() -> Result<(), Box<dyn std::error::Error>> {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut ausgabe_stdout = BufWriter::new(stdout.lock());
    let mut ausgabe_stderr = BufWriter::new(stderr.lock());
    ausgabe_stdout.write_all(b"zeile1\n")?;
    ausgabe_stdout.write_all(b"letzte_ohne_newline")?;
    ausgabe_stdout.flush()?;
    ausgabe_stderr.write_all(&b"b".repeat(300))?;
    ausgabe_stderr.write_all(b"\n")?;
    ausgabe_stderr.flush()?;
    Ok(())
}

fn drucke_env() -> Result<(), Box<dyn std::error::Error>> {
    let mut variablen: Vec<(OsString, OsString)> = env::vars_os().collect();
    variablen.sort();
    let stdout = io::stdout();
    let mut ausgabe = BufWriter::new(stdout.lock());
    for (name, wert) in variablen {
        writeln!(
            ausgabe,
            "{}={}",
            name.to_string_lossy(),
            wert.to_string_lossy()
        )?;
    }
    ausgabe.flush()?;
    Ok(())
}

fn kurz_ohne_newline() -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = io::stdout();
    stdout.write_all(b"x")?;
    stdout.flush()?;
    Ok(())
}

fn supervisor(argumente: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let pid_datei = argumente.get(2).map(String::as_str).unwrap_or("");
    let cgroup_wurzel = argumente
        .get(3)
        .map(String::as_str)
        .unwrap_or("/sys/fs/cgroup");
    let mut konfiguration = basis_konfiguration(cgroup_wurzel, pid_datei);
    for wert in argumente.iter().skip(4) {
        konfiguration.argumente.push(OsString::from(wert));
    }
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let _ergebnis = supervisor.laufen(VerwerfeZiel, &abbruch)?;
    Ok(())
}

fn supervisor_env(argumente: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let ausgabe = argumente.get(2).map(String::as_str).unwrap_or("");
    let cgroup_wurzel = argumente
        .get(3)
        .map(String::as_str)
        .unwrap_or("/sys/fs/cgroup");
    let mut konfiguration = basis_konfiguration(cgroup_wurzel, "");
    konfiguration.env_erlaubt.insert("PATH".to_owned());
    konfiguration
        .env_erlaubt
        .insert("KALNOR_TEST_ALLOWED".to_owned());
    konfiguration
        .env_explizit
        .insert("KALNOR_TEST_SET".to_owned(), "1".to_owned());
    for wert in argumente.iter().skip(4) {
        konfiguration.argumente.push(OsString::from(wert));
    }
    let datei = File::create(ausgabe)?;
    let ziel = Arc::new(Mutex::new(DateiZiel {
        datei: BufWriter::new(datei),
    }));
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let _ergebnis = supervisor.laufen(Arc::clone(&ziel), &abbruch)?;
    if let Ok(mut ziel) = ziel.lock() {
        ziel.datei.flush()?;
    }
    Ok(())
}

fn basis_konfiguration(cgroup_wurzel: &str, pid_datei: &str) -> SupervisorKonfiguration {
    let programm = env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let trampolin = env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let mut konfiguration = SupervisorKonfiguration::neu(programm, trampolin, neue_run_id());
    konfiguration.cgroup_wurzel = PathBuf::from(cgroup_wurzel);
    if !pid_datei.is_empty() {
        konfiguration.pid_datei = Some(PathBuf::from(pid_datei));
    }
    konfiguration
}

fn neue_run_id() -> RunId {
    match RunId::neu() {
        Ok(id) => id,
        Err(fehler) => {
            eprintln!("generate RunId: {fehler}");
            std::process::exit(1);
        }
    }
}

struct VerwerfeZiel;

impl ZeilenZiel for VerwerfeZiel {
    fn zeile(&mut self, _zeile: Zeile) {}
}

struct DateiZiel {
    datei: BufWriter<File>,
}

impl ZeilenZiel for DateiZiel {
    fn zeile(&mut self, zeile: Zeile) {
        let _ = self.datei.write_all(&zeile.inhalt);
        let _ = self.datei.write_all(b"\n");
    }
}
