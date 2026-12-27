//! Test-Hilfsbinary: spielt eine Testdatei als Codex-Strom ab.
//!
//! Der Aufruf entspricht dem von `codex exec [resume] ...`: das letzte
//! Argument ist der Prompt. Der Prompt wird als Pfad einer JSONL-Datei
//! gedeutet, die zeilenweise auf stdout ausgegeben wird (Exit 0). Praefixe:
//!
//! - `haengt`: endlos warten.
//! - `exit:<code>:<pfad>`: Datei abspielen, mit `<code>` beenden.
//! - `argv:`: je Argument eine Zeile `{"type":"fake.argv","arg":"..."}`,
//!   danach die Variablen aus `KALNOR_FAKE_ENV` (kommagetrennt) als
//!   `{"type":"fake.env","name":"..","wert":".."}`; dient der Pruefung von
//!   Argumenten und Umgebung.
//! - `pid:`: eine Zeile `{"type":"fake.pid","pid":<eigene PID>}`; in einer
//!   PID-Namespace-Sandbox (bwrap) ist die PID klein.
//! - `stderr:<pfad>`: Datei auf stderr statt stdout.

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
    let prompt = argumente.last().cloned().unwrap_or_default();
    if prompt == "haengt" {
        haengt();
    }
    if prompt == "argv:" {
        drucke_argv(&argumente);
    }
    if prompt == "pid:" {
        println!(
            "{}",
            serde_json::json!({ "type": "fake.pid", "pid": std::process::id() })
        );
        std::process::exit(0);
    }
    if let Some(skript) = prompt.strip_prefix("mcp:") {
        mcp_client(&argumente, skript);
    }
    if let Some(rest) = prompt.strip_prefix("exit:") {
        let (code, pfad) = rest.split_once(':').unwrap_or((rest, ""));
        spiele(pfad, code.parse().unwrap_or(1), false);
    }
    if let Some(pfad) = prompt.strip_prefix("stderr:") {
        spiele(pfad, 0, true);
    }
    spiele(&prompt, 0, false);
}

/// Spielt den MCP-Client von codex: liest `-c mcp_servers.*` (TOML-Werte, hier als
/// JSON lesbar), startet den Server `kalnor` und meldet alle `mcp_servers`-Schluessel.
fn mcp_client(argumente: &[String], skript: &str) -> ! {
    let mut schluessel = Vec::new();
    let mut command = String::new();
    let mut args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argumente.len() {
        if argumente[i] == "-c"
            && let Some(kv) = argumente.get(i + 1)
            && let Some((k, v)) = kv.split_once('=')
            && k.starts_with("mcp_servers")
        {
            schluessel.push(k.to_owned());
            match k {
                "mcp_servers.kalnor.command" => {
                    command = serde_json::from_str(v).unwrap_or_default();
                }
                "mcp_servers.kalnor.args" => {
                    args = serde_json::from_str(v).unwrap_or_default();
                }
                _ => {}
            }
        }
        i += 1;
    }
    let strom = mcp_testclient::ausfuehren(
        skript,
        serde_json::json!({"mcp_schluessel": schluessel}),
        &command,
        &args,
    );
    spiele(&strom, 0, false);
}

fn drucke_argv(argumente: &[String]) -> ! {
    let mut ausgabe = BufWriter::new(io::stdout().lock());
    for argument in argumente.iter().skip(1) {
        let zeile = serde_json::json!({ "type": "fake.argv", "arg": argument });
        let _ = writeln!(ausgabe, "{zeile}");
    }
    let liste = env::var("KALNOR_FAKE_ENV").unwrap_or_default();
    for name in liste.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let wert = env::var(name).unwrap_or_else(|_| "<unset>".to_owned());
        let zeile = serde_json::json!({ "type": "fake.env", "name": name, "wert": wert });
        let _ = writeln!(ausgabe, "{zeile}");
    }
    let _ = ausgabe.flush();
    std::process::exit(0);
}

fn spiele(pfad: &str, exit_code: i32, auf_stderr: bool) -> ! {
    let inhalt = match fs::read_to_string(pfad) {
        Ok(inhalt) => inhalt,
        Err(fehler) => {
            eprintln!("fakecodex: {fehler}");
            std::process::exit(1);
        }
    };
    let mut ausgabe: Box<dyn Write> = if auf_stderr {
        Box::new(BufWriter::new(io::stderr().lock()))
    } else {
        Box::new(BufWriter::new(io::stdout().lock()))
    };
    for zeile in inhalt.lines() {
        if writeln!(ausgabe, "{zeile}").is_err() || ausgabe.flush().is_err() {
            break;
        }
    }
    let _ = ausgabe.flush();
    std::process::exit(exit_code);
}

fn haengt() -> ! {
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}
