//! MCP-Broker fuer claude und codex: Konfiguration des einzigen MCP-Servers
//! `kalnor` (ein reiner Proxy zum Socket des Brokers), Namensabbildung und der
//! Kanal, ueber den der Broker Freigaben an den Lauf-Kern meldet.
//!
//! Die Logik (Werkzeugsatz, Server-Start, Schwaerzen, Trifecta, Freigabezustand)
//! liegt im Prozess von `kalnor run`, der claude bzw. codex beaufsichtigt und
//! ausserhalb jeder Modell-Sandbox laeuft. claude und codex starten nur
//! `kalnor mcp-proxy --socket <pfad>`: ein Byte-Relay ohne Konfiguration,
//! Auswahl oder Geheimnisse. Der Broker ist Teil des Laufs und schreibt
//! `approval_requested`/`approval_decided` ueber einen In-Prozess-Kanal; es
//! gibt keine Datei, die das Modell faelschen koennte. `tool_call` und
//! `tool_result` meldet weiterhin nur der Strom von claude bzw. codex.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use kalnor_protocol::ereignis::{
    FreigabeAngefragt, FreigabeEntschieden, WerkzeugAufruf, WerkzeugErgebnis,
};
use serde_json::{Value, json};

/// Name des einzigen MCP-Servers, den claude und codex in einem Lauf bekommen.
pub const GATEWAY_SERVER: &str = "kalnor";

/// Praefix der Werkzeuge des Brokers beim Modell.
pub const GATEWAY_PRAEFIX: &str = "mcp__kalnor__";

/// Frist je Werkzeugaufruf fuer codex (`tool_timeout_sec`): Freigabefrist
/// (10 Minuten) plus Aufruffrist des Servers plus Reserve.
pub const CODEX_AUFRUF_FRIST_SEKUNDEN: u64 = 720;

/// Startfrist des Proxys fuer codex (`startup_timeout_sec`).
pub const CODEX_START_FRIST_SEKUNDEN: u64 = 60;

/// Zugriffsstufe fuer Antigravity (`agy`): entspricht den vier Stufen
/// `none`, `read`, `write`, `exec` in `kalnor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyStufe {
    /// Keine Werkzeuge.
    Kein,
    /// Nur lesende Werkzeuge.
    Lesen,
    /// Lesen und Schreiben in der Arbeitskopie.
    Schreiben,
    /// Zusaetzlich Befehle in der Sandbox.
    Ausfuehren,
}

impl AgyStufe {
    /// Textdarstellung (`none`, `read`, `write`, `exec`).
    #[must_use]
    pub fn als_text(self) -> &'static str {
        match self {
            AgyStufe::Kein => "none",
            AgyStufe::Lesen => "read",
            AgyStufe::Schreiben => "write",
            AgyStufe::Ausfuehren => "exec",
        }
    }

    /// Parst `none`, `read`, `write` oder `exec`.
    #[must_use]
    pub fn parsen(text: &str) -> Option<AgyStufe> {
        match text {
            "none" => Some(AgyStufe::Kein),
            "read" => Some(AgyStufe::Lesen),
            "write" => Some(AgyStufe::Schreiben),
            "exec" => Some(AgyStufe::Ausfuehren),
            _ => None,
        }
    }
}

/// Lesende Werkzeuge von `agy`.
pub const AGY_LESEN_WERKZEUGE: [&str; 7] = [
    "view_file",
    "list_dir",
    "find_by_name",
    "grep_search",
    "read_file",
    "update_steps",
    "exit_plan_mode",
];

/// Schreibende Werkzeuge von `agy`.
pub const AGY_SCHREIBEN_WERKZEUGE: [&str; 7] = [
    "write_to_file",
    "write_file",
    "edit_file",
    "replace_file_content",
    "multi_replace_file_content",
    "sed_file",
    "notebook_edit",
];

/// Befehlsausfuehrende Werkzeuge von `agy`.
pub const AGY_AUSFUEHREN_WERKZEUGE: [&str; 4] = [
    "run_command",
    "send_command_input",
    "command_status",
    "notebook_execution",
];

/// MCP-Werkzeuge von `agy` (nur mit Gateway erlaubt).
pub const AGY_MCP_WERKZEUGE: [&str; 3] = ["call_mcp_tool", "list_resources", "read_resource"];

/// Immer gesperrte Werkzeuge von `agy` (Browser, Netzsuche, Subagenten, Marktplatz, Zeitplan).
pub const AGY_GESPERRTE_WERKZEUGE: [&str; 25] = [
    "browser_click_element",
    "browser_drag_pixel_to_pixel",
    "browser_get_dom",
    "browser_get_network_request",
    "browser_input",
    "browser_list_network_requests",
    "browser_mouse_down",
    "browser_mouse_up",
    "browser_move_mouse",
    "browser_press_key",
    "browser_refresh_page",
    "browser_resize_window",
    "browser_scroll",
    "browser_scroll_dom",
    "browser_select_option",
    "browser_subagent",
    "capture_browser_console_logs",
    "capture_browser_screenshot",
    "click_browser_pixel",
    "define_subagent",
    "delete_knowledge",
    "execute_browser_javascript",
    "generate_image",
    "invoke_subagent",
    "list_browser_pages",
];

/// Weitere immer gesperrte Werkzeuge von `agy` (Subagenten, Web, Marktplatz, Zeitplan).
pub const AGY_GESPERRTE_WERKZEUGE_ERWEITERT: [&str; 11] = [
    "list_plugin_accounts",
    "manage_inbox",
    "manage_subagents",
    "manage_task",
    "open_browser_url",
    "read_browser_page",
    "read_url_content",
    "run_workflow",
    "schedule",
    "search_marketplace",
    "search_web",
];

/// Leere `mcp_config.json` fuer `agy` (kein MCP-Server aktiv).
#[must_use]
pub fn agy_mcp_config_leer() -> String {
    json!({"mcpServers": {}}).to_string()
}

/// Deterministische `--settings`-JSON-Konfiguration fuer `agy` je Zugriffsstufe.
#[must_use]
pub fn agy_settings_json(
    stufe: AgyStufe,
    mit_gateway: bool,
    enable_terminal_sandbox: bool,
) -> String {
    let mut allow: Vec<&'static str> = Vec::new();
    let mut deny: Vec<&'static str> = Vec::new();

    match stufe {
        AgyStufe::Kein => {
            deny.extend(AGY_LESEN_WERKZEUGE);
            deny.extend(AGY_SCHREIBEN_WERKZEUGE);
            deny.extend(AGY_AUSFUEHREN_WERKZEUGE);
        }
        AgyStufe::Lesen => {
            allow.extend(AGY_LESEN_WERKZEUGE);
            deny.extend(AGY_SCHREIBEN_WERKZEUGE);
            deny.extend(AGY_AUSFUEHREN_WERKZEUGE);
        }
        AgyStufe::Schreiben => {
            allow.extend(AGY_LESEN_WERKZEUGE);
            allow.extend(AGY_SCHREIBEN_WERKZEUGE);
            deny.extend(AGY_AUSFUEHREN_WERKZEUGE);
        }
        AgyStufe::Ausfuehren => {
            allow.extend(AGY_LESEN_WERKZEUGE);
            allow.extend(AGY_SCHREIBEN_WERKZEUGE);
            allow.extend(AGY_AUSFUEHREN_WERKZEUGE);
        }
    }

    if mit_gateway {
        allow.extend(AGY_MCP_WERKZEUGE);
    } else {
        deny.extend(AGY_MCP_WERKZEUGE);
    }

    deny.extend(AGY_GESPERRTE_WERKZEUGE);
    deny.extend(AGY_GESPERRTE_WERKZEUGE_ERWEITERT);

    json!({
        "enableTerminalSandbox": enable_terminal_sandbox,
        "permissions": {
            "allow": allow,
            "deny": deny,
        }
    })
    .to_string()
}

/// Was ein Lauf an claude bzw. codex weitergibt: nur den Weg zum Broker. Die
/// Auswahl (`mcp`, `mcp_write`, `allow_risk`, `skills`) steht hier nur fuer
/// `run_started`; der Proxy bekommt sie nie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEintrag {
    /// Absoluter Pfad des laufenden kalnor-Binaries.
    pub programm: PathBuf,
    /// Socket des Brokers (in einem lauf-eigenen Ordner, 0700).
    pub socket: PathBuf,
    /// Namen der freigegebenen Lese-MCP-Server.
    pub mcp: Vec<String>,
    /// Namen der freigegebenen Schreib-MCP-Server.
    pub mcp_write: Vec<String>,
    /// Erlaubt risikobehaftete MCP-Werkzeuge nach Freigabe.
    pub allow_risk: bool,
    /// `all`, `none` oder eine Liste (kommagetrennt); `None` heisst keine Skills.
    pub skills: Option<String>,
}

impl GatewayEintrag {
    /// Argumente fuer `kalnor`: `mcp-proxy --socket <pfad>`.
    #[must_use]
    pub fn argumente(&self) -> Vec<String> {
        vec![
            "mcp-proxy".to_owned(),
            "--socket".to_owned(),
            self.socket.to_string_lossy().into_owned(),
        ]
    }

    /// Skill-Auswahl fuer `run_started`: `"all"`, `"none"` oder eine Liste.
    #[must_use]
    pub fn skills_wert(&self) -> Value {
        match self.skills.as_deref().map(str::trim) {
            None | Some("" | "none") => json!("none"),
            Some("all") => json!("all"),
            Some(liste) => {
                let namen: Vec<&str> = liste
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .collect();
                if namen.is_empty() {
                    json!("none")
                } else {
                    json!(namen)
                }
            }
        }
    }

    /// `--mcp-config` fuer claude: genau ein Server `kalnor`, ohne Umgebung.
    #[must_use]
    pub fn mcp_config_claude(&self) -> String {
        json!({"mcpServers": {GATEWAY_SERVER: {
            "type": "stdio",
            "command": self.programm,
            "args": self.argumente(),
        }}})
        .to_string()
    }

    /// `-c`-Werte fuer codex: genau ein Server `kalnor` (TOML-Werte), ohne `env`.
    #[must_use]
    pub fn codex_overrides(&self) -> Vec<String> {
        let toml = |t: &str| Value::String(t.to_owned()).to_string();
        let args: Vec<String> = self.argumente().iter().map(|a| toml(a)).collect();
        let mut werte = vec![
            format!(
                "mcp_servers.{GATEWAY_SERVER}.command={}",
                toml(&self.programm.to_string_lossy())
            ),
            format!("mcp_servers.{GATEWAY_SERVER}.args=[{}]", args.join(",")),
            format!("mcp_servers.{GATEWAY_SERVER}.tool_timeout_sec={CODEX_AUFRUF_FRIST_SEKUNDEN}"),
            format!(
                "mcp_servers.{GATEWAY_SERVER}.startup_timeout_sec={CODEX_START_FRIST_SEKUNDEN}"
            ),
        ];
        if !self.mcp_write.is_empty() {
            // Codex fragt bei Werkzeugen ohne `readOnlyHint` selbst nach (und lehnt in
            // `exec` ab, Richtlinie never). Die Freigabe je Aufruf liegt beim Broker.
            werte.push(format!(
                "mcp_servers.{GATEWAY_SERVER}.default_tools_approval_mode=\"approve\""
            ));
        }
        werte
    }

    /// `$HOME/.gemini/config/mcp_config.json` fuer `agy`: genau ein Server `kalnor`, ohne `env`.
    #[must_use]
    pub fn mcp_config_agy(&self) -> String {
        json!({"mcpServers": {GATEWAY_SERVER: {
            "command": self.programm,
            "args": self.argumente(),
            "disabled": false,
        }}})
        .to_string()
    }

    /// `--settings`-JSON fuer `agy` mit aktiviertem Gateway.
    #[must_use]
    pub fn agy_settings(&self, stufe: AgyStufe, enable_terminal_sandbox: bool) -> String {
        agy_settings_json(stufe, true, enable_terminal_sandbox)
    }
}

/// Ein Ereignis des Brokers fuer das Ledger: Aufruf und Ergebnis eines Werkzeugs
/// (geschwaerzt) sowie Freigabe-Anfrage und -Entscheidung.
#[derive(Debug, Clone, PartialEq)]
pub enum SeitenEreignis {
    /// Ein Werkzeugaufruf des Brokers wurde registriert.
    Aufruf(WerkzeugAufruf),
    /// Das Ergebnis eines Werkzeugaufrufs liegt vor.
    Ergebnis(WerkzeugErgebnis),
    /// Eine Freigabe fuer einen Werkzeugaufruf wurde angefragt.
    Angefragt(FreigabeAngefragt),
    /// Ueber eine Freigabeanfrage wurde entschieden.
    Entschieden(FreigabeEntschieden),
}

/// Ein Ereignis samt Rueckkanal: der Lauf-Kern quittiert, sobald die
/// Ledger-Transaktion erfolgreich war (`Ok`) oder scheiterte (`Err`). Der Broker
/// fuehrt erst danach aus und lehnt bei einem Fehler ab.
#[derive(Debug)]
pub struct SeitenAnfrage {
    /// Zu persistierendes Broker-Ereignis.
    pub ereignis: SeitenEreignis,
    /// Rueckkanal fuer die Ledger-Quittung an den Broker.
    pub quittung: Sender<Result<(), String>>,
}

/// Empfangsseite des Kanals Broker -> Lauf-Kern.
pub type FreigabeEmpfaenger = Arc<Mutex<Receiver<SeitenAnfrage>>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn eintrag() -> GatewayEintrag {
        GatewayEintrag {
            programm: PathBuf::from("/usr/bin/kalnor"),
            socket: PathBuf::from("/run/user/1000/kalnor/run_1/broker.sock"),
            mcp: vec!["gridcraft".to_owned()],
            mcp_write: vec![],
            allow_risk: false,
            skills: None,
        }
    }

    #[test]
    fn claude_config_ist_nur_der_proxy_ohne_auswahl_und_umgebung() {
        let w: Value = serde_json::from_str(&eintrag().mcp_config_claude()).unwrap();
        let server = w["mcpServers"].as_object().unwrap();
        assert_eq!(server.len(), 1);
        let a = &server["kalnor"];
        assert_eq!(a["command"], "/usr/bin/kalnor");
        assert_eq!(
            a["args"],
            json!([
                "mcp-proxy",
                "--socket",
                "/run/user/1000/kalnor/run_1/broker.sock"
            ])
        );
        assert!(a.get("env").is_none());
        // Keine Auswahl, keine Lauf-ID: nichts, was ein Modell zu mehr Rechten nutzen koennte.
        let text = w.to_string();
        assert!(!text.contains("gridcraft") && !text.contains("--mcp"));
    }

    #[test]
    fn codex_overrides_sind_gueltiges_toml_ohne_env() {
        let o = eintrag().codex_overrides();
        assert_eq!(o[0], "mcp_servers.kalnor.command=\"/usr/bin/kalnor\"");
        assert_eq!(
            o[1],
            "mcp_servers.kalnor.args=[\"mcp-proxy\",\"--socket\",\"/run/user/1000/kalnor/run_1/broker.sock\"]"
        );
        assert!(o[2].ends_with("tool_timeout_sec=720"));
        assert!(
            !o.iter()
                .any(|w| w.contains(".env") || w.contains("approval_mode"))
        );
        let mut e = eintrag();
        e.mcp_write = vec!["gridcraft".to_owned()];
        assert!(
            e.codex_overrides()
                .contains(&"mcp_servers.kalnor.default_tools_approval_mode=\"approve\"".to_owned())
        );
    }

    #[test]
    fn skills_wert() {
        let mut e = eintrag();
        assert_eq!(e.skills_wert(), json!("none"));
        e.skills = Some("a, b".to_owned());
        assert_eq!(e.skills_wert(), json!(["a", "b"]));
        e.skills = Some("all".to_owned());
        assert_eq!(e.skills_wert(), json!("all"));
    }

    #[test]
    fn agy_mcp_config_enthaelt_nur_proxy_ohne_env_und_auswahl() {
        let w: Value = serde_json::from_str(&eintrag().mcp_config_agy()).unwrap();
        let server = w["mcpServers"].as_object().unwrap();
        assert_eq!(server.len(), 1);
        let a = &server["kalnor"];
        assert_eq!(a["command"], "/usr/bin/kalnor");
        assert_eq!(
            a["args"],
            json!([
                "mcp-proxy",
                "--socket",
                "/run/user/1000/kalnor/run_1/broker.sock"
            ])
        );
        assert_eq!(a["disabled"], false);
        assert!(a.get("env").is_none());
        let text = w.to_string();
        assert!(!text.contains("gridcraft") && !text.contains("--mcp"));

        let leer: Value = serde_json::from_str(&agy_mcp_config_leer()).unwrap();
        assert!(leer["mcpServers"].as_object().unwrap().is_empty());
    }

    #[test]
    fn agy_settings_trennt_stufen_und_sandbox_deterministisch() {
        let kein: Value =
            serde_json::from_str(&agy_settings_json(AgyStufe::Kein, false, true)).unwrap();
        assert_eq!(kein["enableTerminalSandbox"], true);
        assert!(kein["permissions"]["allow"].as_array().unwrap().is_empty());
        let kein_deny: Vec<&str> = kein["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(kein_deny.contains(&"view_file"));
        assert!(kein_deny.contains(&"write_to_file"));
        assert!(kein_deny.contains(&"run_command"));
        assert!(kein_deny.contains(&"call_mcp_tool"));

        let lesen: Value =
            serde_json::from_str(&eintrag().agy_settings(AgyStufe::Lesen, true)).unwrap();
        let lesen_allow: Vec<&str> = lesen["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(lesen_allow.contains(&"view_file"));
        assert!(lesen_allow.contains(&"call_mcp_tool"));
        assert!(!lesen_allow.contains(&"write_to_file"));
        assert!(!lesen_allow.contains(&"run_command"));

        let schreiben: Value =
            serde_json::from_str(&agy_settings_json(AgyStufe::Schreiben, false, true)).unwrap();
        let schr_allow: Vec<&str> = schreiben["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(schr_allow.contains(&"write_to_file"));
        assert!(!schr_allow.contains(&"run_command"));
        assert!(!schr_allow.contains(&"call_mcp_tool"));

        let exec: Value =
            serde_json::from_str(&agy_settings_json(AgyStufe::Ausfuehren, true, true)).unwrap();
        let exec_allow: Vec<&str> = exec["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(exec_allow.contains(&"run_command"));
        assert!(exec_allow.contains(&"write_to_file"));
        assert!(exec_allow.contains(&"call_mcp_tool"));
        assert!(!exec_allow.contains(&"search_web"));
    }
}
