//! Absicherung: kein Test startet das echte `codex` (Kontingentabfrage `codex app-server`
//! mit der Anmeldung des Nutzers) und fragt keine echten Anbieter oder lokalen Server ab.
//!
//! Wirksam sind die zentralen Starter `gemeinsam::kalnor_befehl()` und
//! `gemeinsam::kalnor_befehl_leer()`: sie setzen `KALNOR_CODEX_BIN` auf einen Pfad ohne
//! Programm und `KALNOR_LOCAL_BASE_URL` auf eine tote Adresse und vererben keine
//! Anbieter-Schluessel. Diese Datei stellt sicher, dass (1) die Starter das tun
//! (Laufzeitprobe mit einer Falle im `PATH`, auch fuer die Variante mit leerer Umgebung) und
//! (2) kein Test das Binary am Starter vorbei startet oder die Sperren mit `env_clear()`
//! wieder loescht. Der zweite Teil ist eine
//! Textpruefung ueber alle Testdateien; sie ersetzt nicht den Volltest mit ausfuehrbarer
//! Falle (siehe `docs/kontingente-spec.md`).

mod gemeinsam;

use std::fs;
use std::path::Path;
use std::process::Command;

/// Dateien, die `KALNOR_CODEX_BIN` bewusst entfernen, mit Begruendung.
const AUSNAHMEN: [(&str, &str); 1] = [(
    "kette_route.rs",
    "stellt ein eigenes `codex` (Marke bei jedem Aufruf) vor den PATH, siehe `Umfeld::befehl`",
)];

/// Tests mit eigenem, explizit allowlistetem Prozessstart statt Kalnor-Startern.
const LEERE_UMGEBUNG: [(&str, &str); 2] = [
    (
        "windows_appcontainer.rs",
        "startet ein synthetisches Fixture direkt in einem Windows-AppContainer; die Umgebung wird explizit allowlisted",
    ),
    (
        "windows_runner_job.rs",
        "startet synthetische Windows-Job-Fixtures; die Umgebung wird explizit allowlisted",
    ),
];

/// Alle `tests/*.rs` mit Namen und Text; die Testhilfe (Unterordner) und diese Datei nicht.
fn testdateien() -> Vec<(String, String)> {
    let ordner = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut dateien: Vec<(String, String)> = fs::read_dir(&ordner)
        .expect("tests lesen")
        .filter_map(Result::ok)
        .map(|eintrag| eintrag.path())
        .filter(|pfad| pfad.extension().is_some_and(|endung| endung == "rs"))
        .filter_map(|pfad| {
            let name = pfad.file_name()?.to_str()?.to_owned();
            (name != "kein_echter_codex.rs")
                .then(|| (name, fs::read_to_string(&pfad).expect("Testdatei lesen")))
        })
        .collect();
    dateien.sort();
    dateien
}

#[test]
fn kein_test_startet_kalnor_am_helfer_vorbei() {
    let mut verstoesse = Vec::new();
    for (name, text) in testdateien() {
        if text.contains("CARGO_BIN_EXE_kalnor") {
            verstoesse.push(format!(
                "{name}: CARGO_BIN_EXE_kalnor (Pfad nur ueber gemeinsam::kalnor_pfad)"
            ));
        }
        for (nr, zeile) in text.lines().enumerate() {
            let startet_pfad = ["Command::new(kalnor_", "Command::new(bin()"]
                .iter()
                .any(|spur| zeile.contains(spur));
            if startet_pfad {
                verstoesse.push(format!(
                    "{name}:{}: Start ueber den Pfad (gemeinsam::kalnor_befehl nutzen)",
                    nr + 1
                ));
            }
        }
        let leere_umgebung = LEERE_UMGEBUNG.iter().any(|(datei, _)| *datei == name);
        if text.contains(".env_clear()") && !leere_umgebung {
            verstoesse.push(format!(
                "{name}: env_clear() loescht die Sperren des Starters (gemeinsam::kalnor_befehl_leer nutzen)"
            ));
        }
        let ausnahme = AUSNAHMEN.iter().any(|(datei, _)| *datei == name);
        if text.contains("env_remove(\"KALNOR_CODEX_BIN\")") && !ausnahme {
            verstoesse.push(format!(
                "{name}: entfernt KALNOR_CODEX_BIN ohne Eintrag in AUSNAHMEN"
            ));
        }
    }
    assert!(
        verstoesse.is_empty(),
        "echtes codex oder echte Anbieter moeglich:\n{}",
        verstoesse.join("\n")
    );
}

/// Die Testhilfe setzt `KALNOR_CONFIG` auf einen Pfad, den es nicht gibt, damit
/// `start_pruefung` nie `~/.config/kalnor` des Nutzers anfasst. Wer die Variable
/// entfernt (Standardpfad unter `HOME`), muss im selben Aufruf `HOME` auf einen
/// Testordner umlenken; ein Wert unter dem echten Home ist verboten.
#[test]
fn kein_test_zeigt_kalnor_config_auf_das_echte_home() {
    let mut verstoesse = Vec::new();
    for (name, text) in testdateien() {
        let zeilen: Vec<&str> = text.lines().collect();
        for (nr, zeile) in zeilen.iter().enumerate() {
            if zeile.contains("env_remove(\"KALNOR_CONFIG\")") {
                let umfeld = zeilen[nr.saturating_sub(8)..(nr + 8).min(zeilen.len())].join("\n");
                if !umfeld.contains(".env(\"HOME\"") {
                    verstoesse.push(format!(
                        "{name}:{}: KALNOR_CONFIG entfernt ohne HOME-Umlenkung",
                        nr + 1
                    ));
                }
            }
            if zeile.contains("\".config/kalnor\"")
                && zeile.contains("env::var")
                && zeile.contains("HOME")
            {
                verstoesse.push(format!("{name}:{}: KALNOR_CONFIG aus echtem HOME", nr + 1));
            }
        }
    }
    assert!(verstoesse.is_empty(), "{}", verstoesse.join("\n"));
}

#[test]
fn ausnahmen_sind_nicht_veraltet() {
    let dateien = testdateien();
    for (ausnahme, _) in LEERE_UMGEBUNG {
        let (_, text) = dateien
            .iter()
            .find(|(name, _)| name == ausnahme)
            .unwrap_or_else(|| panic!("Ausnahme {ausnahme} existiert nicht mehr"));
        assert!(
            text.contains(".env_clear()"),
            "Ausnahme {ausnahme} nutzt env_clear nicht mehr: streichen"
        );
    }
    for (ausnahme, _) in AUSNAHMEN {
        let (_, text) = dateien
            .iter()
            .find(|(name, _)| name == ausnahme)
            .unwrap_or_else(|| panic!("Ausnahme {ausnahme} existiert nicht mehr"));
        assert!(
            text.contains("env_remove(\"KALNOR_CODEX_BIN\")"),
            "Ausnahme {ausnahme} entfernt die Variable nicht mehr: streichen"
        );
    }
}

/// Wert einer Umgebungsvariable am Befehl: `None` nicht angefasst, `Some(None)` entfernt.
fn umgebungswert(befehl: &Command, name: &str) -> Option<Option<std::ffi::OsString>> {
    befehl
        .get_envs()
        .find(|(schluessel, _)| {
            if cfg!(windows) {
                schluessel
                    .to_str()
                    .is_some_and(|schluessel| schluessel.eq_ignore_ascii_case(name))
            } else {
                *schluessel == name
            }
        })
        .map(|(_, wert)| wert.map(std::ffi::OsStr::to_os_string))
}

#[test]
fn starter_sperren_codex_lokale_server_schluessel_und_proxy() {
    for (name, befehl) in [
        ("kalnor_befehl", gemeinsam::kalnor_befehl()),
        ("kalnor_befehl_leer", gemeinsam::kalnor_befehl_leer()),
    ] {
        assert_eq!(
            umgebungswert(&befehl, "KALNOR_CODEX_BIN"),
            Some(Some(gemeinsam::KEIN_CODEX.into())),
            "{name}"
        );
        // Die Rechte-Reparatur beim Start darf nie den echten Konfigurationsordner anfassen.
        assert_eq!(
            umgebungswert(&befehl, "KALNOR_CONFIG"),
            Some(Some(gemeinsam::KEINE_KONFIG.into())),
            "{name}"
        );
        assert_eq!(
            umgebungswert(&befehl, "KALNOR_LOCAL_BASE_URL"),
            Some(Some(gemeinsam::KEIN_LOKALER_SERVER.into())),
            "{name}"
        );
        // Nicht vererbt: beim normalen Starter ausdruecklich entfernt (`Some(None)`; `None`
        // hiesse "unveraendert vererben"), bei leerer Umgebung nach dem Leeren gar nicht da
        // (`env_remove` auf eine geleerte Umgebung hinterlaesst keinen Eintrag, `None`).
        let erwartet = if name == "kalnor_befehl" {
            Some(None)
        } else {
            None
        };
        // Jede `*_API_KEY` der Umgebung des Tests wird ebenfalls nicht vererbt (S9).
        let generisch = std::env::vars_os()
            .filter_map(|(n, _)| n.into_string().ok())
            .filter(|n| gemeinsam::ist_schluesselvariable(n));
        for schluessel in gemeinsam::NICHT_VERERBT
            .iter()
            .map(|s| (*s).to_owned())
            .chain(generisch)
        {
            assert_eq!(
                umgebungswert(&befehl, &schluessel),
                erwartet,
                "{name}: {schluessel} wird vererbt oder gesetzt"
            );
        }
    }
}

/// Falle: ein `codex` im `PATH`, das jeden Aufruf per Loopback-Verbindung meldet. Eine Datei
/// kann es nicht schreiben: `codex app-server` laeuft in der Huelle des Sondenlaeufers (Ordner des
/// Programms nur lesend); das Netz hat das Profil `authenticated`. Gibt den Listener zurueck.
#[cfg(target_os = "linux")]
fn falle(ordner: &Path) -> std::net::TcpListener {
    use std::os::unix::fs::PermissionsExt;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("Falle-Listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("Port").port();
    let bin = ordner.join("falle-bin");
    fs::create_dir_all(&bin).expect("Falle-Ordner");
    let skript = bin.join("codex");
    fs::write(
        &skript,
        format!("#!/bin/bash\nexec 3<>/dev/tcp/127.0.0.1/{port}\necho \"$@\" >&3\nexit 1\n"),
    )
    .expect("Falle schreiben");
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).expect("chmod");
    listener
}

/// Fuehrt `kalnor quota --refresh --json` mit `befehl` (einem Starter) aus, mit der Falle vorn
/// im `PATH`. Gibt die Zahl der Fallenaufrufe und die Basisadressen der abgefragten lokalen
/// Server zurueck. Die Probe setzt `KALNOR_CODEX_BIN` und `KALNOR_LOCAL_BASE_URL` nicht
/// selbst: sonst wuerde sie Luecken im Starter verdecken. Nur die Positivkontrolle hebt die
/// Sperre auf (`sperre_aufheben`) und gibt dem lokalen Server eine tote Adresse, damit auch sie
/// keine echten Dienste erreicht.
#[cfg(target_os = "linux")]
fn quota_mit_falle(
    ordner: &Path,
    mut befehl: Command,
    sperre_aufheben: bool,
) -> (usize, Vec<String>) {
    let listener = falle(ordner);
    let bin = ordner.join("falle-bin");
    befehl
        .args(["quota", "--refresh", "--json"])
        .env("HOME", ordner.join("home"))
        .env("CODEX_HOME", ordner.join("home/.codex"))
        .env("KALNOR_DATA", ordner.join("daten"))
        .env("KALNOR_CONFIG", ordner.join("konfig"))
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
    if sperre_aufheben {
        befehl
            .env_remove("KALNOR_CODEX_BIN")
            .env("KALNOR_LOCAL_BASE_URL", "http://127.0.0.1:9/v1");
    }
    let ausgabe = befehl.output().expect("kalnor quota starten");
    let mut aufrufe = 0;
    while listener.accept().is_ok() {
        aufrufe += 1;
    }
    let json: serde_json::Value =
        serde_json::from_slice(&ausgabe.stdout).expect("quota --json liefert JSON");
    let server = json["backends"]
        .as_array()
        .and_then(|liste| liste.iter().find(|b| b["backend"] == "local"))
        .and_then(|b| b["values"]["servers"].as_array())
        .expect("quota --json: lokale Server")
        .iter()
        .map(|s| s["base_url"].as_str().unwrap_or_default().to_owned())
        .collect();
    (aufrufe, server)
}

/// Positivkontrolle und Probe in einem: ohne die Sperre erreicht `kalnor quota` die Falle
/// (der Test kann also etwas finden), mit den Startern nie, und der lokale Server ist immer die
/// tote Adresse (keine automatische Suche auf den Standardports).
#[test]
#[cfg(target_os = "linux")]
fn quota_ruft_mit_den_startern_nie_codex_oder_lokale_standardserver() {
    let ohne_sperre = tempfile::tempdir().expect("Tempdir");
    assert!(
        quota_mit_falle(ohne_sperre.path(), gemeinsam::kalnor_befehl(), true).0 > 0,
        "Positivkontrolle: ohne Sperre muss die Falle ausloesen (Probe ist blind)"
    );
    for (name, befehl) in [
        ("kalnor_befehl", gemeinsam::kalnor_befehl()),
        ("kalnor_befehl_leer", gemeinsam::kalnor_befehl_leer()),
    ] {
        let ordner = tempfile::tempdir().expect("Tempdir");
        let (aufrufe, server) = quota_mit_falle(ordner.path(), befehl, false);
        assert_eq!(
            aufrufe, 0,
            "{name}: kalnor quota hat codex aus dem PATH gestartet"
        );
        assert_eq!(
            server,
            [gemeinsam::KEIN_LOKALER_SERVER],
            "{name}: kalnor quota hat andere lokale Server abgefragt"
        );
    }
}

#[test]
fn schluesselvariablen_werden_generisch_erkannt() {
    for name in [
        "OPENROUTER_API_KEY",
        "KALNOR_ANTHROPIC_API_KEY",
        "DEEPSEEK_API_KEY",
    ] {
        assert!(gemeinsam::ist_schluesselvariable(name), "{name}");
    }
    for name in ["PATH", "HOME", "KALNOR_CONFIG", "API_KEY_DATEI"] {
        assert!(!gemeinsam::ist_schluesselvariable(name), "{name}");
    }
    assert!(gemeinsam::NICHT_VERERBT.contains(&"KALNOR_ANTHROPIC_API_KEY"));
}
