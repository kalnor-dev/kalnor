//! Registriert den nachweisbar verfuegbaren Windows-SessionStart.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::fehler::Fehler;
use crate::wissen::windows::Wurzel;

use super::{
    acl_pruefen, atomar_schreiben_modus, codex_konfig, home_dir, parse_json_objekt,
    pruefe_vertrauen, registry_lesen, run_mit_timeout, sync_sperre, vertraute_konten,
    vorfahren_pruefen,
};

const START: &str = "SessionStart";
const SUBCOMMAND: &str = "session-start";

#[derive(Clone, Copy)]
enum Client {
    Claude,
    Codex,
}

impl Client {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    fn konfig(self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => home.join(".claude/settings.json"),
            Self::Codex => codex_konfig(home).with_file_name("hooks.json"),
        }
    }

    fn neuer_hook(self, binary: &str) -> Value {
        let mut handler = json!({
            "type": "command",
            "statusMessage": "Kalnor: Wissen laden"
        });
        self.handler_aktualisieren(&mut handler, binary);
        handler
    }

    fn handler_aktualisieren(self, handler: &mut Value, binary: &str) {
        match self {
            Self::Claude => {
                handler["command"] = json!(binary);
                handler["args"] = json!(["hook", SUBCOMMAND]);
            }
            Self::Codex => {
                let command = format!("{binary} hook {SUBCOMMAND}");
                if handler.get("command").is_none() {
                    handler["command"] = json!(command);
                }
                handler["commandWindows"] = json!(command);
            }
        }
    }
}

pub(super) fn ausfuehren(binary: Option<&Path>, wissen_repo: Option<&Path>) -> Result<i32, Fehler> {
    if wissen_repo.is_some() {
        return Err(Fehler::Bedienung(
            "--wissen-repo ist bei der lokalen Windows-Hookregistrierung nicht verfuegbar."
                .to_owned(),
        ));
    }

    let home = home_dir()?;
    // Die Prozesshilfe benutzt das Benutzerprofil als Arbeitsverzeichnis.
    let profil = Wurzel::schreibend_oeffnen(&home)?;
    vorfahren_pruefen(&profil)?;
    pruefe_vertrauen(profil.ordner_handle())?;
    let standard_binary = home.join(".local/bin/kalnor.exe");
    let binary = binary.unwrap_or(&standard_binary);
    let (pfad, _ordner, _datei) = binary_pruefen(binary)?;
    let (code, stdout, _) = run_mit_timeout(
        binary,
        &["hook", SUBCOMMAND, "--help"],
        Duration::from_secs(5),
        &[("PATH", "")],
    )
    .map_err(|_| {
        Fehler::Bedienung("Windows-Hook-Binary konnte nicht geprueft werden".to_owned())
    })?;
    if code != 0 || !stdout.contains(SUBCOMMAND) {
        return Err(Fehler::Bedienung(
            "Windows-Hook-Binary bietet session-start nicht an".to_owned(),
        ));
    }

    let _sperre = sync_sperre()?;
    let codex = Client::Codex.konfig(&home);
    if !codex.starts_with(&home) {
        return Err(Fehler::Bedienung(
            "CODEX_HOME muss im lokalen Benutzerprofil liegen".to_owned(),
        ));
    }
    registrieren(&home, codex, &pfad)?;
    println!("OFFEN: PreToolUse-Guards, Flush und agy-Adapter bleiben im bisherigen Bestand.");
    Ok(1)
}

/// Haelt Pfadkette und Executable bis nach dem Schreiben der Konfiguration offen.
fn binary_pruefen(pfad: &Path) -> Result<(String, Wurzel, std::fs::File), Fehler> {
    let ungueltig = || {
        Fehler::Bedienung(
            "--binary muss auf eine lokale kalnor.exe mit shell-tauglichem Windows-Pfad zeigen"
                .to_owned(),
        )
    };
    let text = pfad.to_str().ok_or_else(ungueltig)?;
    let norm = text.replace('\\', "/");
    let sicher = matches!(norm.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..])
        && norm[3..].split('/').all(|teil| {
            !teil.is_empty()
                && !teil.ends_with('.')
                && teil
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
    if !sicher
        || !pfad
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("kalnor.exe"))
    {
        return Err(ungueltig());
    }
    let ordner = Wurzel::oeffnen(pfad.parent().ok_or_else(ungueltig)?)?;
    let datei = ordner.oeffne_datei(Path::new("kalnor.exe"))?;
    vorfahren_pruefen(&ordner)?;
    pruefe_vertrauen(ordner.ordner_handle())?;
    pruefe_vertrauen(&datei)?;
    Ok((norm.replace('/', "\\"), ordner, datei))
}

fn registrieren(home: &Path, codex: PathBuf, binary: &str) -> Result<(), Fehler> {
    let mut plaene = Vec::new();
    for (client, pfad) in [
        (Client::Claude, Client::Claude.konfig(home)),
        (Client::Codex, codex),
    ] {
        let parent = pfad
            .parent()
            .ok_or_else(|| io::Error::other("Hook-Datei ohne Ordner"))?;
        let ordner = match Wurzel::schreibend_oeffnen(parent) {
            Ok(ordner) => ordner,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                println!("OFFEN: {}-Konfigurationsordner fehlt", client.name());
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        vorfahren_pruefen(&ordner)?;
        acl_pruefen(ordner.ordner_handle(), &vertraute_konten()?, true)?;
        let alt = registry_lesen(&pfad)?;
        let mut objekt = parse_json_objekt(alt.as_deref(), false).map_err(|_| {
            Fehler::Bedienung(format!(
                "{}: Hook-Konfiguration ist kein JSON-Objekt",
                client.name()
            ))
        })?;
        let geaendert = merge_session_start(&mut objekt, client, binary)
            .map_err(|grund| Fehler::Bedienung(format!("{}: {grund}", client.name())))?;
        if geaendert {
            let mut neu = serde_json::to_string_pretty(&objekt)?;
            neu.push('\n');
            plaene.push((client, pfad, ordner, alt, neu));
        } else {
            println!("{}-SessionStart: bereits aktuell", client.name());
        }
    }
    for (client, pfad, _ordner, alt, neu) in plaene {
        atomar_schreiben_modus(&pfad, alt.as_deref(), neu.as_bytes())?;
        println!("{}-SessionStart: registriert", client.name());
    }
    Ok(())
}

fn merge_session_start(
    objekt: &mut Map<String, Value>,
    client: Client,
    binary: &str,
) -> Result<bool, &'static str> {
    if hooks_deaktiviert(objekt.get("disableAllHooks"), client) {
        return Err("Claude-Hooks sind deaktiviert oder disableAllHooks ist ungueltig");
    }
    let hooks = objekt.entry("hooks").or_insert_with(|| json!({}));
    let hooks = hooks
        .as_object_mut()
        .ok_or("'hooks' muss ein Objekt sein")?;
    let start = hooks.entry(START).or_insert_with(|| json!([]));
    let gruppen = start
        .as_array_mut()
        .ok_or("'SessionStart' muss eine Liste sein")?;
    let mut gefunden = None;
    for (i, gruppe) in gruppen.iter().enumerate() {
        let handler = gruppe["hooks"]
            .as_array()
            .ok_or("SessionStart-Gruppe ohne Hook-Liste")?;
        if !allgemeiner_matcher(gruppe) {
            continue;
        }
        for (j, h) in handler.iter().enumerate() {
            if eigener_start(h, client) && gefunden.replace((i, j)).is_some() {
                return Err("Mehrere allgemeine Kalnor-SessionStart-Handler gefunden");
            }
        }
    }
    if let Some((i, j)) = gefunden {
        let handler = &mut gruppen[i]["hooks"][j];
        let vorher = handler.clone();
        client.handler_aktualisieren(handler, binary);
        Ok(*handler != vorher)
    } else {
        gruppen.push(json!({"hooks":[client.neuer_hook(binary)]}));
        Ok(true)
    }
}

fn hooks_deaktiviert(wert: Option<&Value>, client: Client) -> bool {
    matches!(client, Client::Claude) && wert.is_some_and(|wert| wert.as_bool() != Some(false))
}

fn allgemeiner_matcher(gruppe: &Value) -> bool {
    gruppe
        .get("matcher")
        .is_none_or(|wert| wert.as_str().is_some_and(|m| matches!(m, "" | "*")))
}

fn codex_start_befehl(handler: &Value) -> Option<&str> {
    let befehl = handler
        .get("commandWindows")
        .unwrap_or(&handler["command"])
        .as_str()?;
    befehl.strip_suffix(" hook session-start")
}

pub(super) fn pruefe_session_start(home: &Path) -> [(&'static str, Result<(), &'static str>); 2] {
    [Client::Claude, Client::Codex].map(|client| {
        let label = match client {
            Client::Claude => "SessionStart (Claude)",
            Client::Codex => "SessionStart (Codex)",
        };
        (label, session_start_vertrauenswuerdig(home, client))
    })
}

fn session_start_vertrauenswuerdig(home: &Path, client: Client) -> Result<(), &'static str> {
    let pfad = client.konfig(home);
    if !pfad.starts_with(home) {
        return Err("Hook-Konfiguration liegt ausserhalb des Benutzerprofils");
    }
    let unsicher = |_| "Hook-Konfiguration nicht sicher lesbar";
    let parent = pfad.parent().ok_or("Hook-Konfigurationsordner fehlt")?;
    let ordner = Wurzel::oeffnen(parent).map_err(unsicher)?;
    vorfahren_pruefen(&ordner).map_err(unsicher)?;
    acl_pruefen(
        ordner.ordner_handle(),
        &vertraute_konten().map_err(unsicher)?,
        true,
    )
    .map_err(unsicher)?;
    let text = registry_lesen(&pfad).map_err(unsicher)?;
    let settings = parse_json_objekt(text.as_deref(), false).map_err(|_| "Hook-JSON ungueltig")?;
    if hooks_deaktiviert(settings.get("disableAllHooks"), client) {
        return Err("Claude-Hooks sind deaktiviert oder disableAllHooks ist ungueltig");
    }
    let start = settings
        .get("hooks")
        .and_then(|hooks| hooks[START].as_array())
        .ok_or("SessionStart fehlt oder ist ungueltig")?;
    let mut nativ = None;
    for gruppe in start.iter().filter(|gruppe| allgemeiner_matcher(gruppe)) {
        let handler = gruppe["hooks"]
            .as_array()
            .ok_or("SessionStart-Gruppe ohne Hook-Liste")?;
        for hook in handler.iter().filter(|hook| hook["type"] == "command") {
            let befehl = match client {
                Client::Claude if hook["args"] == json!(["hook", SUBCOMMAND]) => {
                    hook["command"].as_str()
                }
                Client::Codex => codex_start_befehl(hook),
                Client::Claude => None,
            };
            if let Some(pfad) = befehl.filter(|pfad| kalnor_programm(pfad))
                && nativ.replace(pfad).is_some()
            {
                return Err("Mehrere allgemeine Kalnor-SessionStart-Handler");
            }
        }
    }
    let binary = nativ.ok_or("Nativer allgemeiner Kalnor-SessionStart-Handler fehlt")?;
    binary_pruefen(Path::new(binary))
        .map_err(|_| "Registrierter Binary-Pfad nicht vertrauenswuerdig")?;
    Ok(())
}

fn eigener_start(handler: &Value, client: Client) -> bool {
    if handler["type"] != "command" {
        return false;
    }
    let cmd = handler["command"].as_str().unwrap_or("");
    match client {
        Client::Claude => {
            (kalnor_programm(cmd) && handler["args"] == json!(["hook", SUBCOMMAND]))
                || (cmd.rsplit(['/', '\\']).next().is_some_and(|name| {
                    matches!(name, "python" | "python3" | "python.exe" | "py.exe")
                }) && handler["args"]
                    .as_array()
                    .and_then(|a| (a.len() == 1).then(|| a[0].as_str()).flatten())
                    .is_some_and(legacy_start))
        }
        Client::Codex => codex_start_befehl(handler).is_some_and(kalnor_programm),
    }
}

fn kalnor_programm(pfad: &str) -> bool {
    let pfad = pfad
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(pfad);
    let norm = pfad.replace('\\', "/");
    if !norm
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'.' | b'_' | b'-'))
    {
        return false;
    }
    let name = norm.rsplit('/').next().unwrap_or("");
    (name.eq_ignore_ascii_case("kalnor") || name.eq_ignore_ascii_case("kalnor.exe"))
        && (norm == name
            || norm.starts_with('/')
            || matches!(norm.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]))
}

fn legacy_start(pfad: &str) -> bool {
    let pfad = pfad.replace('\\', "/").to_ascii_lowercase();
    [
        "/kalnor/ai/hooks/session_start.py",
        "/kalnor-wissen/ai/hooks/session_start.py",
    ]
    .iter()
    .any(|ende| pfad.ends_with(ende))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt as _;

    const BINARY: &str = "C:/SYNTHETIC/kalnor.exe";

    fn fixture() -> tempfile::TempDir {
        // TEMP kann im Windows-Codex-Sandboxmodell fremde Schreib-ACEs haben.
        let t = tempfile::tempdir_in(home_dir().unwrap()).unwrap();
        let sid = win_custody::current_user_sid_string().unwrap();
        win_custody::SecurityDescriptor::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
        .unwrap()
        .apply_to_tree(t.path(), true)
        .unwrap();
        for client in [".claude", ".codex", ".gemini/config"] {
            fs::create_dir_all(t.path().join(client)).unwrap();
        }
        t
    }

    #[test]
    fn session_start_erhaelt_fremde_hooks_guards_und_einstellungen() {
        let t = fixture();
        let home = t.path();
        let claude = home.join(".claude/settings.json");
        let codex = home.join(".codex/hooks.json");
        let agy = home.join(".gemini/config/hooks.json");
        let bestehend = json!({
            "permissions":{"deny":["synthetic"]},
            "hooks":{
                "PreToolUse":[{"hooks":[{"type":"command","command":"synthetic-guard"}]}],
                "SessionStart":[{"hooks":[
                    {"type":"command","command":"python.exe","args":["C:/SYNTH/kalnor-wissen/ai/hooks/session_start.py"],"timeout":10},
                    {"type":"command","command":"fremd"}
                ]}]
            }
        });
        let anderer = json!({"type":"command","command":"/bin/kalnor hook session-start","commandWindows":"synthetic & unrelated"});
        let codex_alt = json!({"hooks":{"SessionStart":[{"hooks":[anderer.clone()]}]}});
        fs::write(&claude, bestehend.to_string()).unwrap();
        fs::write(&codex, codex_alt.to_string()).unwrap();
        fs::write(&agy, "# synthetischer Bestand").unwrap();

        registrieren(home, codex.clone(), BINARY).unwrap();
        let c = fs::read_to_string(&claude).unwrap();
        let k = fs::read_to_string(&codex).unwrap();
        let neu: Value = serde_json::from_str(&c).unwrap();
        let codex_neu: Value = serde_json::from_str(&k).unwrap();
        assert_eq!(neu["permissions"], bestehend["permissions"]);
        assert_eq!(neu["hooks"]["PreToolUse"], bestehend["hooks"]["PreToolUse"]);
        let handler = &neu["hooks"]["SessionStart"][0]["hooks"];
        assert_eq!(handler[0]["command"], BINARY);
        assert_eq!(handler[0]["args"], json!(["hook", "session-start"]));
        assert_eq!(handler[0]["timeout"], 10);
        assert_eq!(handler[1]["command"], "fremd");
        assert_eq!(codex_neu["hooks"]["SessionStart"][0]["hooks"][0], anderer);
        assert_eq!(
            codex_neu["hooks"]["SessionStart"][1]["hooks"][0]["commandWindows"],
            format!("{BINARY} hook session-start")
        );
        assert_eq!(fs::read_to_string(&agy).unwrap(), "# synthetischer Bestand");
        registrieren(home, codex.clone(), BINARY).unwrap();
        assert_eq!(fs::read_to_string(claude).unwrap(), c);
        assert_eq!(fs::read_to_string(codex).unwrap(), k);
    }

    #[test]
    fn defekte_oder_geoeffnete_konfiguration_veraendert_keinen_bestand() {
        let t = fixture();
        let home = t.path();
        let claude = home.join(".claude/settings.json");
        let codex = home.join(".codex/hooks.json");
        fs::write(&claude, r#"{"unbeteiligt":true}"#).unwrap();
        let vorher = fs::read(&claude).unwrap();
        fs::write(&codex, r#"{"hooks":{"SessionStart":"falsch"}}"#).unwrap();
        assert!(registrieren(home, codex.clone(), BINARY).is_err());
        assert_eq!(fs::read(&claude).unwrap(), vorher);

        fs::write(&codex, "{}").unwrap();
        let offen = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&codex)
            .unwrap();
        assert!(registrieren(home, codex.clone(), BINARY).is_err());
        drop(offen);
        assert_eq!(fs::read(&claude).unwrap(), vorher);
        assert_eq!(fs::read_to_string(codex).unwrap(), "{}");
    }

    #[test]
    fn parallel_ausgefuehrte_registrierung_bleibt_idempotent() {
        let t = fixture();
        let home = t.path();
        let codex = home.join(".codex/hooks.json");
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let _sperre = sync_sperre().unwrap();
                    registrieren(home, codex.clone(), BINARY).unwrap();
                });
            }
        });
        let inhalt: Value = serde_json::from_slice(&fs::read(codex).unwrap()).unwrap();
        assert_eq!(inhalt["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn pfadkontrolle_und_mehrdeutige_handler_scheitern_sicher() {
        for pfad in [
            "C:/abc & xyz/kalnor.exe",
            "C:/abc@xyz/kalnor.exe",
            "C:/abc%PATH%/kalnor.exe",
            "./kalnor.exe",
            "C:/abc/kalnor.cmd",
        ] {
            assert!(matches!(
                binary_pruefen(Path::new(pfad)),
                Err(Fehler::Bedienung(_))
            ));
        }
        let p = Client::Claude.neuer_hook(BINARY);
        let doppelt = json!({"hooks":{"SessionStart":[{"hooks":[p.clone(), p]}]}});
        assert!(
            merge_session_start(
                &mut doppelt.as_object().unwrap().clone(),
                Client::Claude,
                BINARY
            )
            .is_err()
        );
        let mut gesperrt = Map::from_iter([("disableAllHooks".to_owned(), json!(true))]);
        assert!(merge_session_start(&mut gesperrt, Client::Claude, BINARY).is_err());
    }
}
