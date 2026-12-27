#![cfg(windows)]

mod gemeinsam;

use std::fs;
use std::process::{Output, Stdio};

fn statusline(eingabe: &[u8]) -> Output {
    let test = tempfile::tempdir().unwrap();
    let quelle = test.path().join("status.json");
    let daten = test.path().join("daten");
    fs::write(&quelle, eingabe).unwrap();
    let ausgabe = gemeinsam::kalnor_befehl_leer()
        .current_dir(test.path())
        .env("USERPROFILE", test.path())
        .env("KALNOR_DATA", &daten)
        .arg("statusline")
        .stdin(Stdio::from(fs::File::open(&quelle).unwrap()))
        .output()
        .unwrap();
    assert_eq!(ausgabe.status.code(), Some(0));
    assert!(ausgabe.stderr.is_empty());
    assert!(!daten.exists());
    assert_eq!(fs::read(&quelle).unwrap(), eingabe);
    assert_eq!(fs::read_dir(test.path()).unwrap().count(), 1);
    ausgabe
}

#[test]
fn zeigt_modell_und_quoten_mit_sicherer_einzeiliger_ausgabe() {
    let eingabe = serde_json::json!({
        "model": {"display_name": "Modell \u{1f984}\u{1b}[31m\nZeile"},
        "rate_limits": {
            "five_hour": {"used_percentage": 19.6},
            "seven_day": {"used_percentage": 100},
        },
        "ignored": "synthetischer-privater-wert"
    });
    let ausgabe = statusline(eingabe.to_string().as_bytes());
    assert_eq!(
        String::from_utf8(ausgabe.stdout).unwrap().trim_end(),
        "Modell \u{1f984}\\nZeile | 5 h 20 % | Woche 100 %"
    );
}

#[test]
fn ungueltige_eingabe_und_rate_limits_fallen_sicher_zurueck() {
    for eingabe in [
        &b"{"[..],
        &b"\xff"[..],
        &b""[..],
        br#"{"model":{"display_name":21},"rate_limits":{"five_hour":{"used_percentage":-1},"seven_day":{"used_percentage":"80"}}}"#,
    ] {
        assert_eq!(
            String::from_utf8(statusline(eingabe).stdout).unwrap().trim_end(),
            "Claude"
        );
    }
}

#[test]
fn prueft_bytes_knapp_unter_auf_und_ueber_dem_limit() {
    let grenze = 1024 * 1024;
    let mut eingabe = "{\"model\":{\"display_name\":\"Modell \u{1f984}\"}}"
        .as_bytes()
        .to_vec();
    for (bytes, erwartet) in [
        (grenze - 1, "Modell \u{1f984}"),
        (grenze, "Modell \u{1f984}"),
        (grenze + 1, "Claude"),
    ] {
        eingabe.resize(bytes, b' ');
        assert_eq!(
            String::from_utf8(statusline(&eingabe).stdout)
                .unwrap()
                .trim_end(),
            erwartet
        );
    }
}
