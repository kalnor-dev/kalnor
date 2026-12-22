//! Antigravity PreToolUse-Eingabe und JSON-Entscheidung fuer die Aenderungsguards.

use std::io::{self, Read, Write};
use std::path::Path;

use serde_json::{Value, json};

const MAX_INPUT: u64 = 1024 * 1024;

fn ist_absoluter_pfad(pfad: &&str) -> bool {
    !pfad.chars().any(char::is_control) && Path::new(pfad).is_absolute()
}

fn claude_payload(data: &Value) -> Result<Option<Value>, &'static str> {
    let aufruf = data.get("toolCall").ok_or("toolCall fehlt")?;
    let name = aufruf["name"].as_str().ok_or("toolCall.name fehlt")?;
    let args = &aufruf["args"];
    if name == "run_command" {
        let command = args["CommandLine"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .ok_or("toolCall.args.CommandLine fehlt oder ist ungueltig")?;
        // Wenn der Toolaufruf ein explizites Cwd uebergibt, gilt nur dieses
        // (bei ungueltigem Wert fail-closed, kein Rueckfall). Fehlt der
        // Schluessel Cwd im Tool-Schema (z. B. Antigravity run_command), gilt
        // das absolute Sitzungsverzeichnis `data["cwd"]`.
        let rohes_cwd = match args.as_object().and_then(|obj| obj.get("Cwd")) {
            Some(wert) => wert,
            None => &data["cwd"],
        };
        let cwd = rohes_cwd
            .as_str()
            .filter(ist_absoluter_pfad)
            .ok_or("toolCall.args.Cwd bzw. cwd fehlt oder ist kein absoluter Pfad")?;
        return Ok(Some(json!({
            "hook_event_name": "PreToolUse",
            "cwd": cwd,
            "tool_name": "Bash",
            "tool_input": {"command": command},
        })));
    }
    let claude_tool = match name {
        "write_file" => "Write",
        "edit_file" => "Edit",
        _ => return Ok(None),
    };
    let path = args["Path"]
        .as_str()
        .filter(ist_absoluter_pfad)
        .ok_or("toolCall.args.Path fehlt oder ist kein absoluter Pfad")?;
    let cwd = data["cwd"].as_str().unwrap_or("");
    Ok(Some(json!({
        "hook_event_name": "PreToolUse",
        "cwd": cwd,
        "tool_name": claude_tool,
        "tool_input": {"file_path": path},
    })))
}

fn verweigerung(grund: &str) -> Value {
    json!({"decision": "deny", "reason": grund})
}

/// Liest genau ein Antigravity-Ereignis mit hoechstens 1 MiB Eingabe.
///
/// Ohne lesbares JSON-Objekt ist keine sichere Dispatch-Entscheidung
/// moeglich. Die Antwort enthaelt dann weder Eingabefragmente noch
/// Details des Decoders oder des Eingabestroms.
pub(crate) fn lese_antwort(quelle: impl Read, dispatch: impl FnOnce(&Value) -> Value) -> Value {
    let mut input = Vec::new();
    if quelle.take(MAX_INPUT + 1).read_to_end(&mut input).is_err() {
        return verweigerung("Antigravity-Hook-Eingabe ist unlesbar");
    }
    if input.len() as u64 > MAX_INPUT {
        return verweigerung("Antigravity-Hook-Eingabe ueberschreitet 1 MiB");
    }
    match serde_json::from_slice::<Value>(&input) {
        Ok(data) if data.is_object() => dispatch(&data),
        _ => verweigerung("Antigravity-Hook-Eingabe ist kein gueltiges JSON-Objekt"),
    }
}

/// Uebersetzt einen PreToolUse-Aufruf und gibt Antigravity-Entscheidungs-JSON zurueck.
///
/// Die uebergebene Pruefung erhaelt nur ein uebersetzbares Ereignis. Ein
/// ungueltiges Shell-Cwd verweigert ohne Aufruf der Pruefung. Der Prozess
/// sendet die Antwort auf stdout mit Exit 0, auch bei `decision: deny`.
pub(crate) fn entscheidung(
    data: &Value,
    pruefen: impl FnOnce(&Value) -> Result<(), String>,
) -> Value {
    let ergebnis = match claude_payload(data) {
        Ok(Some(payload)) => pruefen(&payload),
        Ok(None) => Ok(()),
        Err(grund) => Err(grund.to_owned()),
    };
    match ergebnis {
        Ok(()) => json!({"decision": "ask"}),
        Err(grund) => verweigerung(&grund),
    }
}

/// Schreibt Antigravity-Antwort-JSON. Erst bei erfolgreicher Ausgabe gilt Exit 0.
///
/// # Errors
///
/// Gibt einen Fehler des Ausgabestroms zurueck.
pub(crate) fn antworte(mut ausgabe: impl Write, antwort: &Value) -> io::Result<i32> {
    writeln!(ausgabe, "{antwort}")?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(cwd: Value) -> Value {
        json!({
            "hookEventName": "PreToolUse",
            "cwd": "unmassgeblicher Hook-Arbeitsordner",
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "git status", "Cwd": cwd}
            }
        })
    }

    fn absoluter_testpfad() -> &'static str {
        if cfg!(windows) {
            r"C:\Synthetisch\Mit Leerzeichen"
        } else {
            "/synthetisch/mit Leerzeichen"
        }
    }

    #[test]
    fn arbeitsordner_des_aufrufs_hat_vorrang() {
        let ausfuehrung = absoluter_testpfad();
        let mut mit_sitzungsordner = cmd(json!(ausfuehrung));
        mit_sitzungsordner["cwd"] = json!(std::env::current_dir().unwrap());
        let mut ohne_sitzungsordner = cmd(json!(ausfuehrung));
        ohne_sitzungsordner.as_object_mut().unwrap().remove("cwd");
        for ereignis in [mit_sitzungsordner, ohne_sitzungsordner] {
            let antwort = entscheidung(&ereignis, |payload| {
                assert_eq!(payload["cwd"], ausfuehrung);
                assert_eq!(payload["tool_input"]["command"], "git status");
                Ok(())
            });
            assert_eq!(antwort, json!({"decision": "ask"}));
        }
    }

    #[test]
    fn fehlender_oder_ungueltiger_arbeitsordner_verweigert_ohne_pruefaufruf() {
        for mut ereignis in [
            cmd(json!(null)),
            cmd(json!(123)),
            cmd(json!("relativ")),
            cmd(json!("C:laufwerksrelativ")),
            cmd(json!("")),
        ] {
            ereignis["cwd"] = json!(std::env::current_dir().unwrap());
            let antwort = entscheidung(&ereignis, |_| panic!("Guard darf nicht aufgerufen werden"));
            assert_eq!(antwort["decision"], "deny");
            assert!(!antwort.to_string().contains("DO_NOT_ECHO"));
        }
        for sitzungs_cwd in [
            Value::Null,
            json!("relativ"),
            json!(format!("{}\nDO_NOT_ECHO", absoluter_testpfad())),
        ] {
            let mut ereignis = cmd(Value::Null);
            ereignis["cwd"] = sitzungs_cwd;
            ereignis["toolCall"]["args"]
                .as_object_mut()
                .unwrap()
                .remove("Cwd");
            let antwort = entscheidung(&ereignis, |_| panic!("Guard darf nicht aufgerufen werden"));
            assert_eq!(antwort["decision"], "deny");
            assert!(!antwort.to_string().contains("DO_NOT_ECHO"));
        }
    }

    #[test]
    fn ohne_tool_cwd_greift_absolutes_sitzungs_cwd() {
        let ausfuehrung = absoluter_testpfad();
        let mut ereignis = cmd(Value::Null);
        ereignis["cwd"] = json!(ausfuehrung);
        ereignis["toolCall"]["args"]
            .as_object_mut()
            .unwrap()
            .remove("Cwd");
        let antwort = entscheidung(&ereignis, |payload| {
            assert_eq!(payload["cwd"], ausfuehrung);
            assert_eq!(payload["tool_input"]["command"], "git status");
            Ok(())
        });
        assert_eq!(antwort, json!({"decision": "ask"}));
    }

    #[test]
    fn absoluter_pfad_mit_kontrollzeichen_verweigert_ohne_pruefaufruf() {
        let pfad = format!("{}\nDO_NOT_ECHO", absoluter_testpfad());
        assert!(Path::new(&pfad).is_absolute());
        let antwort = entscheidung(&cmd(json!(pfad)), |_| {
            panic!("Guard darf nicht aufgerufen werden")
        });
        assert_eq!(antwort["decision"], "deny");
        assert!(!antwort.to_string().contains("DO_NOT_ECHO"));
    }

    #[test]
    fn verweigerung_ist_stdout_json_und_erfolgreicher_prozessstatus() {
        let ereignis = cmd(Value::Null);
        let mut stdout = Vec::new();
        let antwort = entscheidung(&ereignis, |_| panic!("Guard darf nicht aufgerufen werden"));
        let exit = antworte(&mut stdout, &antwort).unwrap();
        assert_eq!(exit, 0);
        let decoded: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(decoded["decision"], "deny");
        assert!(stdout.ends_with(b"\n"));
    }

    #[test]
    fn eingabelimit_wird_in_bytes_und_vor_der_dispatch_pruefung_erzwungen() {
        let input = b"{}";
        for (groesse, erwartet) in [
            (MAX_INPUT - 1, "ask"),
            (MAX_INPUT, "ask"),
            (MAX_INPUT + 1, "deny"),
        ] {
            let mut daten = input.to_vec();
            daten.resize(groesse as usize, b' ');
            let antwort = lese_antwort(daten.as_slice(), |_| json!({"decision":"ask"}));
            assert_eq!(antwort["decision"], erwartet);
        }
    }
}
