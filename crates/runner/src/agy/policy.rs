//! Abo-Policy und bereinigte Umgebung fuer den `agy`-Kindprozess.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;

use serde_json::Value;

use crate::gateway::{
    AGY_AUSFUEHREN_WERKZEUGE, AGY_GESPERRTE_WERKZEUGE, AGY_GESPERRTE_WERKZEUGE_ERWEITERT,
    AGY_LESEN_WERKZEUGE, AGY_MCP_WERKZEUGE, AGY_SCHREIBEN_WERKZEUGE,
};

/// Umgebungsvariablen, die vom Supervisor fuer `agy` uebernommen werden.
///
/// Allowlist ohne `XDG_RUNTIME_DIR` und ohne API-Schluessel/ADC-Variablen.
pub fn agy_env_erlaubt() -> BTreeSet<String> {
    [
        "HOME", "PATH", "LANG", "LC_ALL", "LC_CTYPE", "USER", "LOGNAME", "SHELL", "TERM", "TMPDIR",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Explizit gesetzte Umgebungsvariablen fuer `agy` in der Sandbox.
pub fn agy_env_explizit() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("SHELL".to_owned(), "/usr/bin/bash".to_owned()),
        ("TMPDIR".to_owned(), "/tmp".to_owned()),
    ])
}

/// Baut die effektive Kind-Umgebung aus Allowlist und expliziten Werten.
pub fn agy_kind_env() -> BTreeMap<String, String> {
    let mut umgebung = BTreeMap::new();
    for name in agy_env_erlaubt() {
        if let Some(wert) = std::env::var_os(&name) {
            umgebung.insert(name, wert.to_string_lossy().into_owned());
        }
    }
    for (name, wert) in agy_env_explizit() {
        umgebung.insert(name, wert);
    }
    umgebung
}

const VERBOTENE_ENV_PRAEFIXE: [&str; 5] =
    ["GEMINI_", "GOOGLE_", "ANTHROPIC_", "OPENAI_", "VERTEX_"];

const VERBOTENE_FLAGS: [&str; 4] = [
    "--dangerously-skip-permissions",
    "--yolo",
    "--remote-control",
    "--remote-agent",
];

/// Prueft die `agy`-Abo-Policy. Liefert Verstoss-Marker (ASCII); leer heisst sauber.
pub fn pruefe_agy_policy(args: &[OsString], env: &BTreeMap<String, String>) -> Vec<String> {
    let mut verstoesse = Vec::new();

    for name in env.keys() {
        if VERBOTENE_ENV_PRAEFIXE.iter().any(|p| name.starts_with(p))
            || name == "AGY_ADC_AUTH"
            || name == "XDG_RUNTIME_DIR"
        {
            verstoesse.push(marker(name));
        }
    }
    if let Some(dbus) = env.get("DBUS_SESSION_BUS_ADDRESS")
        && dbus != "unix:path=/tmp/agy-bus"
    {
        verstoesse.push(marker("DBUS_SESSION_BUS_ADDRESS"));
    }

    let argumente: Vec<String> = args
        .iter()
        .map(|wert| wert.to_string_lossy().into_owned())
        .collect();

    for flag in VERBOTENE_FLAGS {
        if argumente
            .iter()
            .any(|wert| wert == flag || wert.starts_with(&format!("{flag}=")))
        {
            verstoesse.push(marker(flag));
        }
    }

    let mode_vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--mode" || a.starts_with("--mode="))
        .map(|(i, _)| i)
        .collect();
    let mode_wert = |idx: usize| -> String {
        if argumente[idx] == "--mode" {
            argumente.get(idx + 1).cloned().unwrap_or_default()
        } else {
            argumente[idx]
                .strip_prefix("--mode=")
                .unwrap_or_default()
                .to_owned()
        }
    };
    for &idx in &mode_vorkommen {
        match mode_wert(idx).as_str() {
            "plan" | "accept-edits" | "auto" => {}
            _ => verstoesse.push("mode_invalid".to_owned()),
        }
    }
    let effektiver_mode: Option<String> = match mode_vorkommen.as_slice() {
        [] => None,
        [idx] => Some(mode_wert(*idx)),
        _ => {
            verstoesse.push("mode_duplicate".to_owned());
            None
        }
    };

    if !hat_output_stream_json(&argumente) {
        verstoesse.push("missing_output_format_stream_json".to_owned());
    }

    verstoesse.extend(pruefe_input_format(&argumente));
    verstoesse.extend(pruefe_agent(&argumente));
    verstoesse.extend(pruefe_settings(&argumente, effektiver_mode.as_deref()));
    verstoesse.extend(crate::gemeinsam::pruefe_egress_proxy_env(env));

    verstoesse
}

fn hat_output_stream_json(argumente: &[String]) -> bool {
    let vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--output-format" || a.starts_with("--output-format="))
        .map(|(i, _)| i)
        .collect();
    vorkommen.len() == 1
        && argumente[vorkommen[0]] == "--output-format"
        && argumente.get(vorkommen[0] + 1).map(String::as_str) == Some("stream-json")
}

fn pruefe_input_format(argumente: &[String]) -> Vec<String> {
    let vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--input-format" || a.starts_with("--input-format="))
        .map(|(i, _)| i)
        .collect();
    if vorkommen.is_empty() {
        return Vec::new();
    }
    let ok = vorkommen.len() == 1
        && argumente[vorkommen[0]] == "--input-format"
        && argumente.get(vorkommen[0] + 1).map(String::as_str) == Some("stream-json");
    if ok {
        Vec::new()
    } else {
        vec!["input_format".to_owned()]
    }
}

fn pruefe_agent(argumente: &[String]) -> Vec<String> {
    let vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--agent" || a.starts_with("--agent="))
        .map(|(i, _)| i)
        .collect();
    if vorkommen.is_empty() {
        return Vec::new();
    }
    if vorkommen.len() != 1 || argumente[vorkommen[0]] != "--agent" {
        return vec!["agent".to_owned()];
    }
    let Some(wert) = argumente.get(vorkommen[0] + 1) else {
        return vec!["agent".to_owned()];
    };
    let ok = !wert.is_empty()
        && !wert.starts_with('-')
        && wert.len() <= 64
        && wert
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Vec::new()
    } else {
        vec!["agent".to_owned()]
    }
}

fn pruefe_settings(argumente: &[String], mode: Option<&str>) -> Vec<String> {
    let vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--settings" || a.starts_with("--settings="))
        .map(|(i, _)| i)
        .collect();
    if vorkommen.is_empty() {
        return vec!["missing_settings".to_owned()];
    }
    if vorkommen.len() != 1 || argumente[vorkommen[0]] != "--settings" {
        return vec!["settings".to_owned()];
    }
    let Some(pfad_str) = argumente.get(vorkommen[0] + 1) else {
        return vec!["settings".to_owned()];
    };
    let pfad = Path::new(pfad_str);
    if pfad_str.starts_with('-') || !pfad.is_absolute() {
        return vec!["settings".to_owned()];
    }
    let Ok(inhalt) = std::fs::read_to_string(pfad) else {
        return vec!["settings_unreadable".to_owned()];
    };
    let Ok(wert) = serde_json::from_str::<Value>(&inhalt) else {
        return vec!["settings_invalid_json".to_owned()];
    };
    pruefe_agy_settings_wert(&wert, mode)
}

/// Prueft den geparsten JSON-Inhalt der `--settings`-Datei gegen das erlaubte Schema.
#[must_use]
pub fn pruefe_agy_settings_wert(wert: &Value, mode: Option<&str>) -> Vec<String> {
    let Some(objekt) = wert.as_object() else {
        return vec!["settings_not_object".to_owned()];
    };
    if !objekt
        .keys()
        .all(|k| k == "permissions" || k == "enableTerminalSandbox")
    {
        return vec!["settings_unknown_key".to_owned()];
    }
    if objekt.get("enableTerminalSandbox").and_then(Value::as_bool) != Some(true) {
        return vec!["settings_terminal_sandbox".to_owned()];
    }
    let Some(perms) = objekt.get("permissions").and_then(Value::as_object) else {
        return vec!["settings_permissions".to_owned()];
    };
    if !perms.keys().all(|k| k == "allow" || k == "deny") {
        return vec!["settings_permissions_key".to_owned()];
    }
    let Some(allow) = string_liste(perms.get("allow")) else {
        return vec!["settings_allow".to_owned()];
    };
    let Some(deny) = string_liste(perms.get("deny")) else {
        return vec!["settings_deny".to_owned()];
    };

    let nur_lesend = matches!(mode, None | Some("plan"));
    for werkzeug in &allow {
        if !erlaubtes_werkzeug(werkzeug) {
            return vec!["settings_forbidden_tool".to_owned()];
        }
        if AGY_GESPERRTE_WERKZEUGE.contains(&werkzeug.as_str())
            || AGY_GESPERRTE_WERKZEUGE_ERWEITERT.contains(&werkzeug.as_str())
        {
            return vec!["settings_forbidden_tool".to_owned()];
        }
        if nur_lesend
            && (AGY_SCHREIBEN_WERKZEUGE.contains(&werkzeug.as_str())
                || AGY_AUSFUEHREN_WERKZEUGE.contains(&werkzeug.as_str()))
        {
            return vec!["settings_plan_write_tool".to_owned()];
        }
    }

    if nur_lesend {
        for pflicht_deny in AGY_SCHREIBEN_WERKZEUGE
            .iter()
            .chain(AGY_AUSFUEHREN_WERKZEUGE.iter())
        {
            if !deny.iter().any(|w| w == pflicht_deny) {
                return vec!["settings_plan_missing_deny".to_owned()];
            }
        }
    } else if mode == Some("accept-edits") {
        if allow
            .iter()
            .any(|w| AGY_AUSFUEHREN_WERKZEUGE.contains(&w.as_str()))
        {
            return vec!["settings_accept_edits_exec_tool".to_owned()];
        }
    } else if mode == Some("auto") && !allow.iter().any(|w| w == "run_command") {
        return vec!["mode_auto_without_exec".to_owned()];
    }

    Vec::new()
}

fn erlaubtes_werkzeug(name: &str) -> bool {
    AGY_LESEN_WERKZEUGE.contains(&name)
        || AGY_SCHREIBEN_WERKZEUGE.contains(&name)
        || AGY_AUSFUEHREN_WERKZEUGE.contains(&name)
        || AGY_MCP_WERKZEUGE.contains(&name)
}

fn string_liste(wert: Option<&Value>) -> Option<Vec<String>> {
    let arr = wert?.as_array()?;
    let mut aus = Vec::with_capacity(arr.len());
    for eintrag in arr {
        aus.push(eintrag.as_str()?.to_owned());
    }
    Some(aus)
}

fn marker(name: &str) -> String {
    name.trim_start_matches('-')
        .replace('-', "_")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::Path;

    use super::{agy_env_erlaubt, agy_env_explizit, pruefe_agy_policy, pruefe_agy_settings_wert};
    use crate::gateway::{AgyStufe, agy_settings_json};

    fn saubere_args(settings_pfad: &Path) -> Vec<OsString> {
        vec![
            OsString::from("-p"),
            OsString::from("prompt"),
            OsString::from("--output-format"),
            OsString::from("stream-json"),
            OsString::from("--sandbox"),
            OsString::from("--settings"),
            settings_pfad.as_os_str().to_owned(),
        ]
    }

    fn schreibe_settings(dir: &Path, json: &str) -> std::path::PathBuf {
        let p = dir.join("settings.json");
        std::fs::write(&p, json).unwrap();
        p
    }

    #[test]
    fn allowlist_enthaelt_kein_dbus_und_kein_xdg_runtime_dir() {
        let erlaubt = agy_env_erlaubt();
        assert!(!erlaubt.contains("DBUS_SESSION_BUS_ADDRESS"));
        assert!(!erlaubt.contains("XDG_RUNTIME_DIR"));
        assert!(!erlaubt.contains("GEMINI_API_KEY"));
        let explizit = agy_env_explizit();
        assert_eq!(explizit.get("TMPDIR").map(String::as_str), Some("/tmp"));
        assert!(!explizit.contains_key("XDG_RUNTIME_DIR"));
    }

    #[test]
    fn dbus_adresse_wird_auf_isolierten_bus_beschraenkt() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = schreibe_settings(dir.path(), &agy_settings_json(AgyStufe::Lesen, true, true));
        let args = saubere_args(&pfad);

        let ok_env = BTreeMap::from([(
            "DBUS_SESSION_BUS_ADDRESS".to_owned(),
            "unix:path=/tmp/agy-bus".to_owned(),
        )]);
        assert!(pruefe_agy_policy(&args, &ok_env).is_empty());

        for falsch in [
            "unix:abstract=/tmp/dbus-host",
            "unix:path=/run/user/1000/bus",
            "",
        ] {
            let env = BTreeMap::from([("DBUS_SESSION_BUS_ADDRESS".to_owned(), falsch.to_owned())]);
            let v = pruefe_agy_policy(&args, &env);
            assert!(
                v.contains(&"dbus_session_bus_address".to_owned()),
                "D-Bus {falsch} muss abgelehnt werden: {v:?}"
            );
        }
    }

    #[test]
    fn doppeltes_mode_flag_wird_abgelehnt() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = schreibe_settings(dir.path(), &agy_settings_json(AgyStufe::Lesen, false, true));
        let mut args = saubere_args(&pfad);
        args.push(OsString::from("--mode"));
        args.push(OsString::from("plan"));
        assert!(pruefe_agy_policy(&args, &BTreeMap::new()).is_empty());

        args.push(OsString::from("--mode"));
        args.push(OsString::from("plan"));
        let v = pruefe_agy_policy(&args, &BTreeMap::new());
        assert!(v.contains(&"mode_duplicate".to_owned()), "{v:?}");

        let mut args_eq = saubere_args(&pfad);
        args_eq.push(OsString::from("--mode=accept-edits"));
        args_eq.push(OsString::from("--mode=accept-edits"));
        let v_eq = pruefe_agy_policy(&args_eq, &BTreeMap::new());
        assert!(v_eq.contains(&"mode_duplicate".to_owned()), "{v_eq:?}");
    }

    #[test]
    fn saubere_argumente_und_umgebung_sind_ok() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = schreibe_settings(dir.path(), &agy_settings_json(AgyStufe::Lesen, true, true));
        assert!(pruefe_agy_policy(&saubere_args(&pfad), &BTreeMap::new()).is_empty());
    }

    #[test]
    fn verbotene_env_variablen_schlagen_an() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = schreibe_settings(dir.path(), &agy_settings_json(AgyStufe::Lesen, false, true));
        let args = saubere_args(&pfad);

        for name in [
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "VERTEX_PROJECT",
            "AGY_ADC_AUTH",
            "XDG_RUNTIME_DIR",
        ] {
            let env = BTreeMap::from([(name.to_owned(), "wert".to_owned())]);
            let v = pruefe_agy_policy(&args, &env);
            assert!(
                v.contains(&name.to_ascii_lowercase()),
                "env {name} muss abgelehnt werden: {v:?}"
            );
        }
    }

    #[test]
    fn verbotene_flags_und_auto_modus_schlagen_an() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = schreibe_settings(dir.path(), &agy_settings_json(AgyStufe::Lesen, false, true));

        for flag in [
            "--dangerously-skip-permissions",
            "--yolo",
            "--remote-control",
            "--remote-agent",
        ] {
            let mut args = saubere_args(&pfad);
            args.push(OsString::from(flag));
            assert!(
                !pruefe_agy_policy(&args, &BTreeMap::new()).is_empty(),
                "{flag}"
            );
        }

        for auto in [vec!["--mode", "auto"], vec!["--mode=auto"]] {
            let mut args = saubere_args(&pfad);
            args.extend(auto.iter().map(OsString::from));
            assert!(
                pruefe_agy_policy(&args, &BTreeMap::new())
                    .contains(&"mode_auto_without_exec".to_owned()),
                "{auto:?}"
            );
        }

        let pfad_exec = schreibe_settings(
            dir.path(),
            &agy_settings_json(AgyStufe::Ausfuehren, false, true),
        );
        let mut args_exec = saubere_args(&pfad_exec);
        args_exec.extend(["--mode", "auto"].iter().map(OsString::from));
        assert!(pruefe_agy_policy(&args_exec, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn pflichtflags_und_settings_schema_werden_geprueft() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = schreibe_settings(dir.path(), &agy_settings_json(AgyStufe::Lesen, false, true));

        // Fehlendes --output-format stream-json.
        let ohne_out: Vec<OsString> = saubere_args(&pfad)
            .into_iter()
            .filter(|a| a != "--output-format" && a != "stream-json")
            .collect();
        assert!(
            pruefe_agy_policy(&ohne_out, &BTreeMap::new())
                .contains(&"missing_output_format_stream_json".to_owned())
        );

        // --settings= wird abgelehnt.
        let mut eq = vec![
            OsString::from("-p"),
            OsString::from("p"),
            OsString::from("--output-format"),
            OsString::from("stream-json"),
            OsString::from("--mode"),
            OsString::from("plan"),
            OsString::from(format!("--settings={}", pfad.display())),
        ];
        assert!(pruefe_agy_policy(&eq, &BTreeMap::new()).contains(&"settings".to_owned()));

        // Zweimal --settings wird abgelehnt.
        eq.push(OsString::from("--settings"));
        eq.push(pfad.as_os_str().to_owned());
        assert!(pruefe_agy_policy(&eq, &BTreeMap::new()).contains(&"settings".to_owned()));

        // Manipulation der settings-Datei: mcpServers, sandbox=false oder Schreibtool ohne accept-edits.
        for bad in [
            r#"{"enableTerminalSandbox":false,"permissions":{"allow":[],"deny":[]}}"#,
            r#"{"enableTerminalSandbox":true,"mcpServers":{},"permissions":{"allow":[],"deny":[]}}"#,
            r#"{"enableTerminalSandbox":true,"permissions":{"allow":["search_web"],"deny":[]}}"#,
            r#"{"enableTerminalSandbox":true,"permissions":{"allow":["write_to_file"],"deny":[]}}"#,
            r#"{"enableTerminalSandbox":true,"permissions":{"allow":["write_file"],"deny":[]}}"#,
            r#"{"enableTerminalSandbox":true,"permissions":{"allow":["edit_file"],"deny":[]}}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(bad).unwrap();
            assert!(!pruefe_agy_settings_wert(&v, None).is_empty(), "{bad}");
            assert!(
                !pruefe_agy_settings_wert(&v, Some("plan")).is_empty(),
                "{bad}"
            );
        }

        let mut ok_agent = saubere_args(&pfad);
        ok_agent.push(OsString::from("--agent"));
        ok_agent.push(OsString::from("orchestrator_1.0"));
        assert!(pruefe_agy_policy(&ok_agent, &BTreeMap::new()).is_empty());

        for bad_agent in [
            vec!["--agent=x"],
            vec!["--agent"],
            vec!["--agent", "-x"],
            vec!["--agent", "mit leerzeichen"],
            vec!["--agent", "a", "--agent", "b"],
        ] {
            let mut bad_args = saubere_args(&pfad);
            bad_args.extend(bad_agent.iter().map(OsString::from));
            assert!(
                pruefe_agy_policy(&bad_args, &BTreeMap::new()).contains(&"agent".to_owned()),
                "{bad_agent:?}"
            );
        }

        // Ohne --mode lehnt pruefe_agy_policy Schreiben-Settings ebenfalls ab.
        let pfad_write = schreibe_settings(
            dir.path(),
            &agy_settings_json(AgyStufe::Schreiben, false, true),
        );
        assert!(
            pruefe_agy_policy(&saubere_args(&pfad_write), &BTreeMap::new())
                .contains(&"settings_plan_write_tool".to_owned())
        );
        let mut args_accept = saubere_args(&pfad_write);
        args_accept.push(OsString::from("--mode"));
        args_accept.push(OsString::from("accept-edits"));
        assert!(pruefe_agy_policy(&args_accept, &BTreeMap::new()).is_empty());

        let ok_env = BTreeMap::from([(
            "HTTPS_PROXY".to_owned(),
            "http://127.0.0.1:43210".to_owned(),
        )]);
        assert!(pruefe_agy_policy(&args_accept, &ok_env).is_empty());
        let bad_env = BTreeMap::from([(
            "HTTP_PROXY".to_owned(),
            "http://evil.example:8080".to_owned(),
        )]);
        assert!(pruefe_agy_policy(&args_accept, &bad_env).contains(&"egress_proxy".to_owned()));
    }
}
