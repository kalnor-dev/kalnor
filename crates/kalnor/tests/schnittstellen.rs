//! Strukturvertrag fuer maschinenlesbare Schnittstellen.
#[cfg(target_os = "linux")]
mod gemeinsam;

use clap::CommandFactory;
use kalnor::cli::Cli;

#[test]
fn cli_namen_sind_englisch_und_ascii_ohne_aliase() {
    fn pruefen(command: &clap::Command) {
        const VERBOTEN: &[&str] = &[
            "aenderung",
            "uebernehm",
            "verwerf",
            "pruef",
            "folge",
            "vorschau",
            "anmeld",
            "katalog",
            "selbst",
            "lauf",
            "sitzung",
            "arbeitskopie",
            "verzeichnis",
            "kosten",
            "bericht",
            "ordner",
            "datei",
            "zugriff",
            "klasse",
            "modell",
            "erlaubt",
            "runden",
            "stand",
            "konflikt",
            "ohne-live",
            "abgleich",
            "warten",
            "grund",
            "protokoll",
            "lese-sandbox",
        ];
        let pruefe_name = |name: &str| {
            assert!(name.is_ascii(), "Nicht-ASCII: {name}");
            let ohne_english_standard = name.replace("standard", "");
            assert!(
                !VERBOTEN
                    .iter()
                    .any(|wort| ohne_english_standard.contains(wort)),
                "Deutscher Schnittstellenname: {name}"
            );
        };
        pruefe_name(command.get_name());
        let cmd_aliases: Vec<&str> = command.get_all_aliases().collect();
        assert!(
            cmd_aliases.is_empty()
                || (command.get_name() == "knowledge" && cmd_aliases == ["wissen"]),
            "Unerwarteter Befehls-Alias bei {}: {cmd_aliases:?}",
            command.get_name()
        );
        for arg in command.get_arguments() {
            if let Some(long) = arg.get_long() {
                pruefe_name(long);
            }
            let aliases = arg.get_all_aliases();
            assert!(
                aliases.is_none()
                    || (arg.get_id() == "reasoning"
                        && aliases.as_deref() == Some(["effort"].as_slice())),
                "Unerwarteter CLI-Alias bei {}: {aliases:?}",
                arg.get_id()
            );
            if let Some(short) = arg.get_short() {
                assert!(short.is_ascii());
            }
            if let Some(werte) = arg.get_value_parser().possible_values() {
                for wert in werte {
                    pruefe_name(wert.get_name());
                }
            }
        }
        for child in command.get_subcommands() {
            pruefen(child);
        }
    }
    pruefen(&Cli::command());
}

#[test]
#[cfg(target_os = "linux")]
fn web_hat_serve_als_standard_und_login_als_unterbefehl() {
    use clap::Parser;
    use kalnor::cli::{Befehl, WebBefehl};
    assert!(
        matches!(Cli::try_parse_from(["kalnor", "web"]).unwrap().befehl,
        Befehl::Web(args) if args.befehl.is_none())
    );
    assert!(
        matches!(Cli::try_parse_from(["kalnor", "web", "serve", "--preview-port", "0"]).unwrap().befehl,
        Befehl::Web(args) if matches!(args.befehl, Some(WebBefehl::Serve)) && args.vorschau_port == Some(0))
    );
    assert!(
        matches!(Cli::try_parse_from(["kalnor", "web", "login"]).unwrap().befehl,
        Befehl::Web(args) if matches!(args.befehl, Some(WebBefehl::Login)))
    );
}

#[test]
fn alte_befehle_optionen_und_werte_werden_abgelehnt() {
    use clap::Parser;
    for befehl in [
        "katalog",
        "selbsttest",
        "aenderungen",
        "uebernehmen",
        "verwerfen",
        "web-anmeldung",
    ] {
        assert!(Cli::try_parse_from(["kalnor", befehl]).is_err());
    }
    #[cfg(target_os = "linux")]
    for flag in [
        "--klasse",
        "--modell",
        "--zugriff",
        "--folgt-auf",
        "--erlaubt",
        "--max-runden",
    ] {
        assert!(
            Cli::try_parse_from([
                "kalnor", "run", "--cwd", "/tmp", flag, "wert", "--", "Auftrag"
            ])
            .is_err()
        );
    }
    #[cfg(target_os = "linux")]
    for wert in ["local-only", "abo-cli", "api-extern"] {
        assert!(
            Cli::try_parse_from([
                "kalnor", "run", "--cwd", "/tmp", "--class", wert, "--", "Auftrag"
            ])
            .is_err()
        );
    }
    #[cfg(target_os = "linux")]
    for wert in ["lesen", "schreiben", "ausfuehren"] {
        assert!(
            Cli::try_parse_from([
                "kalnor", "run", "--cwd", "/tmp", "--access", wert, "--", "Auftrag"
            ])
            .is_err()
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn verbrauch_und_kontingente_optionen() {
    use clap::Parser;
    use kalnor::cli::Befehl;
    for period in ["today", "week", "month", "all"] {
        assert!(matches!(
            Cli::try_parse_from(["kalnor", "report", "--by-model", "--period", period, "--json"])
                .unwrap().befehl,
            Befehl::Report(args) if args.by_model && args.json && args.period.as_deref() == Some(period)
        ));
    }
    for gruppe in ["system", "model", "month"] {
        assert!(matches!(
            Cli::try_parse_from(["kalnor", "report", "--by", gruppe, "--period", "all", "--json"])
                .unwrap().befehl,
            Befehl::Report(args) if args.by.as_deref() == Some(gruppe) && !args.by_model
        ));
    }
    assert!(Cli::try_parse_from(["kalnor", "report", "--by", "week"]).is_err());
    assert!(Cli::try_parse_from(["kalnor", "report", "--by-model", "--by", "system"]).is_err());
    assert!(Cli::try_parse_from(["kalnor", "report", "--period", "yesterday"]).is_err());
    assert!(
        Cli::try_parse_from([
            "kalnor",
            "report",
            "--period",
            "today",
            "--from",
            "2026-11-01T00:00:00Z"
        ])
        .is_err()
    );
    assert!(matches!(
        Cli::try_parse_from(["kalnor", "report", "--by-model", "--origin", "external"]).unwrap().befehl,
        Befehl::Report(args) if args.origin.as_deref() == Some("external")
    ));
    assert!(Cli::try_parse_from(["kalnor", "report", "--origin", "bogus"]).is_err());
    assert!(matches!(
        Cli::try_parse_from(["kalnor", "quota", "--refresh", "--json"]).unwrap().befehl,
        Befehl::Quota(args) if args.refresh && args.json
    ));
}

#[test]
fn r18_funktionen_haben_cli_und_web_zugang() {
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        (
            "usage.report",
            "kalnor report --by-model",
            "/api/report?group=model",
        ),
        (
            "usage.external",
            "kalnor report --by-model --origin",
            "/api/report?group=model&origin=external",
        ),
        (
            "usage.system",
            "kalnor report --by system",
            "/api/report?group=system",
        ),
        (
            "usage.month",
            "kalnor report --by month",
            "/api/report?group=month",
        ),
        ("usage.coverage", "kalnor report --by month", "coverage"),
        ("quota.read", "kalnor quota [--json]", "/api/quotas"),
        (
            "quota.refresh",
            "kalnor quota --refresh",
            "/api/quotas?refresh=1",
        ),
        ("quota.statusline", "kalnor statusline", "/api/quotas"),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(kennung))
            .unwrap();
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn archiv_funktionen_haben_cli_und_web_zugang() {
    use clap::Parser;
    use kalnor::cli::Befehl;
    let vertrag = include_str!("../../../docs/funktionen.md");
    let js = include_str!("../src/web/app.js");
    let web = include_str!("../src/web/mod.rs");
    for (kennung, cli, route) in [
        (
            "usage.archive.import",
            "kalnor usage import",
            "POST /api/usage/archive",
        ),
        (
            "usage.archive.list",
            "kalnor usage archive",
            "GET /api/usage/archive",
        ),
        (
            "usage.archive.forget",
            "kalnor usage forget",
            "/api/usage/archive/{machine}/remove",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    assert!(matches!(
        Cli::try_parse_from(["kalnor", "usage", "import", "a.json", "--json"])
            .unwrap()
            .befehl,
        Befehl::Usage(_)
    ));
    assert!(Cli::try_parse_from(["kalnor", "usage", "forget", "m", "--yes"]).is_ok());
    for pfad in ["/api/usage/archive", "/remove"] {
        assert!(js.contains(pfad), "App nutzt {pfad} nicht");
        assert!(web.contains(pfad), "Router kennt {pfad} nicht");
    }
}

#[test]
fn local_funktionen_haben_cli_und_web_zugang() {
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        ("local.list", "kalnor local list", "GET /api/local/servers"),
        ("local.add", "kalnor local add", "POST /api/local/servers"),
        (
            "local.remove",
            "kalnor local remove",
            "/api/local/servers/{name}/remove",
        ),
        ("local.run", "--backend local --model", "POST /api/runs"),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(kennung))
            .unwrap();
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    // Jede Web-Route fuer lokale Server steht in der App und im Router.
    let js = include_str!("../src/web/app.js");
    let web = include_str!("../src/web/mod.rs");
    for pfad in ["/api/local/servers", "/remove"] {
        assert!(js.contains(pfad), "App nutzt {pfad} nicht");
        assert!(web.contains(pfad), "Router kennt {pfad} nicht");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn verwaltete_llama_funktionen_haben_cli_und_web_zugang() {
    use clap::CommandFactory;
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        (
            "local.managed.add",
            "kalnor local add NAME --model",
            "POST /api/local/managed",
        ),
        (
            "local.managed.start",
            "kalnor local start",
            "/api/local/servers/{name}/start",
        ),
        (
            "local.managed.stop",
            "kalnor local stop",
            "/api/local/servers/{name}/stop",
        ),
        ("local.bench", "kalnor local bench", "POST /api/local/bench"),
        (
            "local.suggest",
            "kalnor local suggest",
            "GET /api/local/suggest",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    let cli = Cli::command();
    let local = cli.find_subcommand("local").expect("local");
    for name in ["start", "stop", "status", "bench", "suggest"] {
        assert!(local.find_subcommand(name).is_some(), "local {name} fehlt");
    }
    let web = include_str!("../src/web/mod.rs");
    let js = include_str!("../src/web/app.js");
    for pfad in [
        "/api/local/managed",
        "/api/local/servers/{name}/start",
        "/api/local/servers/{name}/stop",
        "/api/local/bench",
        "/api/local/suggest",
    ] {
        assert!(web.contains(pfad), "Router kennt {pfad} nicht");
    }
    for pfad in [
        "/api/local/managed",
        "/start",
        "/stop",
        "/api/local/bench",
        "/api/local/suggest",
    ] {
        assert!(js.contains(pfad), "App nutzt {pfad} nicht");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn werkzeugkatalog_funktionen_haben_cli_und_web_zugang() {
    use clap::CommandFactory;
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        ("catalog.list", "kalnor catalog", "GET /api/catalog"),
        ("catalog.mcp.use", "--mcp NAME", "POST /api/runs"),
        ("catalog.mcp.write", "--mcp-write", "POST /api/runs"),
        (
            "approval.decide",
            "kalnor approve",
            "POST /api/runs/{id}/approvals/{aid}",
        ),
        ("catalog.skills.use", "--skills", "POST /api/runs"),
        (
            "catalog.mcp.gateway",
            "kalnor mcp-proxy --socket",
            "POST /api/runs",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    // CLI: die Optionen und der Befehl existieren wirklich.
    let cli = Cli::command();
    let run = cli.find_subcommand("run").expect("run");
    for lang in [
        "mcp",
        "mcp-write",
        "mcp-allow-risk",
        "skills",
        "approval-external",
    ] {
        assert!(
            run.get_arguments().any(|a| a.get_long() == Some(lang)),
            "--{lang} fehlt"
        );
    }
    // Der Proxy kennt nur den Socket; der alte Gateway-Befehl mit Auswahl ist weg.
    let proxy = cli.find_subcommand("mcp-proxy").expect("mcp-proxy");
    let optionen: Vec<_> = proxy.get_arguments().filter_map(|a| a.get_long()).collect();
    assert_eq!(optionen, vec!["socket"]);
    assert!(cli.find_subcommand("mcp-gateway").is_none());
    let approve = cli.find_subcommand("approve").expect("approve");
    for lang in ["allow", "deny"] {
        assert!(approve.get_arguments().any(|a| a.get_long() == Some(lang)));
    }
    // Web: Routen im Router, Aufrufe in der App, Felder im Formular.
    let web = include_str!("../src/web/mod.rs");
    let js = include_str!("../src/web/app.js");
    for pfad in ["/api/catalog", "/api/runs/{id}/approvals/{aid}"] {
        assert!(web.contains(pfad), "Router kennt {pfad} nicht");
    }
    for stueck in [
        "/api/catalog",
        "/approvals/",
        "mcp_write",
        "allow_risk",
        "body.skills",
    ] {
        assert!(js.contains(stueck), "App nutzt {stueck} nicht");
    }
    // Jede Route zu Freigaben und Katalog hat einen Eintrag im Vertrag.
    for zeile in web.lines().filter(|z| {
        z.contains(".route(") || z.trim_start().starts_with("\"/api/runs/{id}/approvals")
    }) {
        for pfad in ["/api/catalog", "/api/runs/{id}/approvals/{aid}"] {
            if zeile.contains(pfad) {
                assert!(
                    vertrag.contains(pfad),
                    "{pfad} ohne Eintrag in funktionen.md"
                );
            }
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn chat_funktionen_haben_cli_und_web_zugang() {
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        (
            "chat.session",
            "kalnor chat",
            "POST /api/runs/{id}/follow-up",
        ),
        ("chat.resume", "kalnor chat --resume RUN", "GET /api/runs"),
        ("chat.slash", "/model", "GET /api/backends"),
        (
            "chat.mcp",
            "/mcp [NAMEN",
            "POST /api/runs/{id}/approvals/{aid}",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(kennung))
            .unwrap();
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    // Jeder Slash-Befehl der Hilfe steht in der Funktionsliste.
    let zeile = vertrag
        .lines()
        .find(|zeile| zeile.contains("chat.slash"))
        .unwrap();
    for (name, _, _) in kalnor::chat::slash::BEFEHLE {
        if !matches!(*name, "/exit") {
            assert!(
                zeile.contains(name),
                "Slash-Befehl fehlt in funktionen.md: {name}"
            );
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn ergebnis_funktionen_haben_cli_und_web_zugang() {
    use clap::CommandFactory;
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        (
            "results.list",
            "kalnor files RUN",
            "GET /api/runs/{id}/results",
        ),
        (
            "results.download",
            "kalnor export RUN --file PATH --to FILE",
            "/api/runs/{id}/results/file",
        ),
        (
            "results.export",
            "kalnor export RUN --zip OUT.zip",
            "GET /api/runs/{id}/results/zip",
        ),
        (
            "results.open",
            "kalnor open RUN",
            "POST /api/runs/{id}/results/open-folder",
        ),
        (
            "answer.save",
            "kalnor export RUN --answer OUT.md",
            "GET /api/runs/{id}/answer",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    // CLI: Befehle und Optionen existieren wirklich.
    let cli = Cli::command();
    assert!(cli.find_subcommand("files").is_some(), "files fehlt");
    assert!(cli.find_subcommand("open").is_some(), "open fehlt");
    let export = cli.find_subcommand("export").expect("export");
    for lang in ["zip", "answer", "code-blocks", "file", "to"] {
        assert!(
            export.get_arguments().any(|a| a.get_long() == Some(lang)),
            "--{lang} fehlt"
        );
    }
    // Web: jede Ergebnisroute steht im Router, in der App (ausser POST-Helfer)
    // und im Vertrag; jede Route des Routers mit /results oder /answer hat einen Eintrag.
    let web = include_str!("../src/web/mod.rs");
    let js = include_str!("../src/web/app.js");
    for pfad in [
        "/api/runs/{id}/results",
        "/api/runs/{id}/results/file",
        "/api/runs/{id}/results/zip",
        "/api/runs/{id}/results/open-folder",
        "/api/runs/{id}/answer",
        "/api/runs/{id}/answer/blocks/{seq}/{index}",
    ] {
        assert!(
            web.contains(&format!("\"{pfad}\"")),
            "Router kennt {pfad} nicht"
        );
        assert!(
            vertrag.contains(pfad),
            "{pfad} ohne Eintrag in funktionen.md"
        );
    }
    for stueck in [
        "/results",
        "\"/file\"",
        "\"/zip\"",
        "\"/open-folder\"",
        "/answer",
        "/answer/blocks/",
        "disposition=inline",
    ] {
        assert!(js.contains(stueck), "App nutzt {stueck} nicht");
    }
    for zeile in web.lines().filter(|z| z.contains(".route(")) {
        for praefix in ["/results", "/answer"] {
            if let Some(start) = zeile.find("\"/api/runs/{id}") {
                let pfad = zeile[start + 1..].split('"').next().unwrap_or("");
                if pfad.contains(praefix) {
                    assert!(
                        vertrag.contains(pfad),
                        "{pfad} ohne Eintrag in funktionen.md"
                    );
                }
            }
        }
    }
    // Reiter und Hinweise der Oberflaeche.
    let html = include_str!("../src/web/index.html");
    for id in [
        "tab-ergebnisse",
        "panel-ergebnisse",
        "neu-lesehinweis",
        "d-antwort",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn neue_cli_namen_sind_englisch() {
    use clap::Parser;
    // Englische Namen werden angenommen; deutsche Fassungen der Spezifikation nicht.
    assert!(
        Cli::try_parse_from([
            "kalnor",
            "run",
            "--cwd",
            "/tmp",
            "--mcp",
            "a,b",
            "--mcp-write",
            "a",
            "--mcp-allow-risk",
            "--skills",
            "none",
            "--",
            "x"
        ])
        .is_ok()
    );
    for flag in ["--mcp-schreiben", "--mcp-risiko", "--faehigkeiten"] {
        assert!(
            Cli::try_parse_from(["kalnor", "run", "--cwd", "/tmp", flag, "a", "--", "x"]).is_err(),
            "{flag}"
        );
    }
    assert!(
        Cli::try_parse_from(["kalnor", "approve", "run_1", "apr_1", "--allow", "--deny"]).is_err()
    );
    assert!(Cli::try_parse_from(["kalnor", "approve", "run_1", "apr_1"]).is_err());
}

#[cfg(target_os = "linux")]
mod web_contract {
    // HTTP-Vertrag benoetigt Loopback. In der Sandbox nur kompilieren.
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::Duration;

    use kalnor_ledger::{SqliteLedger, StateStore};
    use kalnor_protokoll::RunId;
    use serde_json::Value;

    const DEUTSCH: &[&str] = &[
        "zugriff",
        "klasse",
        "modell",
        "aenderung",
        "uebernehm",
        "verwerf",
        "stand",
        "grund",
        "warten",
        "pruef",
        "abgleich",
        "folge",
        "vorschau",
        "anmeld",
        "katalog",
        "selbst",
        "lauf",
        "sitzung",
        "arbeitskopie",
        "verzeichnis",
        "kosten",
        "bericht",
        "ordner",
        "datei",
    ];

    fn englisch(name: &str) {
        assert!(name.is_ascii(), "Nicht-ASCII: {name}");
        let ohne_english_standard = name.replace("standard", "");
        assert!(
            !DEUTSCH
                .iter()
                .any(|wort| ohne_english_standard.contains(wort)),
            "Deutscher Schnittstellenname: {name}"
        );
    }

    fn felder(wert: &Value) {
        match wert {
            Value::Object(objekt) => {
                for (name, wert) in objekt {
                    englisch(name);
                    felder(wert);
                }
            }
            Value::Array(werte) => werte.iter().for_each(felder),
            _ => {}
        }
    }

    #[test]
    fn javascript_api_pfade_sind_englisch_und_ascii() {
        let js = include_str!("../src/web/app.js");
        let mut gefunden = 0;
        for teil in js.split("/api/").skip(1) {
            let pfad = teil
                .split(['"', '\'', '`', ' ', '\n'])
                .next()
                .expect("Pfad");
            englisch(pfad);
            gefunden += 1;
        }
        assert!(gefunden >= 4, "API-Aufrufe fehlen");
    }

    #[test]
    fn web_routen_und_json_felder_sind_englisch() {
        let tmp = tempfile::tempdir().expect("Tempdir");
        let daten = tmp.path().join("data");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&daten).expect("Daten");
        std::fs::create_dir_all(&home).expect("Home");
        let id = RunId::parse("run_11111111111111111111111111111111").expect("RunId");
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
        ledger.anlegen(&id).expect("Lauf");
        drop(ledger);
        let mut kind = crate::gemeinsam::kalnor_befehl()
            .args(["web", "serve", "--port", "0", "--preview-port", "0"])
            .env("KALNOR_DATA", &daten)
            .env("HOME", &home)
            .env(
                "KALNOR_CONFIG",
                std::path::Path::new(&home).join(".config/kalnor"),
            )
            .env("CODEX_HOME", home.join(".codex"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Server");
        let stdout = kind.stdout.take().expect("stdout");
        let (sender, empfaenger) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let zeile = BufReader::new(stdout).lines().next();
            let _ = sender.send(zeile);
        });
        struct KindWache(std::process::Child);
        impl Drop for KindWache {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _wache = KindWache(kind);
        let login = empfaenger
            .recv_timeout(Duration::from_secs(15))
            .expect("Serverfrist")
            .expect("Anmelde-Adresse")
            .expect("stdout lesen");
        let rest = login
            .strip_prefix("http://kalnor.localhost:")
            .expect("Adresse");
        let (port, route) = rest.split_once('/').expect("Port und Route");
        assert!(route.starts_with("login?token="));
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        let login = agent
            .get(format!("http://127.0.0.1:{port}/{route}").as_str())
            .header("Host", format!("kalnor.localhost:{port}").as_str())
            .call()
            .expect("Login");
        assert_eq!(login.status().as_u16(), 303);
        let cookie = login
            .headers()
            .get("set-cookie")
            .expect("Cookie")
            .to_str()
            .expect("Cookie-Text")
            .split(';')
            .next()
            .expect("Cookie-Wert");
        assert!(cookie.starts_with(&format!("kalnor_session_{port}=")));
        for route in [
            "/api/runs".to_owned(),
            format!("/api/runs/{}", id.as_str()),
            "/api/backends".to_owned(),
            "/api/report".to_owned(),
            "/api/report?group=model&period=today".to_owned(),
            "/api/report?group=backend&period=week".to_owned(),
            "/api/quotas".to_owned(),
        ] {
            englisch(&route);
            let mut antwort = agent
                .get(format!("http://127.0.0.1:{port}{route}").as_str())
                .header("Host", format!("kalnor.localhost:{port}").as_str())
                .header("Cookie", cookie)
                .call()
                .expect("API");
            assert_eq!(antwort.status().as_u16(), 200, "{route}");
            let wert: Value =
                serde_json::from_str(&antwort.body_mut().read_to_string().expect("Body"))
                    .expect("JSON");
            felder(&wert);
        }
    }

    /// `local suggest --json` und `GET /api/local/suggest` geben `Hardware`, `GgufInfo` und
    /// `Vorschlag` aus; ihre JSON-Felder sind englisch (P1), ohne deutsche Aliasse.
    #[test]
    fn suggest_json_felder_sind_englisch_ohne_aliase() {
        use kalnor::llama::gguf::GgufInfo;
        use kalnor::llama::hardware::Hardware;
        let hw = Hardware {
            gpu_name: Some("GPU".to_owned()),
            vram_gesamt_mib: Some(12288),
            vram_belegt_mib: Some(1),
            vram_frei_mib: Some(12287),
            ram_gesamt_mib: 32_000,
            ram_verfuegbar_mib: 20_000,
            threads: 8,
        };
        let modell = GgufInfo {
            version: 3,
            architektur: "llama".to_owned(),
            name: None,
            schichten: 32,
            experten: 0,
            experten_aktiv: 0,
            kontext: 8192,
            embedding: 4096,
            koepfe: 32,
            kv_koepfe: 8,
            kopf_dim: 128,
            quant: "Q4_K_M".to_owned(),
            datei_bytes: 4 << 30,
            tensoren: 10,
        };
        let vorschlag = kalnor::llama::vorschlag::berechnen(
            &hw,
            &modell,
            kalnor::einstellungen::passung::KvTyp::F16,
            None,
        );
        let wert = serde_json::json!({"hardware": hw, "model": modell, "suggestion": vorschlag});
        felder(&wert);
        let namen = |v: &Value| -> Vec<String> {
            let mut n: Vec<String> = v.as_object().expect("Objekt").keys().cloned().collect();
            n.sort();
            n
        };
        assert_eq!(
            namen(&wert["hardware"]),
            [
                "gpu_name",
                "ram_available_mib",
                "ram_total_mib",
                "threads",
                "vram_free_mib",
                "vram_total_mib",
                "vram_used_mib"
            ]
        );
        assert_eq!(
            namen(&wert["model"]),
            [
                "architecture",
                "context",
                "embedding",
                "experts",
                "experts_active",
                "file_bytes",
                "head_dim",
                "heads",
                "kv_heads",
                "layers",
                "name",
                "quant",
                "tensors",
                "version"
            ]
        );
        assert_eq!(
            namen(&wert["suggestion"]),
            ["cpu_moe", "ctx", "fit", "gpu_layers", "ram_mib", "reasons"]
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn provider_funktionen_haben_cli_und_web_zugang() {
    use clap::Parser;
    use kalnor::cli::{Befehl, ProviderBefehl};
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        (
            "provider.list",
            "kalnor provider list [--json]",
            "GET /api/providers",
        ),
        (
            "provider.show",
            "kalnor provider show ID [--json]",
            "GET /api/providers/{id}",
        ),
        (
            "provider.check",
            "kalnor provider check [--json]",
            "GET /api/providers/check",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    assert!(matches!(
        Cli::try_parse_from(["kalnor", "provider", "list", "--json"])
            .unwrap()
            .befehl,
        Befehl::Provider(args) if matches!(args.befehl, ProviderBefehl::List(ref l) if l.json)
    ));
    assert!(matches!(
        Cli::try_parse_from(["kalnor", "provider", "show", "kimi"]).unwrap().befehl,
        Befehl::Provider(args) if matches!(args.befehl, ProviderBefehl::Show(ref s) if s.id == "kimi" && !s.json)
    ));
    assert!(Cli::try_parse_from(["kalnor", "provider", "check", "--json"]).is_ok());
    assert!(Cli::try_parse_from(["kalnor", "provider", "show"]).is_err());
    // Jede Web-Route steht im Router und die App nutzt sie.
    let js = include_str!("../src/web/app.js");
    let web = include_str!("../src/web/mod.rs");
    for pfad in [
        "/api/providers\"",
        "/api/providers/check",
        "/api/providers/{id}",
    ] {
        assert!(web.contains(pfad), "Router kennt {pfad} nicht");
    }
    for pfad in [
        "/api/providers\"",
        "/api/providers/check",
        "/api/providers/\" +",
    ] {
        assert!(js.contains(pfad), "App nutzt {pfad} nicht");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn settings_funktionen_haben_cli_und_web_zugang() {
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli, route) in [
        ("settings.status", "kalnor settings", "GET /api/settings"),
        (
            "settings.help",
            "kalnor settings help BACKEND",
            "GET /api/settings",
        ),
        (
            "settings.check",
            "kalnor settings check BACKEND",
            "POST /api/settings/backends/{backend}/check",
        ),
        (
            "settings.adopt",
            "kalnor settings adopt",
            "POST /api/settings/plans",
        ),
        (
            "settings.apply",
            "kalnor settings apply PLAN_ID",
            "POST /api/settings/plans/{plan_id}/apply",
        ),
        (
            "settings.history",
            "kalnor settings history",
            "GET /api/settings/history",
        ),
        (
            "settings.undo",
            "kalnor settings undo",
            "POST /api/settings/plans",
        ),
        (
            "settings.hardware",
            "kalnor settings hardware",
            "GET /api/settings/hardware",
        ),
        (
            "settings.optimize",
            "kalnor settings optimize",
            "POST /api/settings/plans",
        ),
    ] {
        let zeile = vertrag
            .lines()
            .find(|zeile| zeile.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
    }
    let cli = Cli::command();
    let settings = cli.find_subcommand("settings").expect("settings");
    for name in [
        "help", "check", "adopt", "apply", "history", "undo", "hardware", "optimize",
    ] {
        assert!(
            settings.find_subcommand(name).is_some(),
            "settings {name} fehlt"
        );
    }
    assert!(
        settings
            .find_subcommand("history")
            .and_then(|h| h.find_subcommand("show"))
            .is_some(),
        "settings history show fehlt"
    );
    let web = include_str!("../src/web/mod.rs");
    let schreiben = include_str!("../src/web/schreiben.rs");
    // Der Reiter „Hardware“ liegt als ES-Modul in `app/hardware.js` (UI-Strangler).
    let js = concat!(
        include_str!("../src/web/app.js"),
        include_str!("../src/web/app/hardware.js")
    );
    for pfad in [
        "/api/settings",
        "/api/settings/backends/{backend}/check",
        "/api/settings/hardware",
    ] {
        assert!(web.contains(pfad), "Router kennt {pfad} nicht");
    }
    for pfad in [
        "/api/settings/plans",
        "/api/settings/plans/{plan_id}",
        "/api/settings/plans/{plan_id}/apply",
        "/api/settings/history",
        "/api/settings/history/{change_id}",
    ] {
        assert!(schreiben.contains(pfad), "Router kennt {pfad} nicht");
    }
    for pfad in [
        "/api/settings",
        "/check",
        "/apply",
        "/api/settings/history",
        "/api/settings/hardware",
    ] {
        assert!(js.contains(pfad), "App nutzt {pfad} nicht");
    }
    // Kein Browser-Dialog: Bestaetigung laeuft ueber den Aenderungsdialog.
    assert!(!js.contains("confirm(") && !js.contains("alert("));
    assert!(include_str!("../src/web/index.html").contains("id=\"dlg-aenderung\""));
    // Die Ansicht ist von der Kopfleiste und per Hash erreichbar.
    assert!(js.contains("#/einstellungen"));
    assert!(include_str!("../src/web/index.html").contains("id=\"einstellungen-knopf\""));
}
