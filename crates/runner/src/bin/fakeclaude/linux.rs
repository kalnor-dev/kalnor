//! Test-Hilfsbinary: spielt eine Testdatei als Claude-Strom ab.
//!
//! Modi: `haengt` (endlos), `abspielen <datei> [delay_ms] [exit_code] [hang]`
//! und der Standardmodus, der den Prompt (`-p <wert>`) als Pfad oder als
//! `haengt` deutet. Zusaetzlich versteht der Prompt die Praefixe
//! `stderr:<datei>` (Zeilen auf stderr), `beide:<stdout>|<stderr>` und
//! `exit:<code>` (endet sofort ohne Ausgabe mit diesem Exitcode).

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::thread;
use std::time::Duration;

use kalnor_runner::{TRAMPOLIN_MARKER, trampolin_ausfuehren};

#[path = "../gemeinsam/mcp_client.rs"]
mod mcp_testclient;

pub(super) fn main() {
    let argumente: Vec<String> = env::args().collect();
    if argumente.get(1).map(String::as_str) == Some(TRAMPOLIN_MARKER) {
        let os_argumente: Vec<OsString> = env::args_os().collect();
        trampolin_ausfuehren(os_argumente);
    }
    match argumente.get(1).map(String::as_str) {
        Some("haengt") => haengt(),
        Some("abspielen") => abspielen(&argumente),
        _ => standardmodus(&argumente),
    }
}

fn standardmodus(argumente: &[String]) -> ! {
    let prompt = prompt_aus(argumente);
    if prompt == "haengt" {
        haengt();
    }
    if let Some(code) = prompt.strip_prefix("exit:") {
        std::process::exit(code.parse().unwrap_or(1));
    }
    if let Some(skript) = prompt.strip_prefix("mcp:") {
        mcp_client(argumente, skript);
    }
    if let Some(liste) = prompt.strip_prefix("env:") {
        drucke_ausgewaehlte_env(liste);
    }
    if let Some(pfad) = prompt.strip_prefix("stderr:") {
        abspielen_pfad(pfad, 0, 0, false, Ausgabe::Stderr);
    }
    if let Some(rest) = prompt.strip_prefix("langsam:") {
        let (delay, pfad) = rest.split_once(':').unwrap_or((rest, ""));
        // Follow-up requests append context after a newline. Keep the fixture
        // target path on its first line so the appended prompt does not become
        // part of the filename.
        let pfad = pfad.lines().next().unwrap_or("");
        let delay_ms: u64 = delay.parse().unwrap_or(0);
        abspielen_pfad(pfad, delay_ms, 0, false, Ausgabe::Stdout);
    }
    if let Some(beide) = prompt.strip_prefix("beide:") {
        let (stdout_pfad, stderr_pfad) = beide.split_once('|').unwrap_or((beide, ""));
        abspielen_stdout_und_stderr(stdout_pfad, stderr_pfad);
    }
    abspielen_pfad(&prompt, 0, 0, false, Ausgabe::Stdout);
}

/// Spielt den MCP-Client von claude: startet den Server aus `--mcp-config`.
fn mcp_client(argumente: &[String], skript: &str) -> ! {
    let konfig = argumente
        .iter()
        .position(|a| a == "--mcp-config")
        .and_then(|i| argumente.get(i + 1))
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
        .unwrap_or_default();
    let server = konfig["mcpServers"]["kalnor"].clone();
    let mut konfig = konfig;
    konfig["argv"] = serde_json::json!(argumente);
    let args: Vec<String> = server["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect();
    let strom = mcp_testclient::ausfuehren(
        skript,
        konfig,
        server["command"].as_str().unwrap_or("false"),
        &args,
    );
    abspielen_pfad(&strom, 0, 0, false, Ausgabe::Stdout);
}

fn drucke_ausgewaehlte_env(liste: &str) -> ! {
    let namen: Vec<&str> = liste
        .split(',')
        .map(str::trim)
        .filter(|teil| !teil.is_empty())
        .collect();
    let stdout = io::stdout();
    let mut ausgabe = BufWriter::new(stdout.lock());
    for name in namen {
        let zeile = match std::env::var_os(name) {
            Some(wert) => format!("{name}={}", wert.to_string_lossy()),
            None => format!("{name}=<unset>"),
        };
        if writeln!(ausgabe, "{zeile}").is_err() {
            break;
        }
    }
    let _ = ausgabe.flush();
    std::process::exit(0);
}

fn prompt_aus(argumente: &[String]) -> String {
    for (position, argument) in argumente.iter().enumerate() {
        if argument == "-p" {
            return argumente.get(position + 1).cloned().unwrap_or_default();
        }
    }
    String::new()
}

#[derive(Clone, Copy)]
enum Ausgabe {
    Stdout,
    Stderr,
}

fn abspielen(argumente: &[String]) -> ! {
    let pfad = argumente.get(2).map(String::as_str).unwrap_or("");
    let delay_ms: u64 = argumente
        .get(3)
        .and_then(|wert| wert.parse().ok())
        .unwrap_or(0);
    let exit_code: i32 = argumente
        .get(4)
        .and_then(|wert| wert.parse().ok())
        .unwrap_or(0);
    let haengen = argumente.get(5).map(String::as_str) == Some("1");
    abspielen_pfad(pfad, delay_ms, exit_code, haengen, Ausgabe::Stdout);
}

fn abspielen_stdout_und_stderr(stdout_pfad: &str, stderr_pfad: &str) -> ! {
    let stdout_inhalt = lese_inhalt(stdout_pfad);
    let stderr_inhalt = lese_inhalt(stderr_pfad);

    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut stdout_ausgabe = BufWriter::new(stdout.lock());
    let mut stderr_ausgabe = BufWriter::new(stderr.lock());

    for zeile in stdout_inhalt.lines() {
        if writeln!(stdout_ausgabe, "{zeile}").is_err() || stdout_ausgabe.flush().is_err() {
            break;
        }
    }
    for zeile in stderr_inhalt.lines() {
        if writeln!(stderr_ausgabe, "{zeile}").is_err() || stderr_ausgabe.flush().is_err() {
            break;
        }
    }
    let _ = stdout_ausgabe.flush();
    let _ = stderr_ausgabe.flush();
    std::process::exit(0);
}

fn abspielen_pfad(pfad: &str, delay_ms: u64, exit_code: i32, haengen: bool, kanal: Ausgabe) -> ! {
    let inhalt = lese_inhalt(pfad);
    let mut ausgabe: Box<dyn Write> = match kanal {
        Ausgabe::Stdout => Box::new(BufWriter::new(io::stdout().lock())),
        Ausgabe::Stderr => Box::new(BufWriter::new(io::stderr().lock())),
    };
    for zeile in inhalt.lines() {
        if writeln!(ausgabe, "{zeile}").is_err() || ausgabe.flush().is_err() {
            break;
        }
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    let _ = ausgabe.flush();
    if haengen {
        haengt();
    }
    std::process::exit(exit_code);
}

fn lese_inhalt(pfad: &str) -> String {
    match fs::read_to_string(pfad) {
        Ok(inhalt) => inhalt,
        Err(fehler) => {
            eprintln!("fakeclaude: {fehler}");
            std::process::exit(1);
        }
    }
}

fn haengt() -> ! {
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}
