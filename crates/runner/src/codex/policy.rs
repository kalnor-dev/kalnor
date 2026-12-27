//! Abo-Policy und bereinigte Umgebung fuer den Codex-Kindprozess.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

/// Opt-in Schalter (`KALNOR_CLI_ALLOW_API_ENV=1`), mit dem Enterprise-Gateway- und
/// API-Umgebungsvariablen kontrolliert an den Codex-CLI-Kindprozess durchgereicht werden duerfen.
/// Standardmaessig aus (`!= "1"`), damit die Abo-Policy strikt bleibt.
pub const CLI_ALLOW_API_ENV: &str = "KALNOR_CLI_ALLOW_API_ENV";

const CODEX_ENTERPRISE_API_ENV: &[&str] = &[
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
    "OPENAI_PROJECT_ID",
    "AZURE_OPENAI_API_KEY",
];

/// Ob Enterprise-API-/Gateway-Umgebungsvariablen per `KALNOR_CLI_ALLOW_API_ENV=1` erlaubt sind.
#[must_use]
pub fn codex_api_env_erlaubt() -> bool {
    std::env::var(CLI_ALLOW_API_ENV).ok().as_deref() == Some("1")
}

/// Umgebungsvariablen, die vom Supervisor uebernommen werden.
///
/// Die Liste ist eine Allowlist: Alles andere faellt weg. `OPENAI_*` und
/// `CODEX_API_KEY` sind standardmaessig nie enthalten. Mit explizitem
/// `KALNOR_CLI_ALLOW_API_ENV=1` werden Enterprise-Gateway-/API-Variablen ergaenzt.
/// `CODEX_HOME` wird durchgereicht, falls gesetzt; dort liegt der Abo-Login (`auth.json`).
#[must_use]
pub fn codex_env_erlaubt() -> BTreeSet<String> {
    codex_env_erlaubt_mit(codex_api_env_erlaubt())
}

/// Pure Variante von [`codex_env_erlaubt`] fuer deterministische Tests ohne Prozess-Umgebungsaenderung.
#[must_use]
pub fn codex_env_erlaubt_mit(allow_api_env: bool) -> BTreeSet<String> {
    let mut erlaubt: BTreeSet<String> = [
        // Login des Abos liegt in ~/.codex, falls CODEX_HOME nicht gesetzt ist.
        "HOME",
        "CODEX_HOME",
        // Zum Finden von `codex` und der Werkzeuge.
        "PATH",
        // Locale.
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        // Identitaet fuer Anzeige und Werkzeuge.
        "USER",
        "LOGNAME",
        // Die Werkzeugaufrufe laufen ueber die Shell.
        "SHELL",
        "TERM",
        // Temporaere Dateien.
        "TMPDIR",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    if allow_api_env {
        erlaubt.extend(CODEX_ENTERPRISE_API_ENV.iter().copied().map(str::to_owned));
        for (k, _) in std::env::vars_os() {
            if let Ok(name) = k.into_string()
                && name.starts_with("OPENAI_")
            {
                erlaubt.insert(name);
            }
        }
    }
    erlaubt
}

/// Zusaetzlich gesetzte Umgebungsvariablen: in der Huelle gibt es nur das eigene
/// `/tmp`; ein `TMPDIR` des Hosts waere dort leer.
pub fn codex_env_explizit() -> BTreeMap<String, String> {
    BTreeMap::from([("TMPDIR".to_owned(), "/tmp".to_owned())])
}

/// Baut die effektive Kind-Umgebung aus Allowlist und expliziten Werten.
pub fn codex_kind_env() -> BTreeMap<String, String> {
    let mut umgebung = BTreeMap::new();
    for name in codex_env_erlaubt() {
        if let Some(wert) = std::env::var_os(&name) {
            umgebung.insert(name, wert.to_string_lossy().into_owned());
        }
    }
    for (name, wert) in codex_env_explizit() {
        umgebung.insert(name, wert);
    }
    umgebung
}

/// Flags, die die Policy aushebeln wuerden: Sandbox abschalten oder weg vom
/// Abo auf einen lokalen Anbieter.
const VERBOTENE_FLAGS: [&str; 3] = [
    "--dangerously-bypass-approvals-and-sandbox",
    "--oss",
    "--local-provider",
];

/// Konfigurationsschluessel, die den Anbieter oder dessen Adresse aendern.
const VERBOTENE_SCHLUESSEL: [&str; 2] = ["model_provider", "openai_base_url"];

/// Prueft die Abo-Policy. Liefert Verstoss-Marker (ASCII); leer heisst sauber.
///
/// Geprueft werden die Argumente und die Umgebung des Codex-Kindes, nicht die
/// einer eventuellen Huelle.
#[must_use]
pub fn pruefe_codex_policy(args: &[OsString], env: &BTreeMap<String, String>) -> Vec<String> {
    pruefe_codex_policy_mit(args, env, codex_api_env_erlaubt())
}

/// Pure Variante von [`pruefe_codex_policy`] mit explizitem `allow_api_env`-Schalter.
#[must_use]
pub fn pruefe_codex_policy_mit(
    args: &[OsString],
    env: &BTreeMap<String, String>,
    allow_api_env: bool,
) -> Vec<String> {
    let mut verstoesse = Vec::new();

    for name in env.keys() {
        let erlaubt_durch_opt_in = allow_api_env
            && (name.starts_with("OPENAI_")
                || name == "CODEX_API_KEY"
                || CODEX_ENTERPRISE_API_ENV.contains(&name.as_str()));
        if !erlaubt_durch_opt_in && (name.starts_with("OPENAI_") || name == "CODEX_API_KEY") {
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

    let konfig = config_werte(&argumente);
    for (schluessel, wert) in &konfig {
        for verboten in VERBOTENE_SCHLUESSEL {
            if schluessel == verboten || schluessel.starts_with(&format!("{verboten}.")) {
                let eintrag = marker(verboten);
                if !verstoesse.contains(&eintrag) {
                    verstoesse.push(eintrag);
                }
            }
        }
        // MCP-Server nur als Gateway `kalnor`; Codex-Quellen wie Connector-Apps und
        // Plugins duerfen nur abgeschaltet, nie eingeschaltet werden.
        // Nur der Proxy `kalnor` mit festen Schluesseln; `env` und alles andere nicht.
        let fremd_server = schluessel == "mcp_servers"
            || schluessel.strip_prefix("mcp_servers.").is_some_and(|rest| {
                !rest.strip_prefix("kalnor.").is_some_and(|k| {
                    [
                        "command",
                        "args",
                        "tool_timeout_sec",
                        "startup_timeout_sec",
                        "default_tools_approval_mode",
                    ]
                    .contains(&k)
                })
            });
        let quelle_an = ["features.apps", "features.plugins"].contains(&schluessel.as_str())
            && wert.trim() != "false";
        if fremd_server || quelle_an {
            let eintrag = "mcp_servers".to_owned();
            if !verstoesse.contains(&eintrag) {
                verstoesse.push(eintrag);
            }
        }
        if schluessel.starts_with("model_providers") {
            let eintrag = "model_providers".to_owned();
            if !verstoesse.contains(&eintrag) {
                verstoesse.push(eintrag);
            }
        }
        if schluessel == "service_tier"
            && !matches!(wert.trim(), "\"fast\"" | "\"flex\"")
            && !verstoesse.contains(&"service_tier".to_owned())
        {
            verstoesse.push("service_tier".to_owned());
        }
    }

    for pflicht in ["--json", "--ignore-user-config"] {
        if !argumente.iter().any(|wert| wert == pflicht) {
            verstoesse.push(format!("missing_{}", marker(pflicht)));
        }
    }

    pruefe_codex_rechte(&argumente, &konfig, &mut verstoesse);
    verstoesse.extend(crate::gemeinsam::pruefe_egress_proxy_env(env));

    verstoesse
}

fn pruefe_codex_rechte(
    argumente: &[String],
    konfig: &[(String, String)],
    verstoesse: &mut Vec<String>,
) {
    // Rechte: Sandbox-Flags (`-s`, `--sandbox`, `sandbox_mode`) sind verboten, sie ueberstimmen
    // das Rechteprofil und damit den Schutz des Abo-Tokens. Verlangt ist genau das Profil
    // `kalnor` mit Dateisystem-Tabelle (mit mindestens einem `none`-Eintrag) und Netz-Schalter.
    let sandbox_flag = argumente.iter().any(|a| {
        a == "-s" || a == "--sandbox" || a.starts_with("--sandbox=") || a.starts_with("-s=")
    }) || konfig
        .iter()
        .any(|(k, _)| k == "sandbox_mode" || k.starts_with("sandbox_workspace_write"));
    if sandbox_flag {
        verstoesse.push("sandbox_flag".to_owned());
    }
    let wert_von = |name: &str| {
        konfig
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    if wert_von("default_permissions").as_deref() != Some("\"kalnor\"") {
        verstoesse.push("default_permissions".to_owned());
    }
    match wert_von("permissions.kalnor.filesystem") {
        Some(t) if t.contains("=\"none\"") && !t.contains("\"danger") => {}
        _ => verstoesse.push("permissions_filesystem".to_owned()),
    }
    if !matches!(
        wert_von("permissions.kalnor.network.enabled").as_deref(),
        Some("true" | "false")
    ) {
        verstoesse.push("permissions_network".to_owned());
    }
    for (schluessel, _) in konfig {
        if schluessel.starts_with("permissions")
            && ![
                "permissions.kalnor.filesystem",
                "permissions.kalnor.network.enabled",
            ]
            .contains(&schluessel.as_str())
            && !verstoesse.contains(&"permissions_fremd".to_owned())
        {
            verstoesse.push("permissions_fremd".to_owned());
        }
    }
}

fn marker(name: &str) -> String {
    name.trim_start_matches('-')
        .replace('-', "_")
        .to_ascii_lowercase()
}

/// Alle `-c`/`--config`-Eintraege als (Schluessel, Wert). Erkannt werden
/// `-c k=v`, `-ck=v`, `--config k=v` und `--config=k=v`.
fn config_werte(argumente: &[String]) -> Vec<(String, String)> {
    let mut ergebnis = Vec::new();
    let mut position = 0;
    while position < argumente.len() {
        let argument = &argumente[position];
        let roh = if argument == "-c" || argument == "--config" {
            position += 1;
            argumente.get(position).cloned()
        } else if let Some(rest) = argument.strip_prefix("--config=") {
            Some(rest.to_owned())
        } else if argument.starts_with("-c") && !argument.starts_with("--") {
            Some(argument[2..].to_owned())
        } else {
            None
        };
        if let Some(roh) = roh {
            let (schluessel, wert) = roh.split_once('=').unwrap_or((roh.as_str(), ""));
            ergebnis.push((schluessel.trim().to_owned(), wert.trim().to_owned()));
        }
        position += 1;
    }
    ergebnis
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    use super::{codex_env_erlaubt, pruefe_codex_policy};

    fn argumente(werte: &[&str]) -> Vec<OsString> {
        werte.iter().map(OsString::from).collect()
    }

    const FS: &str =
        "permissions.kalnor.filesystem={\":minimal\"=\"read\",\"/h/.codex/auth.json\"=\"none\"}";

    fn sauber() -> Vec<OsString> {
        argumente(&[
            "exec",
            "--json",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "-C",
            "/w",
            "-c",
            "default_permissions=\"kalnor\"",
            "-c",
            FS,
            "-c",
            "permissions.kalnor.network.enabled=false",
            "prompt",
        ])
    }

    fn sauber_resume() -> Vec<OsString> {
        argumente(&[
            "exec",
            "resume",
            "--json",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "-c",
            "default_permissions=\"kalnor\"",
            "-c",
            FS,
            "-c",
            "permissions.kalnor.network.enabled=true",
            "tid",
            "prompt",
        ])
    }

    #[test]
    fn mcp_server_nur_als_gateway() {
        let mut a = sauber();
        for w in [
            "mcp_servers.kalnor.command=\"/a\"",
            "mcp_servers.kalnor.args=[\"x\"]",
            "features.apps=false",
        ] {
            a.insert(a.len() - 1, OsString::from("-c"));
            a.insert(a.len() - 1, OsString::from(w));
        }
        assert!(pruefe_codex_policy(&a, &BTreeMap::new()).is_empty());
        for schlecht in [
            "mcp_servers.fal.command=\"x\"",
            "mcp_servers={}",
            "mcp_servers.kalnorx.command=\"x\"",
            "mcp_servers.kalnor.env={A=\"b\"}",
            "mcp_servers.kalnor.url=\"http://x\"",
            "features.apps=true",
            "features.plugins=true",
        ] {
            let mut a = sauber();
            a.insert(a.len() - 1, OsString::from("-c"));
            a.insert(a.len() - 1, OsString::from(schlecht));
            assert_eq!(
                pruefe_codex_policy(&a, &BTreeMap::new()),
                vec!["mcp_servers"],
                "{schlecht}"
            );
        }
    }

    #[test]
    fn saubere_argumente_sind_ok() {
        assert!(pruefe_codex_policy(&sauber(), &BTreeMap::new()).is_empty());
        assert!(pruefe_codex_policy(&sauber_resume(), &BTreeMap::new()).is_empty());
    }

    #[test]
    fn openai_umgebung_schlaegt_an() {
        for name in ["OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_ORG_ID"] {
            let env = BTreeMap::from([(name.to_owned(), "x".to_owned())]);
            assert_eq!(
                pruefe_codex_policy(&sauber(), &env),
                vec![name.to_ascii_lowercase()]
            );
        }
        let env = BTreeMap::from([("CODEX_API_KEY".to_owned(), "x".to_owned())]);
        assert_eq!(
            pruefe_codex_policy(&sauber(), &env),
            vec!["codex_api_key".to_owned()]
        );
    }

    #[test]
    fn codex_home_ist_erlaubt_und_openai_nicht_in_der_allowlist() {
        let erlaubt = codex_env_erlaubt();
        assert!(erlaubt.contains("CODEX_HOME"));
        assert!(erlaubt.contains("HOME"));
        assert!(erlaubt.contains("PATH"));
        assert!(!erlaubt.iter().any(|name| name.starts_with("OPENAI_")));
        let env = BTreeMap::from([("CODEX_HOME".to_owned(), "/h/.codex".to_owned())]);
        assert!(pruefe_codex_policy(&sauber(), &env).is_empty());
    }

    #[test]
    fn bypass_flag_schlaegt_an() {
        let mut args = sauber();
        args.push(OsString::from("--dangerously-bypass-approvals-and-sandbox"));
        assert!(
            pruefe_codex_policy(&args, &BTreeMap::new())
                .contains(&"dangerously_bypass_approvals_and_sandbox".to_owned())
        );
    }

    #[test]
    fn lokale_anbieter_flags_schlagen_an() {
        for flag in ["--oss", "--local-provider"] {
            let mut args = sauber();
            args.push(OsString::from(flag));
            assert!(
                !pruefe_codex_policy(&args, &BTreeMap::new()).is_empty(),
                "{flag} muss einen Verstoss ergeben"
            );
        }
    }

    #[test]
    fn model_provider_override_schlaegt_an_in_allen_schreibweisen() {
        for form in [
            vec!["-c", "model_provider=\"x\""],
            vec!["-cmodel_provider=x"],
            vec!["--config", "model_provider=x"],
            vec!["--config=model_provider=x"],
            vec!["-c", "model_providers.x.base_url=\"u\""],
            vec!["-c", "openai_base_url=\"u\""],
        ] {
            let mut args = sauber();
            args.extend(form.iter().map(OsString::from));
            assert!(
                !pruefe_codex_policy(&args, &BTreeMap::new()).is_empty(),
                "{form:?} muss einen Verstoss ergeben"
            );
        }
        let mut args = sauber();
        args.extend(argumente(&["-c", "model_provider=\"x\""]));
        assert_eq!(
            pruefe_codex_policy(&args, &BTreeMap::new()),
            vec!["model_provider".to_owned()]
        );
    }

    #[test]
    fn harmlose_config_werte_sind_erlaubt() {
        let mut args = sauber();
        args.extend(argumente(&["-c", "model_reasoning_effort=\"low\""]));
        assert!(pruefe_codex_policy(&args, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn pflichtflags_fehlen() {
        let args = argumente(&["exec", "p"]);
        let verstoesse = pruefe_codex_policy(&args, &BTreeMap::new());
        assert!(verstoesse.contains(&"missing_json".to_owned()));
        assert!(verstoesse.contains(&"missing_ignore_user_config".to_owned()));
    }

    #[test]
    fn rechteprofil_ist_pflicht_und_sandbox_flags_sind_verboten() {
        let ohne = argumente(&["exec", "--json", "--ignore-user-config", "p"]);
        let v = pruefe_codex_policy(&ohne, &BTreeMap::new());
        for m in [
            "default_permissions",
            "permissions_filesystem",
            "permissions_network",
        ] {
            assert!(v.contains(&m.to_owned()), "{m}");
        }
        // -s und sandbox_mode ueberstimmen das Profil (live belegt: das Token wuerde lesbar).
        for form in [
            vec!["-s", "workspace-write"],
            vec!["--sandbox", "read-only"],
            vec!["-c", "sandbox_mode=\"workspace-write\""],
            vec!["-c", "sandbox_workspace_write.network_access=true"],
        ] {
            let mut a = sauber();
            a.extend(form.iter().map(OsString::from));
            assert!(
                pruefe_codex_policy(&a, &BTreeMap::new()).contains(&"sandbox_flag".to_owned()),
                "{form:?}"
            );
        }
        // Fremdes Profil, fehlendes none, fremde permissions-Schluessel.
        let mut a = sauber();
        a.extend(argumente(&[
            "-c",
            "default_permissions=\":danger-no-sandbox\"",
        ]));
        assert!(
            pruefe_codex_policy(&a, &BTreeMap::new()).contains(&"default_permissions".to_owned())
        );
        let mut a = sauber();
        a.extend(argumente(&[
            "-c",
            "permissions.kalnor.filesystem={\":minimal\"=\"read\"}",
        ]));
        assert!(
            pruefe_codex_policy(&a, &BTreeMap::new())
                .contains(&"permissions_filesystem".to_owned())
        );
        let mut a = sauber();
        a.extend(argumente(&["-c", "permissions.x.filesystem={}"]));
        assert!(
            pruefe_codex_policy(&a, &BTreeMap::new()).contains(&"permissions_fremd".to_owned())
        );
    }

    #[test]
    fn egress_proxy_policy_akzeptiert_nur_loopback_http() {
        let ok_env = BTreeMap::from([(
            "HTTPS_PROXY".to_owned(),
            "http://127.0.0.1:43210".to_owned(),
        )]);
        assert!(pruefe_codex_policy(&sauber(), &ok_env).is_empty());

        for bad in ["http://evil.example:8080", "http://user@127.0.0.1:80"] {
            let bad_env = BTreeMap::from([("ALL_PROXY".to_owned(), bad.to_owned())]);
            assert!(
                pruefe_codex_policy(&sauber(), &bad_env).contains(&"egress_proxy".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn service_tier_policy_prueft_erlaubte_werte() {
        for ok in ["service_tier=\"fast\"", "service_tier=\"flex\""] {
            let mut a = sauber();
            a.extend(argumente(&["-c", ok]));
            assert!(pruefe_codex_policy(&a, &BTreeMap::new()).is_empty(), "{ok}");
        }
        for bad in ["service_tier=\"auto\"", "service_tier=fast"] {
            let mut a = sauber();
            a.extend(argumente(&["-c", bad]));
            assert!(
                pruefe_codex_policy(&a, &BTreeMap::new()).contains(&"service_tier".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn opt_in_enterprise_api_env_erlaubt_openai_gateway_haelt_sandbox_strikt() {
        let env = BTreeMap::from([
            ("OPENAI_API_KEY".to_owned(), "sk-ent".to_owned()),
            (
                "OPENAI_BASE_URL".to_owned(),
                "https://gateway.corp.example/v1".to_owned(),
            ),
            ("CODEX_API_KEY".to_owned(), "sk-codex-ent".to_owned()),
        ]);

        // Standard (Opt-in aus): strikt abgelehnt.
        let standard = super::pruefe_codex_policy_mit(&sauber(), &env, false);
        assert!(standard.contains(&"openai_api_key".to_owned()));
        assert!(standard.contains(&"codex_api_key".to_owned()));
        assert!(!codex_env_erlaubt().contains("OPENAI_API_KEY"));

        // Opt-in aktiv (KALNOR_CLI_ALLOW_API_ENV=1): Gateway-/API-Variablen erlaubt.
        assert!(super::pruefe_codex_policy_mit(&sauber(), &env, true).is_empty());
        assert!(super::codex_env_erlaubt_mit(true).contains("OPENAI_API_KEY"));
        assert!(super::codex_env_erlaubt_mit(true).contains("OPENAI_BASE_URL"));

        // Verbotene Sandbox-Flags bleiben auch mit Opt-in verboten.
        let mut unsicher = sauber();
        unsicher.push(OsString::from("--dangerously-bypass-approvals-and-sandbox"));
        assert!(
            super::pruefe_codex_policy_mit(&unsicher, &env, true)
                .contains(&"dangerously_bypass_approvals_and_sandbox".to_owned())
        );
    }
}
