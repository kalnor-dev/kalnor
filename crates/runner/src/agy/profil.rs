//! Festes Argument-Schema fuer `agy` im Abo-Betrieb.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::agy::AgyFehler;
use crate::gateway::{AgyStufe, GatewayEintrag};

/// Reduziertes Profil fuer einen deterministischen `agy`-Abo-Lauf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyProfil {
    /// Zugriffsstufe (`none`/`read` -> kein `--mode`, `write`/`exec` -> `--mode accept-edits`).
    pub stufe: AgyStufe,
    /// Angefordertes Modell (`--model`); `None` oder leer nutzt den Standard der CLI.
    pub model: Option<String>,
    /// Effort-Stufe (`--effort low|medium|high|xhigh|max`); `None` laesst den Standard.
    pub effort: Option<String>,
    /// Optionaler Agent (`--agent <name>`); `None` oder leer nutzt den Standard der CLI.
    pub agent: Option<String>,
    /// Wiederaufnahme-Konversation (`--conversation`); `None` oder leer startet neu.
    pub conversation: Option<String>,
    /// Ephemere `--settings`-JSON-Datei fuer diesen Lauf (muss absolut sein).
    pub settings_pfad: PathBuf,
    /// Aktiviert `--sandbox` in der CLI (in `bwrap` geprueft).
    pub sandbox: bool,
    /// Prompt ueber `--input-format stream-json` auf stdin statt `-p` in argv.
    pub stream_input: bool,
    /// MCP-Gateway (`kalnor`-Proxy in `~/.gemini/config/mcp_config.json` und `run_started`).
    pub gateway: Option<GatewayEintrag>,
    /// Zusaetzliche, nur lesend eingebundene Ordner (`--add-dir <pfad>`).
    pub lese_ordner: Vec<PathBuf>,
}

impl AgyProfil {
    /// Angefordertes Modell, sofern gesetzt und nicht leer.
    #[must_use]
    pub fn modell(&self) -> Option<&str> {
        self.model.as_deref().filter(|w| !w.is_empty())
    }

    /// Konversations-ID fuer `--conversation`, sofern gesetzt und nicht leer.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&str> {
        self.conversation.as_deref().filter(|w| !w.is_empty())
    }

    /// Konfigurierter Agent (`--agent`), sofern gesetzt und nicht leer.
    #[must_use]
    pub fn agent_name(&self) -> Option<&str> {
        self.agent.as_deref().filter(|w| !w.is_empty())
    }

    /// Effektiver `--mode`-Wert fuer `agy` passend zur Zugriffsstufe.
    ///
    /// Bei `Kein`/`Lesen` bleibt `--mode` ungesetzt, weil `--mode plan` bei `agy`
    /// das `/plan`-Kommando aktiviert und das Modell zum Anlegen einer `plan.md`
    /// zwingt; Read-Only wird ueber `permissions.deny` und das `bwrap`-Overlay
    /// erzwungen. Bei `Schreiben` gilt `accept-edits` (nur Datei-Edits); erst bei
    /// `Ausfuehren` laeuft `agy` mit `--mode auto`, damit `run_command` in der
    /// `bwrap`- und Terminal-Sandbox ohne interaktive Rueckfrage ausfuehren darf.
    #[must_use]
    pub fn mode_wert(&self) -> Option<&'static str> {
        match self.stufe {
            AgyStufe::Kein | AgyStufe::Lesen => None,
            AgyStufe::Schreiben => Some("accept-edits"),
            AgyStufe::Ausfuehren => Some("auto"),
        }
    }
}

/// Baut die feste Argumentliste fuer `agy`. Reihenfolge ist Vertrag.
///
/// # Errors
///
/// Liefert `AgyFehler::LeererPrompt`, `AgyFehler::PromptBeginntMitBindestrich`,
/// `AgyFehler::PfadUngueltig`, `AgyFehler::WertBeginntMitBindestrich` oder
/// `AgyFehler::WertUngueltig`, wenn Prompt, Settings-Pfad oder optionale
/// Flag-Werte die Validierung nicht bestehen.
pub fn agy_args(profil: &AgyProfil, prompt: &str) -> Result<Vec<OsString>, AgyFehler> {
    if prompt.is_empty() {
        return Err(AgyFehler::LeererPrompt);
    }
    if !profil.stream_input && prompt.starts_with('-') {
        return Err(AgyFehler::PromptBeginntMitBindestrich);
    }

    let settings_text = profil.settings_pfad.to_string_lossy();
    if settings_text.starts_with('-') {
        return Err(AgyFehler::WertBeginntMitBindestrich(
            "settings_pfad".to_owned(),
        ));
    }
    if settings_text.is_empty()
        || !profil.settings_pfad.is_absolute()
        || settings_text.contains('\0')
    {
        return Err(AgyFehler::PfadUngueltig(settings_text.into_owned()));
    }

    if let Some(model) = profil.modell() {
        pruefe_wert("model", model)?;
    }
    if let Some(effort) = profil.effort.as_deref().filter(|w| !w.is_empty()) {
        pruefe_wert("effort", effort)?;
    }
    if let Some(agent) = profil.agent_name() {
        pruefe_agent_wert(agent)?;
    }
    if let Some(session) = profil.conversation_id() {
        pruefe_wert("conversation", session)?;
    }

    let mut argumente: Vec<OsString> = Vec::new();
    if !profil.stream_input {
        argumente.push(OsString::from("-p"));
        argumente.push(OsString::from(prompt));
    }
    argumente.push(OsString::from("--output-format"));
    argumente.push(OsString::from("stream-json"));
    if profil.stream_input {
        argumente.push(OsString::from("--input-format"));
        argumente.push(OsString::from("stream-json"));
    }
    if let Some(mode) = profil.mode_wert() {
        argumente.push(OsString::from("--mode"));
        argumente.push(OsString::from(mode));
    }
    if profil.sandbox {
        argumente.push(OsString::from("--sandbox"));
    }
    argumente.push(OsString::from("--settings"));
    argumente.push(profil.settings_pfad.as_os_str().to_owned());

    if let Some(model) = profil.modell() {
        argumente.push(OsString::from("--model"));
        argumente.push(OsString::from(model));
    }
    if let Some(effort) = profil.effort.as_deref().filter(|w| !w.is_empty()) {
        argumente.push(OsString::from("--effort"));
        argumente.push(OsString::from(effort));
    }
    if let Some(agent) = profil.agent_name() {
        argumente.push(OsString::from("--agent"));
        argumente.push(OsString::from(agent));
    }
    if let Some(session) = profil.conversation_id() {
        argumente.push(OsString::from("--conversation"));
        argumente.push(OsString::from(session));
    }
    for ordner in &profil.lese_ordner {
        let text = ordner.to_string_lossy();
        pruefe_wert("add-dir", &text)?;
        if text.is_empty() || !ordner.is_absolute() || text.contains('\0') {
            return Err(AgyFehler::PfadUngueltig(text.into_owned()));
        }
        argumente.push(OsString::from("--add-dir"));
        argumente.push(ordner.as_os_str().to_owned());
    }

    Ok(argumente)
}

/// Baut eine einzelne NDJSON-Eingabezeile fuer `agy --input-format stream-json`.
///
/// Drahtformat (geprueft gegen `agy 1.5.24`):
/// `{"event":"user","message":{"role":"user","content":[{"type":"text","text":"..."}]}}`
///
/// # Errors
///
/// Liefert `AgyFehler::LeererPrompt` bei leerem Prompt oder
/// `AgyFehler::WertUngueltig`, wenn die JSON-Serialisierung fehlschlaegt.
pub fn agy_stream_eingabe_zeile(prompt: &str) -> Result<Vec<u8>, AgyFehler> {
    if prompt.is_empty() {
        return Err(AgyFehler::LeererPrompt);
    }
    let zeile = serde_json::json!({
        "event": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "text",
                "text": prompt,
            }],
        }
    });
    let mut bytes =
        serde_json::to_vec(&zeile).map_err(|f| AgyFehler::WertUngueltig(f.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn pruefe_wert(name: &str, wert: &str) -> Result<(), AgyFehler> {
    if wert.starts_with('-') {
        Err(AgyFehler::WertBeginntMitBindestrich(name.to_owned()))
    } else {
        Ok(())
    }
}

fn pruefe_agent_wert(agent: &str) -> Result<(), AgyFehler> {
    pruefe_wert("agent", agent)?;
    if agent.len() > 64
        || !agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(AgyFehler::WertUngueltig("agent".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use super::{AgyProfil, agy_args};
    use crate::agy::AgyFehler;
    use crate::gateway::{AgyStufe, agy_settings_json};

    fn profil(settings_pfad: PathBuf) -> AgyProfil {
        AgyProfil {
            stufe: AgyStufe::Lesen,
            model: Some("gemini-3-pro".to_owned()),
            effort: None,
            agent: None,
            conversation: None,
            settings_pfad,
            sandbox: true,
            stream_input: false,
            gateway: None,
            lese_ordner: Vec::new(),
        }
    }

    #[test]
    fn baut_feste_parameterreihenfolge_ohne_disable_slash_commands() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(&settings, agy_settings_json(AgyStufe::Lesen, false, true)).unwrap();

        let args = agy_args(&profil(settings.clone()), "lies datei").unwrap();
        let texte: Vec<&OsStr> = args.iter().map(|a| a.as_os_str()).collect();
        assert_eq!(
            texte,
            vec![
                OsStr::new("-p"),
                OsStr::new("lies datei"),
                OsStr::new("--output-format"),
                OsStr::new("stream-json"),
                OsStr::new("--sandbox"),
                OsStr::new("--settings"),
                settings.as_os_str(),
                OsStr::new("--model"),
                OsStr::new("gemini-3-pro"),
            ]
        );
        assert!(!texte.iter().any(|a| *a == OsStr::new("--mode")));
        assert!(
            !texte
                .iter()
                .any(|a| *a == OsStr::new("--disable-slash-commands"))
        );
        assert!(crate::agy::pruefe_agy_policy(&args, &crate::agy::agy_kind_env()).is_empty());
    }

    #[test]
    fn lese_ordner_werden_als_add_dir_uebergeben_und_geprueft() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(&settings, agy_settings_json(AgyStufe::Lesen, false, true)).unwrap();
        let mut p = profil(settings.clone());
        p.lese_ordner = vec!["/tmp/ref-a".into()];
        let args = agy_args(&p, "lies").unwrap();
        assert!(
            args.windows(2)
                .any(|w| w == [OsStr::new("--add-dir"), OsStr::new("/tmp/ref-a")])
        );
        assert!(crate::agy::pruefe_agy_policy(&args, &crate::agy::agy_kind_env()).is_empty());

        for bad in ["rel/dir", "-flag", "/tmp/nul\0dir", ""] {
            let mut schlecht = profil(settings.clone());
            schlecht.lese_ordner = vec![bad.into()];
            assert!(agy_args(&schlecht, "lies").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mode_folgt_zugriffsstufe() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("s.json");
        for (stufe, erwartet) in [
            (AgyStufe::Kein, None),
            (AgyStufe::Lesen, None),
            (AgyStufe::Schreiben, Some("accept-edits")),
            (AgyStufe::Ausfuehren, Some("auto")),
        ] {
            std::fs::write(&settings, agy_settings_json(stufe, false, true)).unwrap();
            let mut p = profil(settings.clone());
            p.stufe = stufe;
            let a = agy_args(&p, "ok").unwrap();
            let gefunden = a
                .iter()
                .position(|x| x == "--mode")
                .map(|i| a[i + 1].to_str().unwrap());
            assert_eq!(gefunden, erwartet);
            assert!(crate::agy::pruefe_agy_policy(&a, &crate::agy::agy_kind_env()).is_empty());
        }
    }

    #[test]
    fn stream_input_nutzt_input_format_ohne_p_in_argv() {
        let mut p = profil(PathBuf::from("/tmp/agy-settings.json"));
        p.stream_input = true;
        p.sandbox = false;
        p.effort = Some("high".to_owned());
        p.conversation = Some("conv-123".to_owned());
        let a = agy_args(&p, "prompt").unwrap();
        let t: Vec<String> = a.iter().map(|w| w.to_string_lossy().into_owned()).collect();
        assert!(!t.contains(&"-p".to_owned()));
        assert!(!t.contains(&"prompt".to_owned()));
        assert!(!t.contains(&"--sandbox".to_owned()));
        assert_eq!(
            t,
            vec![
                "--output-format",
                "stream-json",
                "--input-format",
                "stream-json",
                "--settings",
                "/tmp/agy-settings.json",
                "--model",
                "gemini-3-pro",
                "--effort",
                "high",
                "--conversation",
                "conv-123",
            ]
        );
    }

    #[test]
    fn lehnt_leeren_prompt_bindestrich_und_relativen_settings_pfad_ab() {
        let abs = PathBuf::from("/tmp/s.json");
        assert!(matches!(
            agy_args(&profil(abs.clone()), ""),
            Err(AgyFehler::LeererPrompt)
        ));
        assert!(matches!(
            agy_args(&profil(abs.clone()), "-p"),
            Err(AgyFehler::PromptBeginntMitBindestrich)
        ));

        let mut p = profil(PathBuf::from("relativ/s.json"));
        assert!(matches!(
            agy_args(&p, "ok"),
            Err(AgyFehler::PfadUngueltig(_))
        ));

        p.settings_pfad = PathBuf::from("-evil.json");
        assert!(matches!(
            agy_args(&p, "ok"),
            Err(AgyFehler::WertBeginntMitBindestrich(_))
        ));

        for setter in [
            |x: &mut AgyProfil| x.model = Some("-m".to_owned()),
            |x: &mut AgyProfil| x.effort = Some("-e".to_owned()),
            |x: &mut AgyProfil| x.agent = Some("-a".to_owned()),
            |x: &mut AgyProfil| x.conversation = Some("--conv".to_owned()),
        ] {
            let mut bad = profil(abs.clone());
            setter(&mut bad);
            assert!(matches!(
                agy_args(&bad, "ok"),
                Err(AgyFehler::WertBeginntMitBindestrich(_))
            ));
        }

        for ungueltig in ["mit leerzeichen", "mit/slash", "x\0y", &"a".repeat(65)] {
            let mut bad = profil(abs.clone());
            bad.agent = Some(ungueltig.to_owned());
            assert!(matches!(
                agy_args(&bad, "ok"),
                Err(AgyFehler::WertUngueltig(_))
            ));
        }

        let mut ok_agent = profil(abs.clone());
        ok_agent.agent = Some("code_reviewer-1.0".to_owned());
        let args = agy_args(&ok_agent, "ok").unwrap();
        let pos = args.iter().position(|a| a == "--agent").unwrap();
        assert_eq!(args[pos + 1], "code_reviewer-1.0");

        let dir = tempfile::tempdir().unwrap();
        let temp_settings = dir.path().join("agy-settings.json");
        std::fs::write(
            &temp_settings,
            agy_settings_json(AgyStufe::Lesen, false, true),
        )
        .unwrap();
        let mut stream_dash = profil(temp_settings);
        stream_dash.stream_input = true;
        let dash_prompt = "- Punkt 1\n- Punkt 2";
        let stream_args = agy_args(&stream_dash, dash_prompt).unwrap();
        assert_eq!(
            crate::agy::pruefe_agy_policy(&stream_args, &crate::agy::agy_kind_env()),
            Vec::<String>::new()
        );
        let ndjson = super::agy_stream_eingabe_zeile(dash_prompt).unwrap();
        assert!(ndjson.ends_with(b"\n"));
        let parsed: serde_json::Value = serde_json::from_slice(&ndjson).unwrap();
        assert_eq!(parsed["event"], "user");
        assert!(parsed.get("type").is_none());
        assert_eq!(parsed["message"]["role"], "user");
        assert_eq!(parsed["message"]["content"][0]["text"], dash_prompt);
    }
}
