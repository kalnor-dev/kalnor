#![cfg(target_os = "linux")]

//! Absicherung: die Starter `gemeinsam::kalnor_befehl()` und `kalnor_befehl_leer()` vererben
//! keine Proxy-Variablen. ureq liest sie selbst; ohne `NO_PROXY`-Ausnahme gingen sonst auch die
//! Abfragen an die tote Loopback-Adresse (`KALNOR_LOCAL_BASE_URL`) ueber den echten Proxy.
//!
//! Die Probe laeuft in einem Kindprozess dieses Test-Binarys (`kindprobe`), dessen Umgebung
//! die Proxy-Variablen enthaelt; erst dort starten die Starter `kalnor quota`. So bleibt die
//! Umgebung des Haupttests unveraendert (`set_var` ist hier verboten).

mod gemeinsam;

use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

/// Marke fuer den Kindprozess: Art des Starters (`normal`, `leer`, `positiv`).
const MARKE: &str = "KALNOR_KEIN_PROXY_PROBE";

/// Proxy-Variable (`HTTP_PROXY`, `https_proxy`, ...), aber keine Ausnahme (`NO_PROXY`).
fn ist_proxy(name: &str) -> bool {
    let klein = name.to_ascii_lowercase();
    klein.ends_with("_proxy") && klein != "no_proxy"
}

/// Zahl der Verbindungen, die ein Kindprozess der Art `art` mit Proxy-Variablen in der
/// Umgebung beim Proxy auslaesst.
fn verbindungen_zum_proxy(art: &str) -> usize {
    let listener = TcpListener::bind("127.0.0.1:0").expect("Proxy-Falle binden");
    let adresse = listener.local_addr().expect("Adresse");
    let anzahl = Arc::new(AtomicUsize::new(0));
    let ende = Arc::new(AtomicBool::new(false));
    let hilfe = {
        let (anzahl, ende) = (Arc::clone(&anzahl), Arc::clone(&ende));
        thread::spawn(move || {
            // Verbindung sofort schliessen (Drop): die Abfrage scheitert schnell.
            for strom in listener.incoming() {
                if ende.load(Ordering::SeqCst) {
                    break;
                }
                if strom.is_ok() {
                    anzahl.fetch_add(1, Ordering::SeqCst);
                }
            }
        })
    };
    let proxy = format!("http://{adresse}");
    let mut kind = Command::new(std::env::current_exe().expect("Test-Binary"));
    kind.args(["--exact", "kindprobe", "--nocapture"])
        .env(MARKE, art);
    // Der Kindprozess bekommt nie Anbieter-Schluessel oder Proxy-Ausnahmen der
    // Entwicklerumgebung: sonst koennte die Positivkontrolle echte Anbieter erreichen und eine
    // Ausnahme wie NO_PROXY=127.0.0.1 die Falle umgehen.
    for name in gemeinsam::NICHT_VERERBT
        .iter()
        .chain(&["NO_PROXY", "no_proxy"])
    {
        if ist_proxy(name) {
            kind.env(name, &proxy);
        } else {
            kind.env_remove(name);
        }
    }
    let ausgabe = kind.output().expect("Kindprobe starten");
    assert!(ausgabe.status.success(), "Kindprobe {art}: {ausgabe:?}");
    ende.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(adresse);
    hilfe.join().expect("Proxy-Falle beenden");
    anzahl.load(Ordering::SeqCst)
}

/// Kindprozess: startet `kalnor quota` mit dem Starter der Art aus `MARKE`. Ohne Marke
/// (normaler Testlauf) tut er nichts.
#[test]
fn kindprobe() {
    let Ok(art) = std::env::var(MARKE) else {
        return;
    };
    let ordner = tempfile::tempdir().expect("Tempdir");
    let mut befehl = match art.as_str() {
        "leer" => gemeinsam::kalnor_befehl_leer(),
        _ => gemeinsam::kalnor_befehl(),
    };
    befehl
        .args(["quota", "--refresh", "--json"])
        .env("HOME", ordner.path().join("home"))
        .env("CODEX_HOME", ordner.path().join("home/.codex"))
        .env("KALNOR_DATA", ordner.path().join("daten"))
        .env("KALNOR_CONFIG", ordner.path().join("konfig"));
    if art == "positiv" {
        // Positivkontrolle: die Proxy-Variablen des Kindprozesses wieder an kalnor reichen.
        // Nur die Proxy-Variablen, nie die Schluessel aus NICHT_VERERBT.
        for name in gemeinsam::NICHT_VERERBT.iter().filter(|n| ist_proxy(n)) {
            if let Some(wert) = std::env::var_os(name) {
                befehl.env(name, wert);
            }
        }
    }
    let ausgabe = befehl.output().expect("kalnor quota starten");
    assert!(ausgabe.status.success(), "kalnor quota: {ausgabe:?}");
}

#[test]
fn starter_vererben_keine_proxy_variablen() {
    assert!(
        verbindungen_zum_proxy("positiv") > 0,
        "Positivkontrolle: mit Proxy-Variablen muss die Falle Verbindungen sehen (Probe ist blind)"
    );
    for art in ["normal", "leer"] {
        assert_eq!(
            verbindungen_zum_proxy(art),
            0,
            "Starter {art}: kalnor quota hat den Proxy der Umgebung benutzt"
        );
    }
}
