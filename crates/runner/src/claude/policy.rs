//! Abo-Policy und bereinigte Umgebung fuer den Kindprozess.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

/// Opt-in Schalter (`KALNOR_CLI_ALLOW_API_ENV=1`), mit dem Enterprise-Gateway- und
/// API-Umgebungsvariablen kontrolliert an den Claude-CLI-Kindprozess durchgereicht werden duerfen.
/// Standardmaessig aus (`!= "1"`), damit die Abo-Policy strikt bleibt.
pub const CLI_ALLOW_API_ENV: &str = "KALNOR_CLI_ALLOW_API_ENV";

const ENTERPRISE_API_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "AWS_REGION",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_PROFILE",
    "CLOUD_ML_REGION",
    "ANTHROPIC_VERTEX_PROJECT_ID",
];

/// Ob Enterprise-API-/Gateway-Umgebungsvariablen per `KALNOR_CLI_ALLOW_API_ENV=1` erlaubt sind.
#[must_use]
pub fn api_env_erlaubt() -> bool {
    std::env::var(CLI_ALLOW_API_ENV).ok().as_deref() == Some("1")
}

/// Umgebungsvariablen, die vom Supervisor uebernommen werden.
///
/// Die Liste ist eine Allowlist: Alles andere faellt weg. Marker einer
/// umgebenden Claude-Code-Sitzung (`CLAUDECODE`, `CLAUDE_CODE_*`,
/// `ANTHROPIC_*`) sind standardmaessig nie enthalten. Mit explizitem
/// `KALNOR_CLI_ALLOW_API_ENV=1` werden Enterprise-Gateway-/API-Variablen ergaenzt.
#[must_use]
pub fn env_erlaubt() -> BTreeSet<String> {
    env_erlaubt_mit(api_env_erlaubt())
}

/// Pure Variante von [`env_erlaubt`] fuer deterministische Tests ohne Prozess-Umgebungsaenderung.
#[must_use]
pub fn env_erlaubt_mit(allow_api_env: bool) -> BTreeSet<String> {
    let mut erlaubt: BTreeSet<String> = [
        // Login/OAuth des Abos liegt in ~/.claude und ~/.claude.json.
        "HOME", // Zum Finden von `claude` und der Werkzeuge.
        "PATH", // Locale.
        "LANG", "LC_ALL", "LC_CTYPE", // Identitaet fuer Login und Anzeige.
        "USER", "LOGNAME", // Das Bash-Werkzeug nutzt die Shell.
        "SHELL",   // Terminaldarstellung; unschaedlich im stream-json-Betrieb.
        "TERM",    // Temporare Dateien.
        "TMPDIR",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    if allow_api_env {
        erlaubt.extend(ENTERPRISE_API_ENV.iter().copied().map(str::to_owned));
        for (k, _) in std::env::vars_os() {
            if let Ok(name) = k.into_string()
                && name.starts_with("ANTHROPIC_")
            {
                erlaubt.insert(name);
            }
        }
    }
    erlaubt
}

/// Zusaetzlich gesetzte Umgebungsvariablen.
///
/// `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` schaltet das Auto-Memory der CLI ab:
/// maschinengebundene Notizen sind im Abo-Betrieb unerwuenscht. Es ist die
/// einzige erlaubte `CLAUDE_CODE_*`-Variable.
pub fn env_explizit() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_owned(), "1".to_owned()),
        // Das Bash-Werkzeug braucht eine Bourne-Shell, unabhaengig von der Login-Shell.
        ("SHELL".to_owned(), "/usr/bin/bash".to_owned()),
        // In der Huelle gibt es nur das eigene /tmp; ein TMPDIR des Hosts waere dort leer.
        ("TMPDIR".to_owned(), "/tmp".to_owned()),
    ])
}

/// Baut die effektive Kind-Umgebung aus Allowlist und expliziten Werten.
pub fn kind_env() -> BTreeMap<String, String> {
    let mut umgebung = BTreeMap::new();
    for name in env_erlaubt() {
        if let Some(wert) = std::env::var_os(&name) {
            umgebung.insert(name, wert.to_string_lossy().into_owned());
        }
    }
    for (name, wert) in env_explizit() {
        umgebung.insert(name, wert);
    }
    umgebung
}

/// Verbotene Argumente, die die Policy aushebeln wuerden.
const VERBOTENE_FLAGS: [&str; 2] = ["--bare", "--dangerously-skip-permissions"];

/// Pflicht-Umgebungsvariable zum Abschalten des Auto-Memory.
const DISABLE_AUTO_MEMORY: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";

/// Prueft die Abo-Policy. Liefert Verstoss-Marker (ASCII); leer heisst sauber.
#[must_use]
pub fn pruefe_abo_policy(args: &[OsString], env: &BTreeMap<String, String>) -> Vec<String> {
    pruefe_abo_policy_mit(args, env, api_env_erlaubt())
}

/// Pure Variante von [`pruefe_abo_policy`] mit explizitem `allow_api_env`-Schalter.
#[must_use]
pub fn pruefe_abo_policy_mit(
    args: &[OsString],
    env: &BTreeMap<String, String>,
    allow_api_env: bool,
) -> Vec<String> {
    let mut verstoesse = Vec::new();

    for name in env.keys() {
        let erlaubt_durch_opt_in = allow_api_env
            && (name.starts_with("ANTHROPIC_") || ENTERPRISE_API_ENV.contains(&name.as_str()));
        if !erlaubt_durch_opt_in
            && (name.starts_with("ANTHROPIC_")
                || name == "CLAUDECODE"
                || (name.starts_with("CLAUDE_CODE_") && name != DISABLE_AUTO_MEMORY))
        {
            verstoesse.push(marker(name));
        }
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

    verstoesse.extend(pruefe_settings(&argumente));
    verstoesse.extend(pruefe_mcp_config(&argumente));
    verstoesse.extend(pruefe_input_format(&argumente));

    match wert(&argumente, "--setting-sources") {
        None => verstoesse.push("missing_setting_sources".to_owned()),
        Some(wert) if !wert.is_empty() => verstoesse.push("setting_sources_not_empty".to_owned()),
        Some(_) => {}
    }
    if !argumente.iter().any(|wert| wert == "--strict-mcp-config") {
        verstoesse.push("missing_strict_mcp_config".to_owned());
    }
    if !argumente
        .iter()
        .any(|wert| wert == "--include-partial-messages")
    {
        verstoesse.push("missing_include_partial_messages".to_owned());
    }
    if let Some(modus) = wert(&argumente, "--permission-mode")
        && modus != "dontAsk"
    {
        verstoesse.push("permission_mode".to_owned());
    }

    if env.get(DISABLE_AUTO_MEMORY).map(String::as_str) != Some("1") {
        verstoesse.push("missing_disable_auto_memory".to_owned());
    }
    verstoesse.extend(crate::gemeinsam::pruefe_egress_proxy_env(env));

    verstoesse
}

/// `--settings` ist nur mit genau den Einstellungen der Befehls-Sandbox erlaubt
/// (einmal, als eigener Wert); jede andere Form hebelt Regeln aus.
fn pruefe_settings(argumente: &[String]) -> Vec<String> {
    let vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--settings" || a.starts_with("--settings="))
        .map(|(i, _)| i)
        .collect();
    if vorkommen.is_empty() {
        return Vec::new();
    }
    let ok = vorkommen.len() == 1
        && argumente[vorkommen[0]] == "--settings"
        && argumente
            .get(vorkommen[0] + 1)
            .map(String::as_str)
            .is_some_and(|w| {
                matches!(
                    w,
                    crate::claude::profil::BEFEHLS_SANDBOX_EINSTELLUNGEN
                        | crate::claude::profil::FAST_MODE_EINSTELLUNGEN
                        | crate::claude::profil::BEFEHLS_SANDBOX_UND_FAST_EINSTELLUNGEN
                )
            });
    if ok {
        Vec::new()
    } else {
        vec![marker("--settings")]
    }
}

/// `--mcp-config` ist nur als lauf-lokale Proxy-Konfiguration erlaubt: genau
/// einmal, als JSON mit genau einem Server `kalnor` (stdio), der nur
/// `kalnor mcp-proxy --socket <pfad>` startet. Alles andere ist ein Verstoss.
fn pruefe_mcp_config(argumente: &[String]) -> Vec<String> {
    let vorkommen: Vec<usize> = argumente
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--mcp-config" || a.starts_with("--mcp-config="))
        .map(|(i, _)| i)
        .collect();
    if vorkommen.is_empty() {
        return Vec::new();
    }
    let verstoss = || vec!["mcp_config".to_owned()];
    if vorkommen.len() != 1 || argumente[vorkommen[0]] != "--mcp-config" {
        return verstoss();
    }
    let Some(text) = argumente.get(vorkommen[0] + 1) else {
        return verstoss();
    };
    let Ok(w) = serde_json::from_str::<serde_json::Value>(text) else {
        return verstoss();
    };
    let Some(wurzel) = w.as_object().filter(|o| o.len() == 1) else {
        return verstoss();
    };
    let Some(server) = wurzel
        .get("mcpServers")
        .and_then(|s| s.as_object())
        .filter(|s| s.len() == 1)
    else {
        return verstoss();
    };
    let Some(eintrag) = server.get(crate::gateway::GATEWAY_SERVER) else {
        return verstoss();
    };
    // Nur der Proxy: `type`, `command`, `args` und genau `mcp-proxy --socket <pfad>`;
    // keine Umgebung, keine Auswahl, keine Lauf-ID.
    let schluessel_ok = eintrag.as_object().is_some_and(|o| {
        o.keys()
            .all(|k| ["type", "command", "args"].contains(&k.as_str()))
    });
    let stdio = eintrag.get("type").and_then(|t| t.as_str()) == Some("stdio");
    let args_ok = eintrag
        .get("args")
        .and_then(|a| a.as_array())
        .is_some_and(|a| {
            a.len() == 3
                && a[0] == "mcp-proxy"
                && a[1] == "--socket"
                && a[2].as_str().is_some_and(|p| p.starts_with('/'))
        });
    if schluessel_ok && stdio && args_ok {
        Vec::new()
    } else {
        verstoss()
    }
}

/// `--input-format` ist nur mit dem Wert `"stream-json"` erlaubt (einmal, als eigener Wert);
/// alle anderen Werte oder Formen werden abgelehnt.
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
        vec![marker("--input-format")]
    }
}

fn marker(name: &str) -> String {
    name.trim_start_matches('-')
        .replace('-', "_")
        .to_ascii_lowercase()
}

/// Effektiver Wert eines Flags: `--name wert` oder `--name=wert`; der letzte
/// Vorkommen gewinnt wie in der CLI. `None` heisst nicht gesetzt.
fn wert(argumente: &[String], name: &str) -> Option<String> {
    let mut gefunden = None;
    for (position, argument) in argumente.iter().enumerate() {
        if argument == name {
            gefunden = Some(argumente.get(position + 1).cloned().unwrap_or_default());
        } else if let Some(rest) = argument.strip_prefix(&format!("{name}=")) {
            gefunden = Some(rest.to_owned());
        }
    }
    gefunden
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    use super::pruefe_abo_policy;

    fn argumente(werte: &[&str]) -> Vec<OsString> {
        werte.iter().map(OsString::from).collect()
    }

    fn saubere_argumente() -> Vec<OsString> {
        argumente(&[
            "-p",
            "prompt",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            "--model",
            "m",
            "--tools",
            "Bash",
            "--allowedTools",
            "Bash(git status)",
        ])
    }

    fn saubere_umgebung() -> BTreeMap<String, String> {
        BTreeMap::from([("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_owned(), "1".to_owned())])
    }

    #[test]
    fn saubere_argumente_und_umgebung_sind_ok() {
        assert!(pruefe_abo_policy(&saubere_argumente(), &saubere_umgebung()).is_empty());
    }

    #[test]
    fn fehlendes_include_partial_messages_schlaegt_an() {
        let mut argumente = saubere_argumente();
        let position = argumente
            .iter()
            .position(|wert| wert.to_string_lossy() == "--include-partial-messages")
            .unwrap();
        argumente.remove(position);
        let verstoesse = pruefe_abo_policy(&argumente, &saubere_umgebung());
        assert!(verstoesse.contains(&"missing_include_partial_messages".to_owned()));
    }

    #[test]
    fn fehlendes_disable_auto_memory_schlaegt_an() {
        let verstoesse = pruefe_abo_policy(&saubere_argumente(), &BTreeMap::new());
        assert!(verstoesse.contains(&"missing_disable_auto_memory".to_owned()));
    }

    #[test]
    fn anthropic_api_key_schlaegt_an() {
        let mut env = saubere_umgebung();
        env.insert("ANTHROPIC_API_KEY".to_owned(), "k".to_owned());
        assert_eq!(
            pruefe_abo_policy(&saubere_argumente(), &env),
            vec!["anthropic_api_key"]
        );
    }

    #[test]
    fn anthropic_base_url_schlaegt_an() {
        let mut env = saubere_umgebung();
        env.insert("ANTHROPIC_BASE_URL".to_owned(), "https://x".to_owned());
        assert_eq!(
            pruefe_abo_policy(&saubere_argumente(), &env),
            vec!["anthropic_base_url"]
        );
    }

    #[test]
    fn bare_flag_schlaegt_an() {
        let mut argumente = saubere_argumente();
        argumente.push(OsString::from("--bare"));
        assert!(pruefe_abo_policy(&argumente, &saubere_umgebung()).contains(&"bare".to_owned()));
    }

    #[test]
    fn gefahrliche_flaggen_schlagen_an() {
        for flag in [
            "--settings",
            "--mcp-config",
            "--dangerously-skip-permissions",
        ] {
            let mut argumente = saubere_argumente();
            argumente.push(OsString::from(flag));
            let verstoesse = pruefe_abo_policy(&argumente, &saubere_umgebung());
            assert!(
                !verstoesse.is_empty(),
                "Flag {flag} muss einen Verstoss ergeben"
            );
        }
    }

    #[test]
    fn settings_nur_mit_den_einstellungen_der_befehls_sandbox() {
        let mut ok = saubere_argumente();
        ok.push(OsString::from("--settings"));
        ok.push(OsString::from(
            crate::claude::profil::BEFEHLS_SANDBOX_EINSTELLUNGEN,
        ));
        assert!(pruefe_abo_policy(&ok, &saubere_umgebung()).is_empty());
        for falsch in [
            r#"{"sandbox":{"enabled":false}}"#,
            r#"{"permissions":{"allow":["Bash"]}}"#,
            "/tmp/x.json",
        ] {
            let mut a = saubere_argumente();
            a.push(OsString::from("--settings"));
            a.push(OsString::from(falsch));
            assert!(
                !pruefe_abo_policy(&a, &saubere_umgebung()).is_empty(),
                "{falsch}"
            );
        }
        let mut zweimal = ok.clone();
        zweimal.push(OsString::from("--settings"));
        zweimal.push(OsString::from(
            crate::claude::profil::BEFEHLS_SANDBOX_EINSTELLUNGEN,
        ));
        assert!(!pruefe_abo_policy(&zweimal, &saubere_umgebung()).is_empty());
    }

    fn mit_config(text: &str) -> Vec<String> {
        let mut a = saubere_argumente();
        a.push(OsString::from("--mcp-config"));
        a.push(OsString::from(text));
        pruefe_abo_policy(&a, &saubere_umgebung())
    }

    #[test]
    fn mcp_config_nur_als_proxy_mit_einem_server() {
        let gut = r#"{"mcpServers":{"kalnor":{"type":"stdio","command":"/a","args":["mcp-proxy","--socket","/run/x.sock"]}}}"#;
        assert!(mit_config(gut).is_empty());
        for schlecht in [
            r#"{"mcpServers":{"anderer":{"type":"stdio","command":"x"}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"stdio"},"zweiter":{"type":"stdio"}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"stdio","command":"/a","args":["mcp-proxy","--socket","/x"],"env":{"FAL_KEY":"geheim"}}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"stdio","command":"/a","args":["mcp-gateway","--run","run_1","--mcp","fal"]}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"stdio","command":"/a","args":["mcp-proxy","--socket","/x","--mcp","fal"]}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"stdio","command":"/a","args":["mcp-proxy","--socket","relativ"]}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"http","url":"https://x"}}}"#,
            r#"{"mcpServers":{"kalnor":{"type":"stdio"}},"extra":1}"#,
            "kein json",
            "/pfad/zur/datei.json",
        ] {
            assert_eq!(mit_config(schlecht), vec!["mcp_config"], "{schlecht}");
        }
        // Zweimal ist ein Verstoss, ebenso die Form mit Gleichheitszeichen.
        let mut a = saubere_argumente();
        for _ in 0..2 {
            a.push(OsString::from("--mcp-config"));
            a.push(OsString::from(gut));
        }
        assert!(!pruefe_abo_policy(&a, &saubere_umgebung()).is_empty());
        let mut a = saubere_argumente();
        a.push(OsString::from(format!("--mcp-config={gut}")));
        assert!(!pruefe_abo_policy(&a, &saubere_umgebung()).is_empty());
    }

    #[test]
    fn setting_sources_muss_leer_sein() {
        let mut argumente = saubere_argumente();
        let position = argumente
            .iter()
            .position(|wert| wert.to_string_lossy() == "--setting-sources")
            .unwrap();
        argumente[position + 1] = OsString::from("user");
        let verstoesse = pruefe_abo_policy(&argumente, &saubere_umgebung());
        assert!(verstoesse.contains(&"setting_sources_not_empty".to_owned()));
    }

    #[test]
    fn verbotene_env_praefixe_schlagen_an() {
        let mut env = saubere_umgebung();
        env.insert("CLAUDE_CODE_USE_BEDROCK".to_owned(), "1".to_owned());
        assert!(
            pruefe_abo_policy(&saubere_argumente(), &env)
                .contains(&"claude_code_use_bedrock".to_owned())
        );

        let mut env = saubere_umgebung();
        env.insert("CLAUDECODE".to_owned(), "1".to_owned());
        assert!(pruefe_abo_policy(&saubere_argumente(), &env).contains(&"claudecode".to_owned()));
    }

    #[test]
    fn strict_mcp_config_mit_wert_schlaegt_an() {
        let mut argumente = saubere_argumente();
        let position = argumente
            .iter()
            .position(|wert| wert.to_string_lossy() == "--strict-mcp-config")
            .unwrap();
        argumente[position] = OsString::from("--strict-mcp-config=false");
        let verstoesse = pruefe_abo_policy(&argumente, &saubere_umgebung());
        assert!(verstoesse.contains(&"missing_strict_mcp_config".to_owned()));
    }

    #[test]
    fn input_format_nur_als_stream_json_erlaubt() {
        let mut ok = saubere_argumente();
        ok.push(OsString::from("--input-format"));
        ok.push(OsString::from("stream-json"));
        assert!(pruefe_abo_policy(&ok, &saubere_umgebung()).is_empty());

        for schlecht in [
            vec!["--input-format", "text"],
            vec!["--input-format", "json"],
            vec!["--input-format"],
            vec!["--input-format=stream-json"],
            vec![
                "--input-format",
                "stream-json",
                "--input-format",
                "stream-json",
            ],
        ] {
            let mut a = saubere_argumente();
            a.extend(schlecht.iter().map(OsString::from));
            assert!(
                pruefe_abo_policy(&a, &saubere_umgebung()).contains(&"input_format".to_owned()),
                "{schlecht:?}"
            );
        }
    }

    #[test]
    fn egress_proxy_policy_akzeptiert_nur_loopback_http() {
        let mut ok_env = saubere_umgebung();
        ok_env.insert(
            "HTTPS_PROXY".to_owned(),
            "http://127.0.0.1:43210".to_owned(),
        );
        assert!(pruefe_abo_policy(&saubere_argumente(), &ok_env).is_empty());

        for bad in [
            "http://evil.example:8080",
            "http://user@127.0.0.1:8080",
            "https://127.0.0.1:8080",
            "http://127.0.0.1:8080/pfad",
        ] {
            let mut bad_env = saubere_umgebung();
            bad_env.insert("HTTP_PROXY".to_owned(), bad.to_owned());
            assert!(
                pruefe_abo_policy(&saubere_argumente(), &bad_env)
                    .contains(&"egress_proxy".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn opt_in_enterprise_api_env_erlaubt_gateway_variablen_haelt_flags_strikt() {
        let mut env = saubere_umgebung();
        env.insert("ANTHROPIC_API_KEY".to_owned(), "sk-ant-ent".to_owned());
        env.insert(
            "ANTHROPIC_BASE_URL".to_owned(),
            "https://gateway.corp.example/anthropic".to_owned(),
        );
        env.insert("CLAUDE_CODE_USE_BEDROCK".to_owned(), "1".to_owned());

        // Standard (Opt-in aus): strikt abgelehnt.
        let standard = super::pruefe_abo_policy_mit(&saubere_argumente(), &env, false);
        assert!(standard.contains(&"anthropic_api_key".to_owned()));
        assert!(standard.contains(&"claude_code_use_bedrock".to_owned()));
        assert!(!super::env_erlaubt_mit(false).contains("ANTHROPIC_API_KEY"));

        // Opt-in aktiv (KALNOR_CLI_ALLOW_API_ENV=1): Gateway-/API-Variablen erlaubt.
        assert!(super::pruefe_abo_policy_mit(&saubere_argumente(), &env, true).is_empty());
        assert!(super::env_erlaubt_mit(true).contains("ANTHROPIC_API_KEY"));
        assert!(super::env_erlaubt_mit(true).contains("ANTHROPIC_BASE_URL"));

        // CLAUDECODE und verbotene Flags bleiben auch mit Opt-in verboten.
        let mut mit_claudecode = env.clone();
        mit_claudecode.insert("CLAUDECODE".to_owned(), "1".to_owned());
        assert!(
            super::pruefe_abo_policy_mit(&saubere_argumente(), &mit_claudecode, true)
                .contains(&"claudecode".to_owned())
        );
    }
}
