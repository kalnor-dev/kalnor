//! Live-Abfrage der Codex-Kontingente ueber `codex app-server` (stdio, JSON-RPC).
//!
//! Der Prozess wird nur fuer eine Abfrage gestartet: `initialize`, Notification
//! `initialized`, `account/rateLimits/read`, danach beendet. Es werden
//! ausschliesslich Ratelimit-Felder uebernommen; Zugangsdaten bleiben bei codex.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ChildStdout;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::einstellungen::sonde::{Sonde, Sondenart};
use crate::hilfsprozess::warte_lesbar;

/// Frist fuer Start, Handshake und Antwort.
pub const FRIST: Duration = Duration::from_secs(10);

/// Liest die JSON-Zeilen von `codex app-server` nicht blockierend, mit Frist und Obergrenze.
struct Zeilenleser {
    kanal: ChildStdout,
    puffer: Vec<u8>,
    gesamt: usize,
    grenze: usize,
}

impl Zeilenleser {
    /// Naechste JSON-Zeile; Zeilen, die kein JSON sind, werden uebersprungen.
    fn naechste(&mut self, ende: Instant) -> Result<Value, String> {
        loop {
            // Die Grenze gilt vor jeder JSON-Verarbeitung: vollstaendige Zeilen im Puffer
            // umgehen sie nicht.
            if self.gesamt > self.grenze {
                return Err("codex app-server produced too much output".to_owned());
            }
            while let Some(pos) = self.puffer.iter().position(|byte| *byte == b'\n') {
                let zeile: Vec<u8> = self.puffer.drain(..=pos).collect();
                if let Ok(wert) = serde_json::from_slice::<Value>(&zeile) {
                    return Ok(wert);
                }
            }
            if Instant::now() >= ende {
                return Err("codex app-server returned no response".to_owned());
            }
            // Hoechstens das Restbudget plus ein Pruefbyte lesen.
            let rest = (self.grenze + 1).saturating_sub(self.gesamt).min(16384);
            let mut stueck = vec![0u8; rest];
            match self.kanal.read(&mut stueck) {
                Ok(0) => return Err("codex app-server returned no response".to_owned()),
                Ok(n) => {
                    self.gesamt += n;
                    self.puffer.extend_from_slice(&stueck[..n]);
                }
                Err(f) if f.kind() == std::io::ErrorKind::WouldBlock => {
                    warte_lesbar(&[self.kanal.as_fd()], ende);
                }
                Err(f) if f.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err("codex app-server returned no response".to_owned()),
            }
        }
    }
}

/// Fragt `account/rateLimits/read` ab und normalisiert die Antwort.
///
/// `codex app-server` laeuft als Sonde `CodexAppServer` im Profil `authenticated`
/// (`einstellungen::sonde`): bwrap-Huelle mit Netz, Home als tmpfs und nur `auth.json`,
/// Umgebung nach der Erlaubtliste des Codex-Laufs, eine Frist fuer alles.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn der App-Server nicht gestartet, angesprochen
/// oder innerhalb der Frist gültig beantwortet werden kann.
pub fn abfragen(programm: &Path, frist: Duration) -> Result<Value, String> {
    abfragen_mit(programm, frist, &crate::hilfsprozess::umgebung_codex())
}

fn abfragen_mit(
    programm: &Path,
    frist: Duration,
    host: &std::collections::BTreeMap<String, String>,
) -> Result<Value, String> {
    let mut sonde = Sonde::starten_mit(Sondenart::CodexAppServer, programm, Some(frist), host)
        .map_err(|f| format!("Cannot start codex app-server ({})", f.code()))?;
    let ende = sonde.ende();
    let mut stdin = sonde
        .stdin_nehmen()
        .ok_or("codex app-server missing stdin")?;
    let stdout = sonde
        .stdout_nehmen()
        .ok_or("codex app-server missing stdout")?;
    let mut zeilen = Zeilenleser {
        kanal: stdout,
        puffer: Vec::new(),
        gesamt: 0,
        grenze: sonde.grenze(),
    };
    let mut senden = |wert: Value| -> Result<(), String> {
        writeln!(stdin, "{wert}")
            .and_then(|()| stdin.flush())
            .map_err(|_| "codex app-server stdin is not writable".to_owned())
    };
    let mut antwort = |id: u64| -> Result<Value, String> {
        loop {
            let nachricht = zeilen.naechste(ende)?;
            if nachricht.get("id").and_then(Value::as_u64) == Some(id)
                && nachricht.get("method").is_none()
            {
                if nachricht.get("error").is_some() {
                    return Err("codex app-server reported an error".to_owned());
                }
                return nachricht
                    .get("result")
                    .cloned()
                    .ok_or_else(|| "codex app-server returned no result".to_owned());
            }
        }
    };
    senden(json!({"id": 1, "method": "initialize", "params": {
        "clientInfo": {"name": "kalnor", "title": null, "version": env!("CARGO_PKG_VERSION")}
    }}))?;
    antwort(1)?;
    senden(json!({"method": "initialized"}))?;
    senden(json!({"id": 2, "method": "account/rateLimits/read"}))?;
    let ergebnis = antwort(2)?;
    sonde.beenden();
    normalisieren(&ergebnis)
        .ok_or_else(|| "codex app-server response missing rateLimits".to_owned())
}

fn fenster(wert: Option<&Value>) -> Option<Value> {
    let wert = wert?.as_object()?;
    let mut felder = Map::new();
    if let Some(prozent) = wert.get("usedPercent").and_then(Value::as_f64)
        && prozent.is_finite()
        && (0.0..=100.0).contains(&prozent)
    {
        felder.insert(
            "used_per_mille".to_owned(),
            json!((prozent * 10.0).round() as u64),
        );
    }
    if let Some(minuten) = wert.get("windowDurationMins").and_then(Value::as_u64) {
        felder.insert("window_minutes".to_owned(), json!(minuten));
    }
    if let Some(reset) = wert.get("resetsAt").and_then(Value::as_u64) {
        felder.insert("resets_at".to_owned(), json!(reset));
    }
    (!felder.is_empty()).then_some(Value::Object(felder))
}

fn credits(wert: Option<&Value>) -> Option<Value> {
    let wert = wert?.as_object()?;
    Some(json!({
        "has_credits": wert.get("hasCredits").and_then(Value::as_bool),
        "unlimited": wert.get("unlimited").and_then(Value::as_bool),
        "balance": wert.get("balance").and_then(Value::as_str),
    }))
}

fn topf(id: Option<&str>, wert: &Value) -> Value {
    let mut topf = Map::new();
    let id = wert.get("limitId").and_then(Value::as_str).or(id);
    topf.insert("id".to_owned(), json!(id));
    topf.insert(
        "name".to_owned(),
        json!(wert.get("limitName").and_then(Value::as_str)),
    );
    if let Some(slug) = wert.get("normalModelSlug").and_then(Value::as_str) {
        topf.insert("model".to_owned(), json!(slug));
    }
    for (quelle, ziel) in [("primary", "primary"), ("secondary", "secondary")] {
        if let Some(f) = fenster(wert.get(quelle)) {
            topf.insert(ziel.to_owned(), f);
        }
    }
    if let Some(c) = credits(wert.get("credits")) {
        topf.insert("credits".to_owned(), c);
    }
    if let Some(plan) = wert.get("planType").and_then(Value::as_str) {
        topf.insert("plan_type".to_owned(), json!(plan));
    }
    if let Some(art) = wert.get("rateLimitReachedType").and_then(Value::as_str) {
        topf.insert("reached_type".to_owned(), json!(art));
    }
    Value::Object(topf)
}

/// Uebernimmt nur Ratelimit-Felder aus `GetAccountRateLimitsResponse`.
pub fn normalisieren(antwort: &Value) -> Option<Value> {
    let haupt = antwort.get("rateLimits").filter(|wert| wert.is_object())?;
    let mut werte = topf(None, haupt).as_object().cloned().unwrap_or_default();
    let mut toepfe = Vec::new();
    if let Some(karte) = antwort
        .get("rateLimitsByLimitId")
        .and_then(Value::as_object)
    {
        for (id, wert) in karte {
            toepfe.push(topf(Some(id), wert));
        }
    }
    if toepfe.is_empty() {
        toepfe.push(topf(None, haupt));
    }
    werte.insert("buckets".to_owned(), Value::Array(toepfe));
    if let Some(erlaubt) = antwort.get("ordinaryUsageAllowed").and_then(Value::as_bool) {
        werte.insert("ordinary_usage_allowed".to_owned(), json!(erlaubt));
    }
    if let Some(anzahl) = antwort
        .pointer("/rateLimitResetCredits/availableCount")
        .and_then(Value::as_u64)
    {
        werte.insert("reset_credits_available".to_owned(), json!(anzahl));
    }
    Some(Value::Object(werte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hilfsprozess::testhilfen::{prozesse_mit, serie, warte_bis_tot_cmdline};

    /// Host-Umgebung mit einem leeren Home im Temp-Ordner (nie das echte Home des Entwicklers).
    fn host(ordner: &std::path::Path) -> std::collections::BTreeMap<String, String> {
        let heim = ordner.join("heim");
        std::fs::create_dir_all(&heim).unwrap();
        std::collections::BTreeMap::from([("HOME".to_owned(), heim.display().to_string())])
    }

    #[test]
    fn fake_app_server_liefert_mehrere_toepfe() {
        let _serie = serie();
        use std::os::unix::fs::PermissionsExt;
        let verzeichnis =
            std::env::temp_dir().join(format!("kalnor-fakecodex-{}", std::process::id()));
        std::fs::create_dir_all(&verzeichnis).unwrap();
        let skript = verzeichnis.join("codex");
        let antwort = r#"{"id":2,"result":{"ordinaryUsageAllowed":true,"rateLimitResetCredits":{"availableCount":2},"rateLimits":{"limitId":"codex","limitName":null,"planType":"plus","credits":{"hasCredits":false,"unlimited":false,"balance":"0"},"primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":1900000000},"secondary":{"usedPercent":40,"windowDurationMins":10080,"resetsAt":1900100000}},"rateLimitsByLimitId":{"codex":{"limitId":"codex","primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":1900000000}},"codex_spark":{"limitId":"codex_spark","limitName":"Spark","primary":{"usedPercent":3,"windowDurationMins":300,"resetsAt":1900000500}}}}}"#;
        std::fs::write(
            &skript,
            format!(
                "#!/bin/sh\n[ \"$1\" = app-server ] || exit 3\nwhile read zeile; do\n  case \"$zeile\" in\n    *'\"initialize\"'*) echo '{{\"id\":1,\"result\":{{}}}}' ;;\n    *'account/rateLimits/read'*) echo '{antwort}' ;;\n  esac\ndone\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&skript, std::fs::Permissions::from_mode(0o755)).unwrap();
        let werte = abfragen_mit(&skript, Duration::from_secs(5), &host(&verzeichnis)).unwrap();
        assert_eq!(werte["plan_type"], "plus");
        assert_eq!(werte["primary"]["used_per_mille"], 120);
        assert_eq!(werte["secondary"]["window_minutes"], 10080);
        assert_eq!(werte["credits"]["balance"], "0");
        assert_eq!(werte["buckets"].as_array().unwrap().len(), 2);
        assert_eq!(werte["buckets"][1]["name"], "Spark");
        assert_eq!(werte["reset_credits_available"], 2);
        // Haengender Prozess: Frist greift.
        std::fs::write(&skript, "#!/bin/sh\nsleep 30\n").unwrap();
        let start = Instant::now();
        assert!(abfragen_mit(&skript, Duration::from_millis(500), &host(&verzeichnis)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&verzeichnis);
    }

    /// Schreibt ein ausfuehrbares Fake-Skript `codex`.
    fn skript(verzeichnis: &std::path::Path, text: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let pfad = verzeichnis.join("codex");
        std::fs::write(&pfad, text).unwrap();
        std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(0o755)).unwrap();
        pfad
    }

    /// Antwortet auf `initialize` und `account/rateLimits/read` wie `codex app-server`.
    const PROTOKOLL: &str = "while read zeile; do\n  case \"$zeile\" in\n    *'\"initialize\"'*) echo '{\"id\":1,\"result\":{}}' ;;\n    *'account/rateLimits/read'*) echo '{\"id\":2,\"result\":{\"rateLimits\":{\"limitId\":\"codex\",\"primary\":{\"usedPercent\":5,\"windowDurationMins\":300,\"resetsAt\":1900000000}}}}' ;;\n  esac\ndone\n";

    /// Fake-Server, dessen `planType` den Wert der Shell-Variable `$plan` traegt; `$plan` wird
    /// vor der Antwort aus `plan_befehl` berechnet.
    fn protokoll_mit_plan(plan_befehl: &str) -> String {
        format!(
            r#"while read zeile; do
  case "$zeile" in
    *'"initialize"'*) echo '{{"id":1,"result":{{}}}}' ;;
    *'account/rateLimits/read'*)
      plan=$({plan_befehl})
      printf '{{"id":2,"result":{{"rateLimits":{{"limitId":"codex","planType":"%s","primary":{{"usedPercent":5,"windowDurationMins":300,"resetsAt":1900000000}}}}}}}}\n' "$plan" ;;
  esac
done
"#
        )
    }

    /// Das Fremdprogramm bekommt nur die Erlaubtliste des Codex-Laufs, sein Verzeichnis ist das
    /// leere Arbeitsverzeichnis der Huelle und es sieht weder Home-Inhalt noch Kalnor-Ordner.
    #[test]
    fn app_server_laeuft_mit_minimaler_umgebung_und_neutralem_verzeichnis() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let host = host(t.path());
        std::fs::write(t.path().join("heim/marker"), "x").unwrap();
        let text = format!(
            "#!/bin/sh\n[ \"$1\" = app-server ] || exit 3\n{}",
            protokoll_mit_plan(
                r#"printf '%s' "$(env | cut -d= -f1 | tr '\n' ,)PWD=$(pwd),HOME=$(ls -A "$HOME" | wc -l)""#
            )
        );
        let werte = abfragen_mit(&skript(t.path(), &text), Duration::from_secs(5), &host).unwrap();
        let plan = werte["plan_type"].as_str().unwrap();
        let erlaubt = kalnor_runner::codex_env_erlaubt();
        // Zusaetzlich setzt `sh` selbst diese Variablen; die Marke kennzeichnet den Hilfsprozess.
        let von_sh = ["PWD", "OLDPWD", "SHLVL", "_", "plan"];
        for name in plan
            .split(',')
            .filter(|n| !n.contains('=') && !n.is_empty())
        {
            assert!(
                erlaubt.contains(name) || von_sh.contains(&name),
                "Variable {name} erreicht das Fremdprogramm: {plan}"
            );
        }
        assert!(plan.contains("PWD=/tmp/kalnor-sonde"), "{plan}");
        assert!(plan.contains("HOME=0"), "{plan}");
    }

    /// Ein relatives `KALNOR_CODEX_BIN` mit Verzeichnisanteil wird gegen das Arbeitsverzeichnis
    /// des Aufrufers aufgeloest, nicht gegen das neutrale `/` des Hilfsprozesses.
    #[test]
    fn relatives_programm_wird_gefunden() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let text = format!("#!/bin/sh\n[ \"$1\" = app-server ] || exit 3\n{PROTOKOLL}");
        let absolut = skript(t.path(), &text);
        let tiefe = std::env::current_dir().unwrap().components().count() - 1;
        let relativ =
            std::path::PathBuf::from("../".repeat(tiefe)).join(absolut.strip_prefix("/").unwrap());
        assert!(relativ.is_relative());
        let werte = abfragen_mit(&relativ, Duration::from_secs(5), &host(t.path())).unwrap();
        assert_eq!(werte["primary"]["used_per_mille"], 50);
    }

    /// Haengt das Programm und hat es einen Nachkommen gestartet, beendet die Frist beide.
    #[test]
    fn frist_beendet_auch_nachkommen_des_app_servers() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let text = "#!/bin/sh\nsleep 4244.31 &\nsleep 4244.32\n";
        let start = Instant::now();
        assert!(
            abfragen_mit(
                &skript(t.path(), text),
                Duration::from_millis(1500),
                &host(t.path())
            )
            .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(warte_bis_tot_cmdline("sleep 4244.3"), "Nachkomme lebt noch");
        assert_eq!(prozesse_mit("sleep 4244.3"), 0);
    }

    /// Auch bei erfolgreicher Antwort bleibt kein Nachkomme zurueck.
    #[test]
    fn erfolgreiche_abfrage_hinterlaesst_keine_nachkommen() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let text = format!("#!/bin/sh\nsleep 4245.41 &\n{PROTOKOLL}");
        assert!(
            abfragen_mit(
                &skript(t.path(), &text),
                Duration::from_secs(5),
                &host(t.path())
            )
            .is_ok()
        );
        assert!(
            warte_bis_tot_cmdline("sleep 4245.41"),
            "Nachkomme lebt noch"
        );
    }

    /// Zu viel Ausgabe ohne Zeilenende wird abgewiesen, der Speicher bleibt begrenzt.
    #[test]
    fn ausgabegrenze_weist_endlose_zeile_ab() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let text = "#!/bin/sh\nwhile :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; done\n";
        let start = Instant::now();
        let fehler = abfragen_mit(
            &skript(t.path(), text),
            Duration::from_secs(8),
            &host(t.path()),
        )
        .unwrap_err();
        assert!(fehler.contains("too much output"), "{fehler}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Viele vollstaendige JSON-Zeilen (ohne Antwort) umgehen die Ausgabegrenze nicht.
    #[test]
    fn ausgabegrenze_gilt_auch_fuer_vollstaendige_zeilen() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let text = "#!/bin/sh\nwhile :; do echo '{\"method\":\"x\",\"params\":{}}'; done\n";
        let start = Instant::now();
        let fehler = abfragen_mit(
            &skript(t.path(), text),
            Duration::from_secs(8),
            &host(t.path()),
        )
        .unwrap_err();
        assert!(fehler.contains("too much output"), "{fehler}");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
    }

    /// Ein Programm in einem fuer alle schreibbaren Ordner startet nicht (`probe_refused`).
    #[test]
    fn schreibbarer_ordner_startet_nicht() {
        use std::os::unix::fs::PermissionsExt;
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let offen = t.path().join("offen");
        std::fs::create_dir(&offen).unwrap();
        std::fs::set_permissions(&offen, std::fs::Permissions::from_mode(0o777)).unwrap();
        let fehler = abfragen_mit(
            &skript(&offen, &format!("#!/bin/sh\n{PROTOKOLL}")),
            Duration::from_secs(5),
            &host(t.path()),
        )
        .unwrap_err();
        assert!(fehler.contains("probe_refused"), "{fehler}");
    }
}
