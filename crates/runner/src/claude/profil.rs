//! Festes Argument-Schema fuer `claude -p` im Abo-Betrieb.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::claude::ClaudeFehler;
use crate::gateway::{GATEWAY_PRAEFIX, GatewayEintrag};

/// Einstellungen fuer die Befehls-Sandbox von claude (Stufe `exec`): Bash-Befehle
/// laufen in einem eigenen Netz-Namespace; das Netz erreichen sie nur ueber den
/// Proxy von claude, dessen Erlaubnisliste leer ist. Ohne Sandbox startet kein
/// Befehl (`failIfUnavailable`), und `dangerouslyDisableSandbox` ist abgeschaltet. `denyRead`
/// nimmt `~/.claude` aus (dort liegt das Abo-Token `.credentials.json`): Befehle koennen es
/// nicht lesen (live belegt).
pub const BEFEHLS_SANDBOX_EINSTELLUNGEN: &str = r#"{"sandbox":{"enabled":true,"failIfUnavailable":true,"allowUnsandboxedCommands":false,"autoAllowBashIfSandboxed":true,"filesystem":{"denyRead":["~/.claude"]}}}"#;

/// Eingefrorene Einstellung fuer `fastMode` ohne Befehls-Sandbox.
pub const FAST_MODE_EINSTELLUNGEN: &str = r#"{"fastMode":true}"#;

/// Eingefrorene Kombination aus Befehls-Sandbox und `fastMode`.
pub const BEFEHLS_SANDBOX_UND_FAST_EINSTELLUNGEN: &str = r#"{"sandbox":{"enabled":true,"failIfUnavailable":true,"allowUnsandboxedCommands":false,"autoAllowBashIfSandboxed":true,"filesystem":{"denyRead":["~/.claude"]}},"fastMode":true}"#;

/// Reduziertes Profil fuer einen deterministischen Abo-Lauf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeProfil {
    /// Angefordertes Modell.
    pub model: String,
    /// Genau die erlaubten Werkzeuge (kommagetrennt an `--tools`).
    pub tools: Vec<String>,
    /// Erlaubte Regeln fuer `--allowedTools`.
    pub erlaubte_regeln: Vec<String>,
    /// Wiederaufnahme-Session; leer heisst keine Wiederaufnahme.
    pub resume: Option<String>,
    /// MCP-Gateway: lauf-lokale `--mcp-config` mit genau einem Server `kalnor`.
    pub gateway: Option<GatewayEintrag>,
    /// Bash-Befehle laufen in der Befehls-Sandbox ohne Netz (`--settings`).
    pub befehle_sandbox: bool,
    /// Effort-Stufe (`--effort low|medium|high|xhigh|max`); `None` laesst den Standard der CLI.
    pub effort: Option<String>,
    /// Bilder vorhanden: Prompt + Bilder gehen als NDJSON (`--input-format stream-json`) ueber stdin.
    pub mit_bildern: bool,
    /// Schneller Ausgabemodus (`fastMode: true` ueber eingefrorene `--settings`).
    pub fast_mode: bool,
    /// Optionales Ausweichmodell bei Ueberlast (`--fallback-model <modell>`).
    pub fallback_model: Option<String>,
    /// Optionales Einzellauf-Budget in USD als positive Dezimalzahl (`--max-budget-usd <betrag>`).
    pub max_budget_usd: Option<String>,
    /// Zusaetzliche, nur lesend eingebundene Ordner (`--add-dir <pfad>`).
    pub lese_ordner: Vec<PathBuf>,
}

/// Baut die feste Argumentliste. Reihenfolge ist Vertrag.
///
/// Der Prompt darf nicht leer sein und nicht mit `-` beginnen, damit er nicht
/// als Flag gelesen werden kann.
///
/// # Errors
///
/// Liefert `ClaudeFehler::LeererPrompt`, `ClaudeFehler::PromptBeginntMitBindestrich`,
/// `ClaudeFehler::WertBeginntMitBindestrich` oder `ClaudeFehler::WertUngueltig`,
/// wenn Prompt, Modell, Werkzeuge, Regeln, Budget oder optionale Flag-Werte
/// ungueltig sind.
pub fn claude_args(profil: &ClaudeProfil, prompt: &str) -> Result<Vec<OsString>, ClaudeFehler> {
    if prompt.is_empty() {
        return Err(ClaudeFehler::LeererPrompt);
    }
    if prompt.starts_with('-') {
        return Err(ClaudeFehler::PromptBeginntMitBindestrich);
    }
    pruefe_wert("model", &profil.model)?;
    for werkzeug in &profil.tools {
        pruefe_wert("tool", werkzeug)?;
    }
    for regel in &profil.erlaubte_regeln {
        pruefe_wert("regel", regel)?;
    }
    if let Some(session) = &profil.resume
        && !session.is_empty()
    {
        pruefe_wert("resume", session)?;
    }
    let mut regeln = profil.erlaubte_regeln.clone();
    if profil.gateway.is_some() {
        // Alle Werkzeuge des Gateways; welche es gibt, bestimmt allein das Gateway.
        regeln.push(format!("{GATEWAY_PRAEFIX}*"));
    }
    let mut argumente: Vec<OsString> = vec![OsString::from("-p")];
    if !profil.mit_bildern {
        argumente.push(OsString::from(prompt));
    }
    argumente.extend([
        OsString::from("--output-format"),
        OsString::from("stream-json"),
        OsString::from("--include-partial-messages"),
        OsString::from("--verbose"),
    ]);
    if profil.mit_bildern {
        argumente.push(OsString::from("--input-format"));
        argumente.push(OsString::from("stream-json"));
    }
    argumente.extend([
        OsString::from("--setting-sources"),
        OsString::from(""),
        OsString::from("--strict-mcp-config"),
        OsString::from("--permission-mode"),
        OsString::from("dontAsk"),
        OsString::from("--model"),
        OsString::from(profil.model.as_str()),
        OsString::from("--tools"),
        OsString::from(profil.tools.join(",")),
        OsString::from("--allowedTools"),
        OsString::from(regeln.join(",")),
    ]);
    match (profil.befehle_sandbox, profil.fast_mode) {
        (true, true) => {
            argumente.push(OsString::from("--settings"));
            argumente.push(OsString::from(BEFEHLS_SANDBOX_UND_FAST_EINSTELLUNGEN));
        }
        (true, false) => {
            argumente.push(OsString::from("--settings"));
            argumente.push(OsString::from(BEFEHLS_SANDBOX_EINSTELLUNGEN));
        }
        (false, true) => {
            argumente.push(OsString::from("--settings"));
            argumente.push(OsString::from(FAST_MODE_EINSTELLUNGEN));
        }
        (false, false) => {}
    }
    if let Some(gateway) = &profil.gateway {
        // `--strict-mcp-config` steht schon oben: nur diese Konfiguration zaehlt.
        argumente.push(OsString::from("--mcp-config"));
        argumente.push(OsString::from(gateway.mcp_config_claude()));
    }
    if let Some(fallback) = profil.fallback_model.as_deref().filter(|w| !w.is_empty()) {
        pruefe_wert("fallback-model", fallback)?;
        argumente.push(OsString::from("--fallback-model"));
        argumente.push(OsString::from(fallback));
    }
    if let Some(budget) = profil.max_budget_usd.as_deref().filter(|w| !w.is_empty()) {
        pruefe_budget("max-budget-usd", budget)?;
        argumente.push(OsString::from("--max-budget-usd"));
        argumente.push(OsString::from(budget));
    }
    if let Some(effort) = &profil.effort {
        pruefe_wert("effort", effort)?;
        argumente.push(OsString::from("--effort"));
        argumente.push(OsString::from(effort.as_str()));
    }
    if let Some(session) = &profil.resume
        && !session.is_empty()
    {
        argumente.push(OsString::from("--resume"));
        argumente.push(OsString::from(session.as_str()));
    }
    for ordner in &profil.lese_ordner {
        let text = ordner.to_string_lossy();
        pruefe_wert("add-dir", &text)?;
        if text.is_empty() || !ordner.is_absolute() || text.contains('\0') {
            return Err(ClaudeFehler::WertUngueltig(format!("add-dir {text}")));
        }
        argumente.push(OsString::from("--add-dir"));
        argumente.push(ordner.as_os_str().to_owned());
    }
    Ok(argumente)
}

fn pruefe_wert(name: &str, wert: &str) -> Result<(), ClaudeFehler> {
    if wert.starts_with('-') {
        Err(ClaudeFehler::WertBeginntMitBindestrich(name.to_owned()))
    } else {
        Ok(())
    }
}

/// Prueft einen positiven Dezimalbetrag (`^[0-9]+(\.[0-9]{1,4})?$` mit mindestens einer Ziffer > 0).
///
/// # Errors
///
/// Liefert `ClaudeFehler::WertBeginntMitBindestrich`, wenn `wert` mit `-`
/// beginnt, oder `ClaudeFehler::WertUngueltig`, wenn das Dezimalformat oder
/// die Bedingung `> 0` verletzt wird.
pub fn pruefe_budget(name: &str, wert: &str) -> Result<(), ClaudeFehler> {
    pruefe_wert(name, wert)?;
    let (vor, nach) = match wert.split_once('.') {
        Some((v, n)) => (v, Some(n)),
        None => (wert, None),
    };
    let vor_ok = !vor.is_empty() && vor.bytes().all(|b| b.is_ascii_digit());
    let nach_ok = match nach {
        Some(n) => (1..=4).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()),
        None => true,
    };
    let groesser_null = wert.bytes().any(|b| matches!(b, b'1'..=b'9'));
    if vor_ok && nach_ok && groesser_null {
        Ok(())
    } else {
        Err(ClaudeFehler::WertUngueltig(format!("{name} {wert}")))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{ClaudeProfil, claude_args};
    use crate::claude::ClaudeFehler;

    fn profil() -> ClaudeProfil {
        ClaudeProfil {
            model: "claude-haiku-5-5".to_owned(),
            tools: vec!["Bash".to_owned(), "Read".to_owned()],
            erlaubte_regeln: vec!["Bash(git status)".to_owned()],
            resume: None,
            gateway: None,
            befehle_sandbox: false,
            effort: None,
            mit_bildern: false,
            fast_mode: false,
            fallback_model: None,
            max_budget_usd: None,
            lese_ordner: Vec::new(),
        }
    }

    #[test]
    fn mit_bildern_nutzt_input_format_stream_json_ohne_prompt_in_argv() {
        let mut wert = profil();
        wert.mit_bildern = true;
        let argumente = claude_args(&wert, "beschreibe bild").unwrap();
        let texte: Vec<String> = argumente
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        assert!(!texte.contains(&"beschreibe bild".to_owned()));
        assert_eq!(
            &texte[..7],
            [
                "-p",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--verbose",
                "--input-format",
                "stream-json",
            ]
        );
        assert!(
            crate::claude::pruefe_abo_policy(&argumente, &crate::claude::kind_env()).is_empty()
        );
    }

    #[test]
    fn effort_wird_als_flag_uebergeben_und_fehlt_ohne_angabe() {
        let ohne = claude_args(&profil(), "p").unwrap();
        assert!(!ohne.iter().any(|w| w == "--effort"));
        for stufe in ["low", "medium", "high", "xhigh", "max"] {
            let mut wert = profil();
            wert.effort = Some(stufe.to_owned());
            let a = claude_args(&wert, "p").unwrap();
            let i = a.iter().position(|w| w == "--effort").unwrap();
            assert_eq!(a[i + 1], stufe);
        }
        let mut schlecht = profil();
        schlecht.effort = Some("-x".to_owned());
        assert!(claude_args(&schlecht, "p").is_err());
    }

    #[test]
    fn befehls_sandbox_haengt_settings_an() {
        let mut wert = profil();
        wert.befehle_sandbox = true;
        let a = claude_args(&wert, "p").unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        let i = t.iter().position(|w| w == "--settings").unwrap();
        assert_eq!(t[i + 1], super::BEFEHLS_SANDBOX_EINSTELLUNGEN);
        let json: serde_json::Value = serde_json::from_str(&t[i + 1]).unwrap();
        assert_eq!(json["sandbox"]["enabled"], true);
        assert_eq!(json["sandbox"]["failIfUnavailable"], true);
        assert_eq!(json["sandbox"]["allowUnsandboxedCommands"], false);
        assert_eq!(json["sandbox"]["filesystem"]["denyRead"][0], "~/.claude");
        assert!(
            !claude_args(&profil(), "p")
                .unwrap()
                .iter()
                .any(|w| w == "--settings")
        );
    }

    #[test]
    fn stufe_none_gibt_keine_werkzeuge_und_keine_regeln() {
        let mut wert = profil();
        wert.tools = Vec::new();
        wert.erlaubte_regeln = Vec::new();
        let a = claude_args(&wert, "p").unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        let i = t.iter().position(|w| w == "--tools").unwrap();
        assert_eq!(t[i + 1], "");
        let j = t.iter().position(|w| w == "--allowedTools").unwrap();
        assert_eq!(t[j + 1], "");
        assert!(!t.iter().any(|w| w == "--settings"));
    }

    #[test]
    fn baut_feste_parameterreihenfolge() {
        let argumente = claude_args(&profil(), "baue test").unwrap();
        let texte: Vec<&OsStr> = argumente.iter().map(|wert| wert.as_os_str()).collect();
        assert_eq!(
            texte,
            vec![
                OsStr::new("-p"),
                OsStr::new("baue test"),
                OsStr::new("--output-format"),
                OsStr::new("stream-json"),
                OsStr::new("--include-partial-messages"),
                OsStr::new("--verbose"),
                OsStr::new("--setting-sources"),
                OsStr::new(""),
                OsStr::new("--strict-mcp-config"),
                OsStr::new("--permission-mode"),
                OsStr::new("dontAsk"),
                OsStr::new("--model"),
                OsStr::new("claude-haiku-5-5"),
                OsStr::new("--tools"),
                OsStr::new("Bash,Read"),
                OsStr::new("--allowedTools"),
                OsStr::new("Bash(git status)"),
            ]
        );
    }

    #[test]
    fn resume_steht_immer_als_letztes_argument() {
        let mut wert = profil();
        wert.resume = Some("sess-1".to_owned());
        let argumente = claude_args(&wert, "weiter").unwrap();
        let letzte: Vec<&OsStr> = argumente
            .iter()
            .rev()
            .take(2)
            .rev()
            .map(|wert| wert.as_os_str())
            .collect();
        assert_eq!(letzte, vec![OsStr::new("--resume"), OsStr::new("sess-1")]);
    }

    fn gateway() -> crate::gateway::GatewayEintrag {
        crate::gateway::GatewayEintrag {
            programm: std::path::PathBuf::from("/usr/bin/kalnor"),
            socket: std::path::PathBuf::from("/run/x/broker.sock"),
            mcp: vec!["gridcraft".to_owned()],
            mcp_write: vec![],
            allow_risk: false,
            skills: None,
        }
    }

    #[test]
    fn gateway_ergaenzt_mcp_config_und_erlaubnis() {
        let mut wert = profil();
        wert.gateway = Some(gateway());
        let a = claude_args(&wert, "p").unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        // Erlaubnisregel mit Wildcard hinter den eigenen Regeln.
        let i = t.iter().position(|w| w == "--allowedTools").unwrap();
        assert_eq!(t[i + 1], "Bash(git status),mcp__kalnor__*");
        // Genau eine --mcp-config mit genau einem Server, weiter strikt.
        assert_eq!(t.iter().filter(|w| *w == "--mcp-config").count(), 1);
        assert!(t.contains(&"--strict-mcp-config".to_owned()));
        let j = t.iter().position(|w| w == "--mcp-config").unwrap();
        let w: serde_json::Value = serde_json::from_str(&t[j + 1]).unwrap();
        assert_eq!(w["mcpServers"].as_object().unwrap().len(), 1);
        assert!(w["mcpServers"]["kalnor"]["args"][0] == "mcp-proxy");
        // Ohne Gateway keine --mcp-config.
        let ohne = claude_args(&profil(), "p").unwrap();
        assert!(!ohne.iter().any(|w| w == "--mcp-config"));
    }

    #[test]
    fn leerer_prompt_wird_abgelehnt() {
        assert!(matches!(
            claude_args(&profil(), ""),
            Err(ClaudeFehler::LeererPrompt)
        ));
    }

    #[test]
    fn prompt_mit_bindestrich_wird_abgelehnt() {
        assert!(matches!(
            claude_args(&profil(), "-x"),
            Err(ClaudeFehler::PromptBeginntMitBindestrich)
        ));
    }

    #[test]
    fn werte_mit_bindestrich_werden_abgelehnt() {
        let mut wert = profil();
        wert.model = "-x".to_owned();
        assert!(matches!(
            claude_args(&wert, "ok"),
            Err(ClaudeFehler::WertBeginntMitBindestrich(_))
        ));

        let mut wert = profil();
        wert.tools = vec!["-Bash".to_owned()];
        assert!(matches!(
            claude_args(&wert, "ok"),
            Err(ClaudeFehler::WertBeginntMitBindestrich(_))
        ));

        let mut wert = profil();
        wert.resume = Some("--resume".to_owned());
        assert!(matches!(
            claude_args(&wert, "ok"),
            Err(ClaudeFehler::WertBeginntMitBindestrich(_))
        ));
    }

    #[test]
    fn fast_mode_fallback_und_budget_werden_sauber_uebergeben_und_geprueft() {
        let mut fast = profil();
        fast.fast_mode = true;
        fast.fallback_model = Some("claude-sonnet-5-5".to_owned());
        fast.max_budget_usd = Some("2.50".to_owned());
        let args = claude_args(&fast, "ok").unwrap();
        let texte: Vec<String> = args
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        assert!(texte.contains(&crate::claude::profil::FAST_MODE_EINSTELLUNGEN.to_owned()));
        assert!(
            texte
                .windows(2)
                .any(|w| w == ["--fallback-model", "claude-sonnet-5-5"])
        );
        assert!(texte.windows(2).any(|w| w == ["--max-budget-usd", "2.50"]));
        assert!(
            crate::claude::pruefe_abo_policy(&args, &crate::claude::policy::kind_env()).is_empty()
        );

        let mut beide = fast.clone();
        beide.befehle_sandbox = true;
        let args_beide = claude_args(&beide, "ok").unwrap();
        let texte_beide: Vec<String> = args_beide
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        assert!(
            texte_beide.contains(
                &crate::claude::profil::BEFEHLS_SANDBOX_UND_FAST_EINSTELLUNGEN.to_owned()
            )
        );
        assert!(
            crate::claude::pruefe_abo_policy(&args_beide, &crate::claude::policy::kind_env())
                .is_empty()
        );

        for bad in ["-1", "0", "0.00", "abc", "1.12345", "1.", ".5"] {
            let mut schlecht = profil();
            schlecht.max_budget_usd = Some(bad.to_owned());
            assert!(claude_args(&schlecht, "ok").is_err(), "{bad}");
        }
    }

    #[test]
    fn lese_ordner_werden_als_add_dir_uebergeben_und_geprueft() {
        let mut p = profil();
        p.lese_ordner = vec!["/tmp/ref-a".into(), "/tmp/ref-b".into()];
        let args = claude_args(&p, "ok").unwrap();
        let texte: Vec<String> = args
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        assert!(texte.windows(2).any(|w| w == ["--add-dir", "/tmp/ref-a"]));
        assert!(texte.windows(2).any(|w| w == ["--add-dir", "/tmp/ref-b"]));
        assert!(
            crate::claude::pruefe_abo_policy(&args, &crate::claude::policy::kind_env()).is_empty()
        );

        for bad in ["rel/dir", "-flag", "/tmp/nul\0dir", ""] {
            let mut schlecht = profil();
            schlecht.lese_ordner = vec![bad.into()];
            assert!(claude_args(&schlecht, "ok").is_err(), "{bad:?}");
        }
    }
}
