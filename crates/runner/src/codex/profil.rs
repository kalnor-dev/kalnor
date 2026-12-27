//! Festes Argument-Schema fuer `codex exec --json` im Abo-Betrieb.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::codex::CodexFehler;
use crate::gateway::GatewayEintrag;

/// Sandbox-Modus, den Codex fuer Werkzeugaufrufe nutzt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexSandbox {
    /// Nur lesen (Standard).
    ReadOnly,
    /// Schreiben im Arbeitsverzeichnis.
    WorkspaceWrite,
}

impl CodexSandbox {
    /// Name des Modus, wie ihn die CLI erwartet.
    #[must_use]
    pub fn als_text(self) -> &'static str {
        match self {
            CodexSandbox::ReadOnly => "read-only",
            CodexSandbox::WorkspaceWrite => "workspace-write",
        }
    }

    /// Parst `read-only` oder `workspace-write`; alles andere ist `None`.
    #[must_use]
    pub fn parsen(text: &str) -> Option<CodexSandbox> {
        match text {
            "read-only" => Some(CodexSandbox::ReadOnly),
            "workspace-write" => Some(CodexSandbox::WorkspaceWrite),
            _ => None,
        }
    }
}

/// Reduziertes Profil fuer einen deterministischen Abo-Lauf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexProfil {
    /// Angefordertes Modell; `None` oder leer heisst Standardmodell der CLI.
    pub model: Option<String>,
    /// Sandbox-Modus fuer Werkzeugaufrufe.
    pub sandbox: CodexSandbox,
    /// Thread-ID einer Wiederaufnahme; `None` oder leer heisst neuer Lauf.
    pub resume: Option<String>,
    /// MCP-Gateway: Codex bekommt genau einen Server `kalnor`; ohne Gateway keinen.
    pub gateway: Option<GatewayEintrag>,
    /// Befehle in der Sandbox duerfen das Netz nutzen (Stufe `exec`); nur mit
    /// `workspace-write` wirksam, sonst bleibt das Netz fuer Befehle zu.
    pub befehle_netz: bool,
    /// Codex ohne Shell-Werkzeug (Stufe `none`): reines Gespraech.
    pub ohne_shell: bool,
    /// Zusaetzliche Pfade, die Befehle lesen duerfen (z. B. der Ordner des Programms,
    /// den Codex fuer seinen Dateisystem-Helfer braucht).
    pub lese_pfade: Vec<std::path::PathBuf>,
    /// Pfade, die Befehle nie lesen duerfen (`CODEX_HOME/auth.json`, das Abo-Token).
    pub gesperrte_pfade: Vec<std::path::PathBuf>,
    /// Reasoning-Effort (`-c model_reasoning_effort="..."`); `None` laesst den Standard
    /// des Modells. `--ignore-user-config` blendet `~/.codex/config.toml` aus: nur dieser
    /// Wert greift.
    pub effort: Option<String>,
    /// Optionaler Service-Tier (`-c service_tier="fast"|"flex"`).
    pub service_tier: Option<String>,
    /// Pfade zu Eingabebildern, die per `-i <pfad>` an Codex uebergeben werden.
    pub bild_pfade: Vec<PathBuf>,
}

/// Name des Rechteprofils, das Kalnor an Codex uebergibt.
pub const RECHTE_PROFIL: &str = "kalnor";

/// Features, die bei Stufe `none` abgeschaltet werden (Stand codex 0.166; neue Features
/// kommen bei Versionswechsel dazu): alles, was ein Werkzeug anbietet.
pub const NONE_FEATURES_AUS: [&str; 15] = [
    "shell_tool",
    "unified_exec",
    "view_image",
    "image_generation",
    "multi_agent",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "sleep_tool",
    "skill_search",
    "goals",
    "hooks",
    "worktrees",
    "code_mode_host",
];

impl CodexProfil {
    /// Angefordertes Modell, sofern gesetzt und nicht leer.
    #[must_use]
    pub fn modell(&self) -> Option<&str> {
        self.model.as_deref().filter(|wert| !wert.is_empty())
    }

    /// Thread-ID der Wiederaufnahme, sofern gesetzt und nicht leer.
    #[must_use]
    pub fn resume_id(&self) -> Option<&str> {
        self.resume.as_deref().filter(|wert| !wert.is_empty())
    }
}

/// Baut die feste Argumentliste. Reihenfolge ist Vertrag.
///
/// Neuer Lauf:
/// `exec --json --ignore-user-config --skip-git-repo-check -s <modus> -C <cwd> [-m <modell>] <prompt>`.
///
/// Wiederaufnahme (`resume` kennt weder `-C` noch `-s`; das Arbeitsverzeichnis
/// kommt aus dem Prozess, die Sandbox aus `-c`):
/// `exec resume --json --ignore-user-config --skip-git-repo-check -c sandbox_mode="<modus>" [-m <modell>] <thread> <prompt>`.
///
/// Der Prompt darf nicht leer sein und nicht mit `-` beginnen, damit er nicht
/// als Flag gelesen werden kann. Das Arbeitsverzeichnis muss absolut sein.
///
/// # Errors
///
/// Liefert `CodexFehler::LeererPrompt`, `CodexFehler::PromptBeginntMitBindestrich`,
/// `CodexFehler::ArbeitsverzeichnisNichtAbsolut`, `CodexFehler::WertBeginntMitBindestrich`
/// oder `CodexFehler::PfadUngueltig`, wenn Prompt, Arbeitsverzeichnis, Bildpfade
/// oder optionale Konfigurationswerte die Pruefung nicht bestehen.
pub fn codex_args(
    profil: &CodexProfil,
    prompt: &str,
    cwd: &Path,
) -> Result<Vec<OsString>, CodexFehler> {
    if prompt.is_empty() {
        return Err(CodexFehler::LeererPrompt);
    }
    if prompt.starts_with('-') {
        return Err(CodexFehler::PromptBeginntMitBindestrich);
    }
    if !cwd.is_absolute() {
        return Err(CodexFehler::ArbeitsverzeichnisNichtAbsolut(
            cwd.display().to_string(),
        ));
    }
    if let Some(modell) = profil.modell() {
        pruefe_wert("model", modell)?;
    }
    if let Some(session) = profil.resume_id() {
        pruefe_wert("resume", session)?;
    }

    let rechte = rechte_tabelle(profil)?;
    let mut argumente: Vec<OsString> = vec![OsString::from("exec")];
    if profil.resume_id().is_some() {
        argumente.push(OsString::from("resume"));
    }
    // `-i <FILE>...` ist variadisch; vor `--json --ignore-user-config --skip-git-repo-check`
    // setzen, damit das letzte `-i`-Argument nie den Prompt verschluckt.
    for pfad in &profil.bild_pfade {
        let text = pfad.to_string_lossy();
        if text.starts_with('-') {
            return Err(CodexFehler::WertBeginntMitBindestrich("image".to_owned()));
        }
        if text.is_empty() || !pfad.is_absolute() || text.contains('\0') {
            return Err(CodexFehler::PfadUngueltig(text.into_owned()));
        }
        argumente.push(OsString::from("-i"));
        argumente.push(pfad.as_os_str().to_owned());
    }
    argumente.extend(
        ["--json", "--ignore-user-config", "--skip-git-repo-check"]
            .into_iter()
            .map(OsString::from),
    );
    // Keine Sandbox-Flags (`-s`, `sandbox_mode`): sie wuerden das Rechteprofil ueberstimmen.
    // Bei einer Wiederaufnahme kommt das Arbeitsverzeichnis aus dem Prozess.
    if profil.resume_id().is_none() {
        argumente.push(OsString::from("-C"));
        argumente.push(cwd.as_os_str().to_owned());
    }
    argumente.extend(mcp_overrides(profil));
    if let Some(effort) = &profil.effort {
        pruefe_wert("effort", effort)?;
        if effort.is_empty() || !effort.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(CodexFehler::PfadUngueltig(format!("effort {effort}")));
        }
        argumente.push(OsString::from("-c"));
        argumente.push(OsString::from(format!(
            "model_reasoning_effort=\"{effort}\""
        )));
    }
    if let Some(tier) = profil.service_tier.as_deref().filter(|w| !w.is_empty()) {
        if !matches!(tier, "fast" | "flex") {
            return Err(CodexFehler::PfadUngueltig(format!("service_tier {tier}")));
        }
        argumente.push(OsString::from("-c"));
        argumente.push(OsString::from(format!("service_tier=\"{tier}\"")));
    }
    argumente.extend(zugriff_overrides(profil, &rechte));
    if let Some(modell) = profil.modell() {
        argumente.push(OsString::from("-m"));
        argumente.push(OsString::from(modell));
    }
    if let Some(session) = profil.resume_id() {
        argumente.push(OsString::from(session));
    }
    argumente.push(OsString::from(prompt));
    Ok(argumente)
}

/// Funktionen, die ueber ihre eigenen Wege MCP-Server mitbringen: die
/// Connector-Apps (`codex_apps`) und Plugins. `--ignore-user-config` entfernt nur
/// die `mcp_servers` aus `config.toml`; diese beiden bleiben standardmaessig an.
const MCP_QUELLEN_AUS: [&str; 2] = ["features.apps=false", "features.plugins=false"];

/// `-c`-Overrides fuer MCP: immer die zusaetzlichen Quellen abschalten, mit
/// Gateway genau den Server `kalnor`.
fn mcp_overrides(profil: &CodexProfil) -> Vec<OsString> {
    let mut werte: Vec<String> = MCP_QUELLEN_AUS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(gateway) = &profil.gateway {
        werte.extend(gateway.codex_overrides());
    }
    werte
        .into_iter()
        .flat_map(|w| [OsString::from("-c"), OsString::from(w)])
        .collect()
}

/// Quotiert einen Pfad fuer TOML; nur absolute Pfade ohne Anfuehrungszeichen,
/// Backslash und Steuerzeichen.
fn toml_pfad(pfad: &std::path::Path) -> Result<String, CodexFehler> {
    let text = pfad.to_string_lossy();
    if !pfad.is_absolute()
        || text
            .chars()
            .any(|c| c == '"' || c == '\\' || c.is_control())
    {
        return Err(CodexFehler::PfadUngueltig(text.into_owned()));
    }
    Ok(format!("\"{text}\""))
}

/// Dateisystem-Rechte des Profils `kalnor`: Basis lesend, Projekt lesend bzw. schreibend,
/// zusaetzliche Lese-Pfade, gesperrte Pfade (`none`) zuletzt.
fn rechte_tabelle(profil: &CodexProfil) -> Result<String, CodexFehler> {
    let projekt = if profil.sandbox == CodexSandbox::WorkspaceWrite {
        "write"
    } else {
        "read"
    };
    let mut teile = vec![
        "\":minimal\"=\"read\"".to_owned(),
        format!("\":project_roots\"={{\".\"=\"{projekt}\"}}"),
    ];
    for pfad in &profil.lese_pfade {
        teile.push(format!("{}=\"read\"", toml_pfad(pfad)?));
    }
    for pfad in &profil.gesperrte_pfade {
        teile.push(format!("{}=\"none\"", toml_pfad(pfad)?));
    }
    Ok(format!("{{{}}}", teile.join(",")))
}

/// `-c`-Overrides der Zugriffsstufe: Websuche immer aus (Netz hat nur die CLI selbst
/// und, nur bei `exec`, die Befehle), Rechteprofil mit Dateisystem und Netz der Befehle
/// (ersetzt die Sandbox-Flags), ohne Shell alle Werkzeug-Features aus.
fn zugriff_overrides(profil: &CodexProfil, rechte: &str) -> Vec<OsString> {
    let mut werte: Vec<String> = vec![
        "web_search=\"disabled\"".to_owned(),
        format!("default_permissions=\"{RECHTE_PROFIL}\""),
        format!("permissions.{RECHTE_PROFIL}.filesystem={rechte}"),
        format!(
            "permissions.{RECHTE_PROFIL}.network.enabled={}",
            profil.befehle_netz
        ),
    ];
    if profil.ohne_shell {
        for feature in NONE_FEATURES_AUS {
            werte.push(format!("features.{feature}=false"));
        }
        werte.push("project_doc_max_bytes=0".to_owned());
    }
    werte
        .into_iter()
        .flat_map(|w| [OsString::from("-c"), OsString::from(w)])
        .collect()
}

fn pruefe_wert(name: &str, wert: &str) -> Result<(), CodexFehler> {
    if wert.starts_with('-') {
        Err(CodexFehler::WertBeginntMitBindestrich(name.to_owned()))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    use super::{CodexProfil, CodexSandbox, codex_args};
    use crate::codex::CodexFehler;

    fn profil() -> CodexProfil {
        CodexProfil {
            model: None,
            sandbox: CodexSandbox::ReadOnly,
            resume: None,
            gateway: None,
            befehle_netz: false,
            ohne_shell: false,
            lese_pfade: vec![std::path::PathBuf::from("/opt/codex/bin")],
            gesperrte_pfade: vec![std::path::PathBuf::from("/h/.codex/auth.json")],
            effort: None,
            service_tier: None,
            bild_pfade: Vec::new(),
        }
    }

    #[test]
    fn bild_pfade_werden_als_i_uebergeben_und_unsichere_abgelehnt() {
        let mut wert = profil();
        wert.bild_pfade = vec![
            PathBuf::from("/run/user/1000/kalnor/img_1/input_1.png"),
            PathBuf::from("/run/user/1000/kalnor/img_1/input_2.jpg"),
        ];
        let a = codex_args(&wert, "beschreibe", Path::new("/w")).unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        let pos = t.iter().position(|w| w == "-i").unwrap();
        let skip = t.iter().position(|w| w == "--skip-git-repo-check").unwrap();
        assert!(pos < skip, "-i muss vor --skip-git-repo-check stehen");
        assert_eq!(
            &t[pos..pos + 5],
            [
                "-i",
                "/run/user/1000/kalnor/img_1/input_1.png",
                "-i",
                "/run/user/1000/kalnor/img_1/input_2.jpg",
                "--json",
            ]
        );
        assert_eq!(t.last().unwrap(), "beschreibe");
        assert!(
            crate::codex::pruefe_codex_policy(&a, &std::collections::BTreeMap::new()).is_empty()
        );

        let mut bindestrich = profil();
        bindestrich.bild_pfade = vec![PathBuf::from("-evil.png")];
        assert!(matches!(
            codex_args(&bindestrich, "p", Path::new("/w")),
            Err(CodexFehler::WertBeginntMitBindestrich(_))
        ));

        let mut relativ = profil();
        relativ.bild_pfade = vec![PathBuf::from("relativ.png")];
        assert!(matches!(
            codex_args(&relativ, "p", Path::new("/w")),
            Err(CodexFehler::PfadUngueltig(_))
        ));
    }

    fn texte(argumente: &[std::ffi::OsString]) -> Vec<&OsStr> {
        argumente.iter().map(|wert| wert.as_os_str()).collect()
    }

    fn strings(p: &CodexProfil) -> Vec<String> {
        codex_args(p, "p", Path::new("/w"))
            .unwrap()
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect()
    }

    const TABELLE_LESEN: &str = "permissions.kalnor.filesystem={\":minimal\"=\"read\",\":project_roots\"={\".\"=\"read\"},\"/opt/codex/bin\"=\"read\",\"/h/.codex/auth.json\"=\"none\"}";

    #[test]
    fn effort_wird_als_config_override_uebergeben() {
        assert!(
            !strings(&profil())
                .iter()
                .any(|w| w.starts_with("model_reasoning_effort"))
        );
        for stufe in ["low", "medium", "high", "xhigh"] {
            let mut wert = profil();
            wert.effort = Some(stufe.to_owned());
            let t = strings(&wert);
            let i = t
                .iter()
                .position(|w| w.starts_with("model_reasoning_effort"))
                .unwrap();
            assert_eq!(t[i], format!("model_reasoning_effort=\"{stufe}\""));
            assert_eq!(t[i - 1], "-c");
            // Die Nutzerkonfiguration bleibt aus: nur dieser Schalter wirkt.
            assert!(t.iter().any(|w| w == "--ignore-user-config"));
        }
        for schlecht in ["-x", "a\"b", "x y", ""] {
            let mut wert = profil();
            wert.effort = Some(schlecht.to_owned());
            assert!(
                codex_args(&wert, "p", Path::new("/w")).is_err(),
                "{schlecht:?}"
            );
        }
    }

    #[test]
    fn service_tier_erlaubt_nur_fast_und_flex() {
        for tier in ["fast", "flex"] {
            let mut wert = profil();
            wert.service_tier = Some(tier.to_owned());
            let a = codex_args(&wert, "p", Path::new("/w")).unwrap();
            let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
            assert!(
                t.windows(2)
                    .any(|w| w == ["-c", &format!("service_tier=\"{tier}\"")]),
                "{tier}"
            );
            assert!(
                crate::codex::pruefe_codex_policy(&a, &std::collections::BTreeMap::new())
                    .is_empty()
            );
        }
        for bad in ["priority", "auto", "ultra", "-x"] {
            let mut wert = profil();
            wert.service_tier = Some(bad.to_owned());
            assert!(codex_args(&wert, "p", Path::new("/w")).is_err(), "{bad}");
        }
    }

    #[test]
    fn neuer_lauf_hat_feste_reihenfolge_und_kein_sandbox_flag() {
        let argumente = codex_args(&profil(), "lies README", Path::new("/work/x")).unwrap();
        assert_eq!(
            texte(&argumente),
            vec![
                OsStr::new("exec"),
                OsStr::new("--json"),
                OsStr::new("--ignore-user-config"),
                OsStr::new("--skip-git-repo-check"),
                OsStr::new("-C"),
                OsStr::new("/work/x"),
                OsStr::new("-c"),
                OsStr::new("features.apps=false"),
                OsStr::new("-c"),
                OsStr::new("features.plugins=false"),
                OsStr::new("-c"),
                OsStr::new("web_search=\"disabled\""),
                OsStr::new("-c"),
                OsStr::new("default_permissions=\"kalnor\""),
                OsStr::new("-c"),
                OsStr::new(TABELLE_LESEN),
                OsStr::new("-c"),
                OsStr::new("permissions.kalnor.network.enabled=false"),
                OsStr::new("lies README"),
            ]
        );
        // `-s` und `sandbox_mode` wuerden das Profil ueberstimmen.
        let t = strings(&profil());
        assert!(!t.iter().any(|w| w == "-s" || w.starts_with("sandbox_mode")));
    }

    #[test]
    fn schreibmodus_setzt_projekt_auf_write_und_modell_vor_den_prompt() {
        let mut wert = profil();
        wert.model = Some("gpt-5.1-codex".to_owned());
        wert.sandbox = CodexSandbox::WorkspaceWrite;
        let t = strings(&wert);
        assert!(t.contains(&TABELLE_LESEN.replace("\".\"=\"read\"", "\".\"=\"write\"")));
        let n = t.len();
        assert_eq!(&t[n - 3..], ["-m", "gpt-5.1-codex", "p"]);
    }

    #[test]
    fn resume_hat_kein_cwd_und_kein_sandbox_flag() {
        let mut wert = profil();
        wert.resume = Some("01a1ca53-39c9-7810-b242-f6d77e96b851".to_owned());
        let t = strings(&wert);
        assert_eq!(&t[..3], ["exec", "resume", "--json"]);
        assert!(!t.contains(&"-C".to_owned()) && !t.contains(&"-s".to_owned()));
        assert!(!t.iter().any(|w| w.starts_with("sandbox_mode")));
        assert!(t.contains(&"default_permissions=\"kalnor\"".to_owned()));
        assert!(t.contains(&TABELLE_LESEN.to_owned()));
        let n = t.len();
        assert_eq!(&t[n - 2..], ["01a1ca53-39c9-7810-b242-f6d77e96b851", "p"]);
    }

    #[test]
    fn resume_mit_modell_setzt_modell_vor_die_session() {
        let mut wert = profil();
        wert.model = Some("m".to_owned());
        wert.resume = Some("tid".to_owned());
        wert.sandbox = CodexSandbox::WorkspaceWrite;
        let t = strings(&wert);
        let n = t.len();
        assert_eq!(&t[n - 4..], ["-m", "m", "tid", "p"]);
    }

    #[test]
    fn rechteprofil_netz_shell_und_gesperrte_pfade() {
        let lesen = strings(&profil());
        assert!(lesen.contains(&"permissions.kalnor.network.enabled=false".to_owned()));
        assert!(lesen.contains(&"web_search=\"disabled\"".to_owned()));
        assert!(!lesen.iter().any(|w| w.starts_with("features.shell_tool")));
        // Das Abo-Token ist fuer Befehle unlesbar, auf jeder Stufe.
        assert!(
            lesen
                .iter()
                .any(|w| w.contains("\"/h/.codex/auth.json\"=\"none\""))
        );
        let mut exec = profil();
        exec.sandbox = CodexSandbox::WorkspaceWrite;
        exec.befehle_netz = true;
        let t = strings(&exec);
        assert!(t.contains(&"permissions.kalnor.network.enabled=true".to_owned()));
        assert!(
            t.iter()
                .any(|w| w.contains("\"/h/.codex/auth.json\"=\"none\""))
        );
        // none: alle Werkzeug-Features aus, keine Projektdoku.
        let mut keine = profil();
        keine.ohne_shell = true;
        let keine = strings(&keine);
        for f in super::NONE_FEATURES_AUS {
            assert!(keine.contains(&format!("features.{f}=false")), "{f}");
        }
        assert!(keine.contains(&"features.view_image=false".to_owned()));
        assert!(keine.contains(&"project_doc_max_bytes=0".to_owned()));
        // Policy bleibt sauber.
        let a = codex_args(&profil(), "p", Path::new("/w")).unwrap();
        assert!(
            crate::codex::pruefe_codex_policy(&a, &std::collections::BTreeMap::new()).is_empty()
        );
    }

    #[test]
    fn unsichere_pfade_der_rechtetabelle_werden_abgelehnt() {
        for schlecht in ["rel/pfad", "/a\"b", "/a\\b", "/a\nb"] {
            let mut wert = profil();
            wert.gesperrte_pfade = vec![std::path::PathBuf::from(schlecht)];
            assert!(
                matches!(
                    codex_args(&wert, "p", Path::new("/w")),
                    Err(CodexFehler::PfadUngueltig(_))
                ),
                "{schlecht}"
            );
        }
    }

    #[test]
    fn globale_mcp_server_kommen_nicht_durch() {
        // Ohne Gateway: keine Server, Connector-Apps und Plugins aus.
        let a = codex_args(&profil(), "p", Path::new("/w")).unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        assert!(t.contains(&"--ignore-user-config".to_owned()));
        assert!(t.contains(&"features.apps=false".to_owned()));
        assert!(t.contains(&"features.plugins=false".to_owned()));
        assert!(!t.iter().any(|w| w.starts_with("mcp_servers")));
        // Mit Gateway: genau der Server kalnor, sonst nichts.
        let mut wert = profil();
        wert.gateway = Some(crate::gateway::GatewayEintrag {
            programm: std::path::PathBuf::from("/usr/bin/kalnor"),
            socket: std::path::PathBuf::from("/run/x/broker.sock"),
            mcp: vec!["gridcraft".to_owned()],
            mcp_write: vec![],
            allow_risk: false,
            skills: None,
        });
        let a = codex_args(&wert, "p", Path::new("/w")).unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        let server: Vec<&String> = t.iter().filter(|w| w.starts_with("mcp_servers")).collect();
        assert_eq!(server.len(), 4);
        assert!(server.iter().all(|w| w.starts_with("mcp_servers.kalnor.")));
        assert!(t.iter().any(|w| w.contains("mcp-proxy")));
        // Der Prompt bleibt das letzte Argument.
        assert_eq!(t.last().unwrap(), "p");
        let pol = crate::codex::pruefe_codex_policy(&a, &std::collections::BTreeMap::new());
        assert!(pol.is_empty(), "{pol:?}");
    }

    #[test]
    fn leere_optionen_zaehlen_als_nicht_gesetzt() {
        let mut wert = profil();
        wert.model = Some(String::new());
        wert.resume = Some(String::new());
        let argumente = codex_args(&wert, "p", Path::new("/w")).unwrap();
        assert_eq!(argumente.len(), 19);
        assert_eq!(argumente[1], OsStr::new("--json"));
    }

    #[test]
    fn leerer_prompt_und_bindestrich_werden_abgelehnt() {
        assert!(matches!(
            codex_args(&profil(), "", Path::new("/w")),
            Err(CodexFehler::LeererPrompt)
        ));
        assert!(matches!(
            codex_args(&profil(), "-x", Path::new("/w")),
            Err(CodexFehler::PromptBeginntMitBindestrich)
        ));
    }

    #[test]
    fn werte_mit_bindestrich_werden_abgelehnt() {
        let mut wert = profil();
        wert.model = Some("-x".to_owned());
        assert!(matches!(
            codex_args(&wert, "ok", Path::new("/w")),
            Err(CodexFehler::WertBeginntMitBindestrich(_))
        ));
        let mut wert = profil();
        wert.resume = Some("--last".to_owned());
        assert!(matches!(
            codex_args(&wert, "ok", Path::new("/w")),
            Err(CodexFehler::WertBeginntMitBindestrich(_))
        ));
    }

    #[test]
    fn relatives_arbeitsverzeichnis_wird_abgelehnt() {
        assert!(matches!(
            codex_args(&profil(), "ok", Path::new("relativ")),
            Err(CodexFehler::ArbeitsverzeichnisNichtAbsolut(_))
        ));
    }

    #[test]
    fn sandbox_modus_parst_nur_erlaubte_werte() {
        assert_eq!(
            CodexSandbox::parsen("read-only"),
            Some(CodexSandbox::ReadOnly)
        );
        assert_eq!(
            CodexSandbox::parsen("workspace-write"),
            Some(CodexSandbox::WorkspaceWrite)
        );
        assert_eq!(CodexSandbox::parsen("danger-full-access"), None);
    }
}
