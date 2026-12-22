#![cfg(target_os = "linux")]

//! Einstellungs-Assistent P3: sicheres Schreiben, Plan, Verlauf, Zuruecknehmen.
//!
//! Alles gegen temporaere Konfigurations- und Datenordner und Fake-HTTP-Server auf Loopback;
//! nie gegen `~/.config/kalnor` oder `~/.local/state/kalnor`, nie gegen echte Server.

mod gemeinsam;
mod portvergabe;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use gemeinsam::FakeHttp;
use serde_json::Value;

const GEHEIM: &str = "kalnor-test-geheim-7f3a";

struct U {
    _t: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    home: PathBuf,
}

fn umfeld() -> U {
    let t = tempfile::tempdir().expect("Tempdir");
    let w = fs::canonicalize(t.path()).expect("kanonisch");
    let home = w.join("home");
    let konfig = w.join("konfig");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&konfig).unwrap();
    U {
        daten: w.join("daten"),
        konfig,
        home,
        _t: t,
    }
}

fn debug_haken() -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    eprintln!("Release-Build: Debug-Haken fehlen, Test uebersprungen");
    false
}

impl U {
    fn befehl(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut b = gemeinsam::kalnor_befehl();
        b.args(args)
            .env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home)
            .env("KALNOR_CLAUDE_BIN", "/nonexistent/kalnor-kein-claude")
            .env("KALNOR_NVIDIA_SMI", "/nicht/da")
            // Leer heisst nicht gesetzt; keine echten Server auf dem Rechner einlesen.
            .env("KALNOR_LOCAL_BASE_URL", "")
            .env("KALNOR_LOCAL_ERKENNUNG", "none")
            .stdin(Stdio::null());
        for (k, v) in env {
            b.env(k, v);
        }
        b
    }

    fn lauf(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.befehl(args, env).output().expect("kalnor")
    }

    fn settings(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut a = vec!["settings"];
        a.extend_from_slice(args);
        self.lauf(&a, env)
    }

    fn json(&self, args: &[&str], env: &[(&str, &str)]) -> Value {
        let o = self.settings(args, env);
        assert!(o.status.success(), "{}", text(&o));
        serde_json::from_slice(&o.stdout).expect("JSON")
    }

    fn datei(&self) -> PathBuf {
        self.konfig.join("local-servers.json")
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        fs::read(self.datei()).ok()
    }

    fn setze(&self, namen: &[(&str, u16)]) {
        let server: Vec<String> = namen
            .iter()
            .map(|(n, p)| {
                format!(r#"{{"name":"{n}","kind":"ollama","base_url":"http://127.0.0.1:{p}/v1"}}"#)
            })
            .collect();
        fs::write(
            self.datei(),
            format!(r#"{{"version":1,"servers":[{}]}}"#, server.join(",")),
        )
        .unwrap();
    }

    fn server_namen(&self) -> Vec<String> {
        let w: Value = serde_json::from_slice(&self.bytes().expect("Datei")).unwrap();
        w["servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn verlauf(&self) -> Vec<Value> {
        let j = self.json(&["history", "--json"], &[]);
        j["history"].as_array().unwrap().clone()
    }

    fn add(&self, name: &str, port: u16, extra: &[&str]) -> Output {
        let url = format!("http://127.0.0.1:{port}");
        let mut a = vec!["local", "add", name, "--kind", "ollama", "--url", &url];
        a.extend_from_slice(extra);
        self.lauf(&a, &[])
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn modus(p: &Path) -> u32 {
    fs::metadata(p).unwrap().mode() & 0o777
}

fn abbild(wurzel: &Path) -> BTreeMap<String, Vec<u8>> {
    fn gehe(w: &Path, d: &Path, aus: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(liste) = fs::read_dir(d) else { return };
        for e in liste.flatten() {
            let p = e.path();
            if p.is_dir() {
                gehe(w, &p, aus);
            } else {
                aus.insert(
                    p.strip_prefix(w).unwrap().to_string_lossy().into_owned(),
                    fs::read(&p).unwrap_or_default(),
                );
            }
        }
    }
    let mut aus = BTreeMap::new();
    gehe(wurzel, wurzel, &mut aus);
    aus
}

fn fake_ollama() -> FakeHttp {
    FakeHttp::starten(vec![("/api/tags", 200, r#"{"models":[{"name":"m:1"}]}"#)])
}

fn fake_lmstudio() -> FakeHttp {
    FakeHttp::starten(vec![("/v1/models", 200, r#"{"data":[{"id":"x.gguf"}]}"#)])
}

fn erkennung(ollama: &FakeHttp, lm: &FakeHttp) -> String {
    format!(
        "ollama:ollama:{},lmstudio:lmstudio:{}",
        ollama.port, lm.port
    )
}

fn plan_id(plan: &Value) -> String {
    plan["plan_id"].as_str().unwrap().to_owned()
}

// ---------------------------------------------------------------------------
// Startliste und Plan

#[test]
fn adopt_legt_die_startliste_mit_vorschau_an_und_verbraucht_den_plan() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let env = [("KALNOR_LOCAL_ERKENNUNG", erkennung(&o, &l))];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    // Ohne Terminal und ohne --yes oder --json: Exit 2, bevor etwas gerechnet oder abgelegt wird.
    let aus = u.settings(&["adopt"], &env);
    assert_eq!(aus.status.code(), Some(2), "{}", text(&aus));
    assert!(!u.daten.exists() && u.bytes().is_none());
    assert!(stderr(&aus).contains("--yes") && stderr(&aus).contains("--json"));
    // --json: nur der Plan, nichts geschrieben.
    let plan = u.json(&["adopt", "--json"], &env);
    assert_eq!(plan["kind"], "adopt");
    assert_eq!(plan["file"], "local-servers.json");
    let namen: Vec<&str> = plan["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["server"].as_str().unwrap())
        .collect();
    assert_eq!(namen, ["ollama", "lmstudio"], "{plan}");
    assert!(
        plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"ends_autodetect".into())
    );
    assert!(plan["base"]["sha256"].is_null());
    assert!(u.bytes().is_none(), "Plan darf nichts schreiben");
    // JSON enthaelt nie Pfade.
    let roh = plan.to_string();
    assert!(!roh.contains(u.konfig.to_str().unwrap()) && !roh.contains(u.daten.to_str().unwrap()));
    let id = plan_id(&plan);
    let ablage = u.daten.join("settings/plans").join(format!("{id}.json"));
    assert_eq!(modus(&ablage), 0o600);
    assert_eq!(modus(&u.daten.join("settings/plans")), 0o700);
    // Falscher Hash: plan_mismatch, nichts geschrieben.
    let falsch = "0".repeat(64);
    let aus = u.settings(&["apply", &id, "--sha256", &falsch, "--yes"], &env);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(
        stderr(&aus).contains("passt nicht zur Anzeige"),
        "{}",
        text(&aus)
    );
    assert!(u.bytes().is_none());
    // Mit dem Hash des Plans wird genau dieser Plan geschrieben.
    let hash = plan["plan_sha256"].as_str().unwrap();
    let aus = u.settings(&["apply", &id, "--sha256", hash, "--yes"], &env);
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    assert_eq!(u.server_names_sorted(), ["lmstudio", "ollama"]);
    assert_eq!(modus(&u.datei()), 0o600);
    assert_eq!(modus(&u.daten.join("settings")), 0o700);
    assert_eq!(modus(&u.daten.join("settings/backups")), 0o700);
    assert_eq!(modus(&u.daten.join("settings/history.jsonl")), 0o600);
    assert_eq!(
        modus(&u.daten.join("settings/backups/c-0001.after.json")),
        0o600
    );
    assert!(!u.daten.join("settings/backups/c-0001.before.json").exists());
    assert!(!ablage.exists(), "Plan wird verbraucht");
    assert_eq!(
        fs::read_dir(u.daten.join("settings/pending"))
            .unwrap()
            .count(),
        0
    );
    let v = u.verlauf();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0]["kind"], "adopt");
    assert_eq!(v[0]["origin"], "cli");
    assert_eq!(v[0]["can_undo"], true);
    assert_eq!(v[0]["recovery"], "none");
    // Zweites Uebernehmen: der Plan ist weg.
    let aus = u.settings(&["apply", &id, "--yes"], &env);
    assert_eq!(aus.status.code(), Some(1));
    assert!(
        stderr(&aus).contains("nicht mehr vorhanden"),
        "{}",
        text(&aus)
    );
}

impl U {
    fn server_names_sorted(&self) -> Vec<String> {
        let mut n = self.server_namen();
        n.sort();
        n
    }
}

#[test]
fn local_add_ohne_datei_zeigt_die_startliste_und_traegt_alle_erkannten_ein() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [("KALNOR_LOCAL_ERKENNUNG", e.as_str())];
    let url = "http://127.0.0.1:9";
    let args = ["local", "add", "x", "--kind", "ollama", "--url", url];
    let aus = u.lauf(&args, &env);
    assert_eq!(aus.status.code(), Some(2), "{}", text(&aus));
    assert!(u.bytes().is_none() && !u.daten.exists());
    let mut mit_yes = args.to_vec();
    mit_yes.push("--yes");
    let aus = u.lauf(&mit_yes, &env);
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    let t = text(&aus);
    assert!(
        t.contains("Serverliste an") && t.contains("automatische Erkennung endet"),
        "{t}"
    );
    assert_eq!(u.server_names_sorted(), ["lmstudio", "ollama", "x"]);
}

#[test]
fn server_auf_dem_port_eines_anderen_benutzers_kommt_nicht_in_die_startliste() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let proc = u.home.join("proc");
    fs::create_dir_all(&proc).unwrap();
    fs::write(
        proc.join("tcp"),
        format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:{:04X} 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1999        0 1 1 0 100 0 0 10 0\n",
            l.port
        ),
    )
    .unwrap();
    fs::write(proc.join("tcp6"), "header\n").unwrap();
    let e = erkennung(&o, &l);
    let env = [
        ("KALNOR_LOCAL_ERKENNUNG", e.as_str()),
        ("KALNOR_PROC_NET", proc.to_str().unwrap()),
    ];
    let plan = u.json(&["adopt", "--json"], &env);
    let namen: Vec<&str> = plan["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["server"].as_str().unwrap())
        .collect();
    assert_eq!(namen, ["ollama"], "{plan}");
    let unv = plan["unchanged"].as_array().unwrap();
    assert_eq!(unv.len(), 1);
    assert_eq!(unv[0]["code"], "port_owner_other");
}

#[test]
fn abweichender_stand_ergibt_config_changed_mit_exit_6_und_laesst_die_datei_unberuehrt() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [("KALNOR_LOCAL_ERKENNUNG", e.as_str())];
    let tot = portvergabe::freier_port();
    u.setze(&[("a", tot)]);
    let plan = u.json(&["adopt", "--json"], &env);
    assert_eq!(plan["changes"].as_array().unwrap().len(), 2);
    assert!(
        !plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"ends_autodetect".into())
    );
    // Zwischen Vorschau und Uebernehmen aendert jemand die Datei von Hand.
    u.setze(&[("a", tot), ("b", tot)]);
    let nachher = u.bytes().unwrap();
    let aus = u.settings(&["apply", &plan_id(&plan), "--yes"], &env);
    assert_eq!(aus.status.code(), Some(6), "{}", text(&aus));
    assert!(stderr(&aus).contains("seit der Vorschau geändert"));
    assert_eq!(u.bytes().unwrap(), nachher);
    assert!(!u.daten.join("settings/history.jsonl").exists());
}

#[test]
fn handaenderung_vor_dem_planen_wird_als_foreign_change_seen_gemeldet() {
    let u = umfeld();
    let tot = portvergabe::freier_port();
    u.setze(&[("a", tot)]);
    assert!(u.add("b", tot, &[]).status.success());
    // Handaenderung nach dem letzten Verlaufseintrag; die Sicherung bewahrt die Handfassung.
    u.setze(&[("a", tot), ("b", tot), ("c", tot)]);
    let plan = u.json(&["undo", "--json"], &[]);
    let flags = plan["flags"].as_array().unwrap();
    assert!(flags.contains(&"foreign_change_seen".into()), "{plan}");
    assert!(flags.contains(&"later_changes".into()), "{plan}");
}

// ---------------------------------------------------------------------------
// Sperre, Ziel, Sicherungen

#[test]
fn parallele_add_verlieren_keinen_eintrag_und_haben_eindeutige_kennungen() {
    let u = umfeld();
    u.setze(&[]);
    let kinder: Vec<_> = (0..6)
        .map(|i| {
            u.befehl(
                &[
                    "local",
                    "add",
                    &format!("p{i}"),
                    "--kind",
                    "ollama",
                    "--url",
                    "http://127.0.0.1:9",
                ],
                &[],
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
        })
        .collect();
    for mut k in kinder {
        assert!(k.wait().unwrap().success());
    }
    assert_eq!(u.server_names_sorted().len(), 6);
    let v = u.verlauf();
    assert_eq!(v.len(), 6);
    let mut ids: Vec<&str> = v.iter().map(|z| z["change_id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 6);
}

#[test]
fn belegte_sperre_ergibt_lock_busy_mit_exit_5() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let sperre = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(u.konfig.join("local-servers.json.lock"))
        .unwrap();
    rustix::fs::flock(
        &sperre,
        rustix::fs::FlockOperation::NonBlockingLockExclusive,
    )
    .unwrap();
    let vorher = u.bytes().unwrap();
    // Mit der Frist aus dem Debug-Haken wird der Test schnell; ohne ihn sind es 5 s.
    let aus = u
        .befehl(
            &[
                "local",
                "add",
                "x",
                "--kind",
                "ollama",
                "--url",
                "http://127.0.0.1:9",
            ],
            &[("KALNOR_SCHREIBER_FRIST_MS", "200")],
        )
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(5), "{}", text(&aus));
    assert!(stderr(&aus).contains("ein anderer Vorgang"));
    assert_eq!(u.bytes().unwrap(), vorher);
}

#[test]
fn verweis_als_ziel_wird_nicht_beschrieben_und_offene_rechte_werden_zurueckgesetzt() {
    let u = umfeld();
    let echt = u.home.join("echt.json");
    fs::write(&echt, r#"{"version":1,"servers":[]}"#).unwrap();
    std::os::unix::fs::symlink(&echt, u.datei()).unwrap();
    let aus = u.add("x", 9, &[]);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(stderr(&aus).contains("Verweis"), "{}", text(&aus));
    assert!(
        fs::symlink_metadata(u.datei())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&echt).unwrap(),
        r#"{"version":1,"servers":[]}"#
    );
    fs::remove_file(u.datei()).unwrap();
    u.setze(&[]);
    // Zu offene Rechte setzt schon der Start von kalnor zurueck (`rechte.rs`); ein fremder
    // Besitzer (`config_unsafe`) laesst sich ohne zweites Benutzerkonto nicht nachstellen.
    fs::set_permissions(&u.konfig, fs::Permissions::from_mode(0o777)).unwrap();
    let aus = u.add("x", 9, &[]);
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    assert_eq!(modus(&u.konfig) & 0o077, 0, "Nur-Besitzer");
}

#[test]
fn nicht_beschreibbarer_sicherungsordner_ergibt_backup_failed_und_nichts_geaendert() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let sicherungen = u.daten.join("settings/backups");
    fs::create_dir_all(&sicherungen).unwrap();
    fs::set_permissions(&sicherungen, fs::Permissions::from_mode(0o500)).unwrap();
    let vorher = u.bytes().unwrap();
    let aus = u.add("x", 9, &[]);
    fs::set_permissions(&sicherungen, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(stderr(&aus).contains("Sicherung fehlgeschlagen, nichts geändert"));
    assert_eq!(u.bytes().unwrap(), vorher);
    assert!(!u.daten.join("settings/history.jsonl").exists());
}

// ---------------------------------------------------------------------------
// Ausfall an jeder Schreibgrenze

fn haken(punkt: &str) -> [(&'static str, String); 1] {
    [("KALNOR_SCHREIBER_HAKEN", punkt.to_owned())]
}

fn mit<'a>(env: &'a [(&'static str, String)]) -> Vec<(&'a str, &'a str)> {
    env.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

fn pending(u: &U) -> usize {
    fs::read_dir(u.daten.join("settings/pending"))
        .map(|d| d.count())
        .unwrap_or(0)
}

#[test]
fn fehler_vor_dem_commit_laesst_die_datei_bytegleich() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let vorher = u.bytes().unwrap();
    for punkt in ["backup", "pending", "temp"] {
        let env = haken(&format!("fehler:{punkt}"));
        let aus = u
            .befehl(
                &[
                    "local",
                    "add",
                    "x",
                    "--kind",
                    "ollama",
                    "--url",
                    "http://127.0.0.1:9",
                ],
                &mit(&env),
            )
            .output()
            .unwrap();
        assert_eq!(aus.status.code(), Some(1), "{punkt}: {}", text(&aus));
        assert!(
            stderr(&aus).contains("nichts geändert"),
            "{punkt}: {}",
            text(&aus)
        );
        assert_eq!(u.bytes().unwrap(), vorher, "{punkt}");
        assert_eq!(pending(&u), 0, "{punkt}");
        let temp: Vec<_> = fs::read_dir(&u.konfig)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(temp.is_empty(), "{punkt}: Temp-Datei bleibt liegen");
    }
    assert!(u.verlauf().is_empty());
}

#[test]
fn absturz_vor_dem_commit_wird_beim_naechsten_zugriff_bereinigt() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let vorher = u.bytes().unwrap();
    let env = haken("absturz:pending");
    let aus = u
        .befehl(
            &[
                "local",
                "add",
                "x",
                "--kind",
                "ollama",
                "--url",
                "http://127.0.0.1:9",
            ],
            &mit(&env),
        )
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(86), "{}", text(&aus));
    assert_eq!(u.bytes().unwrap(), vorher);
    assert_eq!(pending(&u), 1);
    // Lesen aendert nichts.
    assert!(u.verlauf().is_empty());
    assert_eq!(pending(&u), 1);
    assert!(u.add("y", 9, &[]).status.success());
    assert_eq!(pending(&u), 0);
    let v = u.verlauf();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0]["fields"], serde_json::json!(["y"]));
    assert_eq!(u.server_namen(), ["y"]);
}

#[test]
fn absturz_nach_dem_commit_wird_als_committed_nachgetragen() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let env = haken("absturz:rename");
    let aus = u
        .befehl(
            &[
                "local",
                "add",
                "x",
                "--kind",
                "ollama",
                "--url",
                "http://127.0.0.1:9",
            ],
            &mit(&env),
        )
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(86), "{}", text(&aus));
    assert_eq!(u.server_namen(), ["x"], "Commit ist erfolgt");
    assert!(u.verlauf().is_empty(), "Lesen holt nichts nach");
    assert!(u.add("y", 9, &[]).status.success());
    let v = u.verlauf();
    assert_eq!(v.len(), 2, "{v:?}");
    // Neueste zuerst: c-0002 ist das normale Add, c-0001 die nachgetragene Zeile.
    assert_eq!(v[1]["change_id"], "c-0001");
    assert_eq!(v[1]["recovery"], "committed");
    assert_eq!(v[1]["can_undo"], true);
    assert_eq!(v[0]["recovery"], "none");
    assert_eq!(pending(&u), 0);
    let mut namen = u.server_namen();
    namen.sort();
    assert_eq!(namen, ["x", "y"]);
}

#[test]
fn fehler_nach_dem_commit_meldet_uebernommen_mit_followup_failed() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    for punkt in ["rename", "verlauf"] {
        let env = haken(&format!("fehler:{punkt}"));
        let name = format!("n-{punkt}");
        let aus = u
            .befehl(
                &[
                    "local",
                    "add",
                    &name,
                    "--kind",
                    "ollama",
                    "--url",
                    "http://127.0.0.1:9",
                ],
                &mit(&env),
            )
            .output()
            .unwrap();
        // Die Aenderung ist uebernommen; die CLI meldet Erfolg.
        assert_eq!(aus.status.code(), Some(0), "{punkt}: {}", text(&aus));
        assert!(
            stderr(&aus).contains("Nachbereitung fehlgeschlagen"),
            "{}",
            text(&aus)
        );
        assert!(u.server_namen().contains(&name));
    }
    assert!(u.add("z", 9, &[]).status.success());
    let v = u.verlauf();
    assert_eq!(v.len(), 3, "{v:?}");
    assert!(v.iter().filter(|z| z["recovery"] == "committed").count() == 2);
    assert_eq!(pending(&u), 0);
}

#[test]
fn transaktion_mit_fremdem_hash_wird_als_recovered_unknown_nachgetragen() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let env = haken("absturz:pending");
    let aus = u
        .befehl(
            &[
                "local",
                "add",
                "x",
                "--kind",
                "ollama",
                "--url",
                "http://127.0.0.1:9",
            ],
            &mit(&env),
        )
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(86));
    // Danach aendert jemand die Datei von Hand: weder vorher noch nachher.
    let tot = portvergabe::freier_port();
    u.setze(&[("hand", tot)]);
    assert!(u.add("y", 9, &[]).status.success());
    let v = u.verlauf();
    assert_eq!(v.len(), 2, "{v:?}");
    let alt = v.iter().find(|z| z["change_id"] == "c-0001").unwrap();
    assert_eq!(alt["recovery"], "unknown");
    assert_eq!(alt["can_undo"], false);
    assert_eq!(alt["reason"], "recovered_unknown");
    // Die Sicherungen bleiben, aber zurueck nimmt man das nicht.
    let aus = u.settings(&["undo", "c-0001", "--json"], &[]);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
}

#[test]
fn verwaiste_sicherung_blockiert_die_naechste_kennung_nicht() {
    let u = umfeld();
    u.setze(&[]);
    let ordner = u.daten.join("settings/backups");
    fs::create_dir_all(&ordner).unwrap();
    fs::write(ordner.join("c-0007.before.json"), "{}").unwrap();
    assert!(u.add("x", 9, &[]).status.success());
    let v = u.verlauf();
    assert_eq!(v[0]["change_id"], "c-0008");
}

// ---------------------------------------------------------------------------
// Zuruecknehmen

#[test]
fn zuruecknehmen_stellt_den_alten_inhalt_bytegleich_her() {
    let u = umfeld();
    // Handformatiert: Tabs, eigene Schluesselreihenfolge, Leerzeilen.
    let original = "{\n\t\"servers\": [\n\n\t\t{ \"base_url\": \"http://127.0.0.1:9/v1\", \"kind\": \"ollama\", \"name\": \"a\" }\n\t],\n\t\"version\": 1\n}\n";
    fs::write(u.datei(), original).unwrap();
    assert!(u.add("b", 9, &[]).status.success());
    let nach_add = u.bytes().unwrap();
    assert_ne!(nach_add, original.as_bytes(), "Add formatiert neu");
    let aus = u.settings(&["undo", "--yes"], &[]);
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    assert_eq!(u.bytes().unwrap(), original.as_bytes());
    // Das Zuruecknehmen ist selbst ein Eintrag; es zurueckzunehmen stellt den Stand nach dem Add her.
    let aus = u.settings(&["undo", "--yes"], &[]);
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    assert_eq!(u.bytes().unwrap(), nach_add);
    let v = u.verlauf();
    assert_eq!(v.len(), 3);
    assert_eq!(v[0]["kind"], "undo");
    assert_eq!(v[0]["undoes"], "c-0002");
}

fn undo_auf_datei_fehlt(u: &U) {
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [("KALNOR_LOCAL_ERKENNUNG", e.as_str())];
    let plan = u.json(&["adopt", "--json"], &env);
    let aus = u.settings(&["apply", &plan_id(&plan), "--yes"], &env);
    assert!(aus.status.success(), "{}", text(&aus));
    assert!(u.bytes().is_some());
    let vorschau = u.json(&["undo", "--json"], &env);
    assert!(vorschau["target_sha256"].is_null(), "{vorschau}");
    assert!(
        vorschau["flags"]
            .as_array()
            .unwrap()
            .contains(&"starts_autodetect".into())
    );
    let aus = u.settings(&["apply", &plan_id(&vorschau), "--yes"], &env);
    assert!(aus.status.success(), "{}", text(&aus));
    assert!(u.bytes().is_none(), "Datei ist entfernt");
    let j = u.json(&["--json"], &env);
    let lokal = j["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "local")
        .unwrap();
    assert_eq!(lokal["list_mode"], "detected");
    let v = u.verlauf();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0]["kind"], "undo");
    // Wiederholen: das Zuruecknehmen zuruecknehmen stellt die Datei wieder her.
    let aus = u.settings(&["undo", "--yes"], &env);
    assert!(aus.status.success(), "{}", text(&aus));
    assert_eq!(u.server_names_sorted(), ["lmstudio", "ollama"]);
}

#[test]
fn zuruecknehmen_auf_datei_fehlt_schaltet_die_erkennung_wieder_ein() {
    undo_auf_datei_fehlt(&umfeld());
}

#[test]
fn zuruecknehmen_auf_datei_fehlt_mit_datenordner_auf_anderem_dateisystem() {
    let shm = Path::new("/dev/shm");
    let dev_shm_ok = shm.is_dir()
        && fs::metadata(shm).map(|m| m.dev()).ok()
            != fs::metadata(std::env::temp_dir()).map(|m| m.dev()).ok();
    if !dev_shm_ok {
        eprintln!("/dev/shm fehlt oder liegt auf demselben Dateisystem, Test uebersprungen");
        return;
    }
    let mut u = umfeld();
    let daten = tempfile::tempdir_in(shm).unwrap();
    u.daten = daten.path().join("daten");
    undo_auf_datei_fehlt(&u);
}

#[test]
fn nach_mehr_als_20_aenderungen_ist_die_aelteste_nicht_mehr_zuruecknehmbar() {
    let u = umfeld();
    u.setze(&[]);
    for i in 1..=22 {
        let aus = u.add(&format!("s{i}"), 9, &[]);
        assert!(aus.status.success(), "{i}: {}", text(&aus));
    }
    let aus = u.settings(&["undo", "c-0001", "--yes"], &[]);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(
        stderr(&aus).contains("nicht mehr zurücknehmbar"),
        "{}",
        text(&aus)
    );
    let v = u.verlauf();
    assert_eq!(v.len(), 22);
    let neueste = &v[0];
    assert_eq!(neueste["change_id"], "c-0022");
    assert_eq!(neueste["can_undo"], true);
    let aelteste = v.last().unwrap();
    assert_eq!(aelteste["change_id"], "c-0001");
    assert_eq!(aelteste["can_undo"], false);
    assert_eq!(aelteste["can_view"], false);
    assert_eq!(aelteste["reason"], "backup_pruned");
    assert_eq!(
        u.settings(&["history", "show", "c-0001"], &[])
            .status
            .code(),
        Some(1)
    );
    // Ansehen zeigt vorher und nachher auch nach einer Handaenderung.
    u.setze(&[("hand", 9)]);
    let j = u.json(&["history", "show", "c-0022", "--json"], &[]);
    let c = j["changes"].as_array().unwrap();
    assert_eq!(c.len(), 1, "{j}");
    assert_eq!(c[0]["server"], "s22");
    assert_eq!(c[0]["op"], "add");
}

#[test]
fn ungueltige_datei_wird_nie_ueberschrieben_und_undo_stellt_die_letzte_gueltige_her() {
    let u = umfeld();
    u.setze(&[]);
    assert!(u.add("x", 9, &[]).status.success());
    let gueltig = u.bytes().unwrap();
    let kaputt = b"{ das ist kein JSON";
    fs::write(u.datei(), kaputt).unwrap();
    let aus = u.settings(&["adopt", "--json"], &[]);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(stderr(&aus).contains("ungültig"));
    let aus = u.add("y", 9, &[]);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert_eq!(fs::read(u.datei()).unwrap(), kaputt);
    // Die Uebersicht bietet den Weg an, die CLI fuehrt ihn aus.
    let plan = u.json(&["undo", "--json"], &[]);
    assert_eq!(plan["warnings"][0]["code"], "config_invalid", "{plan}");
    let aus = u.settings(&["undo", "--yes"], &[]);
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    assert_eq!(u.bytes().unwrap(), gueltig);
}

#[test]
fn gesetzte_umgebungsersetzung_sperrt_plaene_und_schreiben() {
    let u = umfeld();
    u.setze(&[]);
    let vorher = u.bytes().unwrap();
    let env = [("KALNOR_LOCAL_BASE_URL", "http://127.0.0.1:9/v1")];
    let aus = u.settings(&["adopt", "--json"], &env);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(
        stderr(&aus).contains("Umgebungsvariable ersetzt"),
        "{}",
        text(&aus)
    );
    let aus = u.lauf(
        &[
            "local",
            "add",
            "x",
            "--kind",
            "ollama",
            "--url",
            "http://127.0.0.1:9",
        ],
        &env,
    );
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert_eq!(u.bytes().unwrap(), vorher);
    let j = u.json(&["--json"], &env);
    let lokal = j["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "local")
        .unwrap()
        .clone();
    assert_eq!(lokal["list_mode"], "env");
}

// ---------------------------------------------------------------------------
// Plan: Ablauf, Austausch

fn plan_datei(u: &U, id: &str) -> PathBuf {
    u.daten.join("settings/plans").join(format!("{id}.json"))
}

#[test]
fn abgelaufener_und_ausgetauschter_plan_werden_abgewiesen() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [("KALNOR_LOCAL_ERKENNUNG", e.as_str())];
    let plan = u.json(&["adopt", "--json"], &env);
    let id = plan_id(&plan);
    let pfad = plan_datei(&u, &id);
    let original = fs::read_to_string(&pfad).unwrap();
    // Abgelaufen.
    let mut w: Value = serde_json::from_str(&original).unwrap();
    w["expires"] = 1.into();
    fs::write(&pfad, w.to_string()).unwrap();
    let aus = u.settings(&["apply", &id, "--yes"], &env);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(stderr(&aus).contains("abgelaufen"), "{}", text(&aus));
    assert!(u.bytes().is_none());
    // Ausgetauscht: eine Aenderung wurde in der Ablage veraendert, der Hash nicht.
    let mut w: Value = serde_json::from_str(&original).unwrap();
    w["changes"][0]["new"]["base_url"] = "http://127.0.0.1:1/v1".into();
    fs::write(&pfad, w.to_string()).unwrap();
    let aus = u.settings(&["apply", &id, "--yes"], &env);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(
        stderr(&aus).contains("passt nicht zur Anzeige"),
        "{}",
        text(&aus)
    );
    assert!(u.bytes().is_none());
    // Kennung mit Pfadanteil.
    let aus = u.settings(&["apply", "../../etc/passwd", "--yes"], &env);
    assert_eq!(aus.status.code(), Some(1));
}

#[test]
fn der_gezeigte_plan_wird_geschrieben_auch_wenn_sich_die_erkennung_aendert() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let plan = u.json(
        &["adopt", "--json"],
        &[("KALNOR_LOCAL_ERKENNUNG", e.as_str())],
    );
    // Beim Uebernehmen sieht die Erkennung nichts mehr; trotzdem steht genau der Plan in der Datei.
    let aus = u.settings(
        &["apply", &plan_id(&plan), "--yes"],
        &[("KALNOR_LOCAL_ERKENNUNG", "none")],
    );
    assert_eq!(aus.status.code(), Some(0), "{}", text(&aus));
    assert_eq!(u.server_names_sorted(), ["lmstudio", "ollama"]);
}

#[test]
fn nichts_zu_uebernehmen_ergibt_keinen_plan() {
    let u = umfeld();
    let aus = u.settings(&["adopt", "--json"], &[]);
    assert_eq!(aus.status.code(), Some(1), "{}", text(&aus));
    assert!(stderr(&aus).contains("nichts zu ändern"));
    assert!(u.bytes().is_none());
}

#[test]
fn doppelter_name_ist_ein_bedienfehler_ohne_replace_und_die_datei_bleibt() {
    let u = umfeld();
    u.setze(&[("a", 9)]);
    let vorher = u.bytes().unwrap();
    let aus = u.add("a", 10, &[]);
    assert_eq!(aus.status.code(), Some(2), "{}", text(&aus));
    assert!(stderr(&aus).contains("--replace"));
    assert_eq!(u.bytes().unwrap(), vorher);
    assert!(u.verlauf().is_empty());
    let aus = u.add("a", 10, &["--replace"]);
    assert!(aus.status.success(), "{}", text(&aus));
    assert_eq!(u.verlauf().len(), 1);
}

// ---------------------------------------------------------------------------
// Geheimnisse, Nebenwirkungen

fn alle_dateien(wurzel: &Path) -> String {
    abbild(wurzel)
        .into_values()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn kein_schluessel_in_ausgaben_plaenen_sicherungen_oder_verlauf() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [
        ("KALNOR_LOCAL_ERKENNUNG", e.as_str()),
        ("DEEPSEEK_API_KEY", GEHEIM),
        ("KIMI_API_KEY", GEHEIM),
        ("OPENAI_API_KEY", GEHEIM),
    ];
    let mut ausgaben = String::new();
    let mut lauf = |args: &[&str]| {
        let o = u.settings(args, &env);
        ausgaben.push_str(&text(&o));
        o
    };
    let plan: Value = serde_json::from_slice(&lauf(&["adopt", "--json"]).stdout).unwrap();
    let id = plan_id(&plan);
    lauf(&["apply", &id, "--yes"]);
    lauf(&["history"]);
    lauf(&["history", "--json"]);
    lauf(&["history", "show", "c-0001", "--json"]);
    lauf(&["--json"]);
    lauf(&["undo", "--json"]);
    lauf(&["undo", "--yes"]);
    assert!(!ausgaben.contains(GEHEIM), "{ausgaben}");
    assert!(!alle_dateien(&u.daten).contains(GEHEIM));
    assert!(!alle_dateien(&u.konfig).contains(GEHEIM));
}

#[test]
fn lesende_befehle_legen_nichts_an() {
    let u = umfeld();
    u.setze(&[("a", 9)]);
    let vorher = abbild(&u.konfig);
    for args in [
        &["history"][..],
        &["history", "--json"],
        &["history", "show", "c-0001"],
        &["history", "show", "c-0001", "--json"],
        &["--json"],
    ] {
        let _ = u.settings(args, &[]);
    }
    assert_eq!(abbild(&u.konfig), vorher);
    assert!(!u.daten.exists(), "Datenordner entsteht nicht");
}

#[test]
fn revisionsdokumente_im_verlauf_bestehen_den_vertrag_auch_beim_entfernen() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [("KALNOR_LOCAL_ERKENNUNG", e.as_str())];
    // Anlegen (adopt), aendern (direkt), entfernen (undo auf „Datei fehlt“), neu anlegen.
    let plan = u.json(&["adopt", "--json"], &env);
    assert!(
        u.settings(&["apply", &plan_id(&plan), "--yes"], &env)
            .status
            .success()
    );
    assert!(u.add("x", 9, &[]).status.success());
    assert!(
        u.settings(&["undo", "c-0001", "--yes"], &env)
            .status
            .success()
    );
    assert!(u.bytes().is_none());
    let plan = u.json(&["adopt", "--json"], &env);
    assert!(
        u.settings(&["apply", &plan_id(&plan), "--yes"], &env)
            .status
            .success()
    );
    let zeilen: Vec<Value> = fs::read_to_string(u.daten.join("settings/history.jsonl"))
        .unwrap()
        .lines()
        .map(|z| serde_json::from_str(z).unwrap())
        .collect();
    assert_eq!(zeilen.len(), 4);
    for z in &zeilen {
        kalnor_protokoll::vertrag::pruefe_vertrag("revision", &z["revision"])
            .unwrap_or_else(|f| panic!("{f:?}: {z}"));
    }
    assert!(zeilen[2]["revision"]["new_sha256"].is_null());
    assert_eq!(zeilen[3]["revision"]["expected_revision"], 0);
}

#[test]
fn zwei_gleichzeitige_apply_desselben_plans_uebernehmen_genau_einmal() {
    let u = umfeld();
    let (o, l) = (fake_ollama(), fake_lmstudio());
    let e = erkennung(&o, &l);
    let env = [("KALNOR_LOCAL_ERKENNUNG", e.as_str())];
    let plan = u.json(&["adopt", "--json"], &env);
    let id = plan_id(&plan);
    let kinder: Vec<_> = (0..2)
        .map(|_| {
            u.befehl(&["settings", "apply", &id, "--yes"], &env)
                .spawn()
                .unwrap()
        })
        .collect();
    let codes: Vec<Option<i32>> = kinder
        .into_iter()
        .map(|k| k.wait_with_output().unwrap().status.code())
        .collect();
    assert_eq!(
        codes.iter().filter(|c| **c == Some(0)).count(),
        1,
        "{codes:?}"
    );
    assert_eq!(u.verlauf().len(), 1);
    assert_eq!(u.server_names_sorted(), ["lmstudio", "ollama"]);
}

#[test]
fn modellpfade_erscheinen_bei_feldaenderungen_nie_in_verlauf_und_plan() {
    let u = umfeld();
    u.setze(&[]);
    let m = |modell: &str| {
        u.lauf(
            &[
                "local",
                "add",
                "m",
                "--model",
                modell,
                "--draft-model",
                "/a/geheim/d.gguf",
                "--url",
                "http://127.0.0.1:8191",
                "--replace",
            ],
            &[],
        )
    };
    assert!(m("/a/geheim/x.gguf").status.success());
    assert!(m("/a/geheim/y.gguf").status.success());
    let kurz = u.settings(&["history", "show", "c-0002", "--json"], &[]);
    let text_ausgaben = [
        text(&kurz),
        text(&u.settings(&["history", "show", "c-0002"], &[])),
        text(&u.settings(&["undo", "--json"], &[])),
    ];
    for t in &text_ausgaben {
        assert!(!t.contains("/a/geheim"), "{t}");
    }
    assert!(text_ausgaben[0].contains("y.gguf") && text_ausgaben[0].contains("x.gguf"));
    // Auch die CLI-Vorschau (Text) zeigt nur den Dateinamen.
    let aus = u.settings(&["undo", "--yes"], &[]);
    assert!(aus.status.success());
    assert!(!text(&aus).contains("/a/geheim"), "{}", text(&aus));
}

#[test]
fn aenderung_ohne_wirkung_schreibt_nichts_und_beschneidet_keine_sicherungen() {
    let u = umfeld();
    u.setze(&[]);
    assert!(u.add("a", 9, &[]).status.success());
    for _ in 0..22 {
        let aus = u.add("a", 9, &["--replace"]);
        assert!(aus.status.success(), "{}", text(&aus));
        assert!(stderr(&aus).contains("keine Änderung"), "{}", text(&aus));
    }
    assert_eq!(u.verlauf().len(), 1);
    assert!(u.daten.join("settings/backups/c-0001.before.json").exists());
}

#[test]
fn aenderung_der_datei_kurz_vor_dem_commit_ergibt_config_changed() {
    if !debug_haken() {
        return;
    }
    let u = umfeld();
    u.setze(&[]);
    let aus = u
        .befehl(
            &[
                "local",
                "add",
                "x",
                "--kind",
                "ollama",
                "--url",
                "http://127.0.0.1:9",
            ],
            &[("KALNOR_SCHREIBER_HAKEN", "fremd:vorrename")],
        )
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(6), "{}", text(&aus));
    let mut erwartet = br#"{"version":1,"servers":[]}"#.to_vec();
    erwartet.push(b' ');
    assert_eq!(u.bytes().unwrap(), erwartet, "Fremdaenderung bleibt");
    assert_eq!(pending(&u), 0);
    assert!(u.verlauf().is_empty());
}

/// Geschrieben wird nur im Schreiber: die Aufrufer enthalten kein `fs::write`/`fs::rename`.
#[test]
fn dateien_der_serverliste_schreibt_nur_der_schreiber() {
    for (name, quelle) in [
        ("lokal.rs", include_str!("../src/lokal.rs")),
        (
            "einstellungen/plan.rs",
            include_str!("../src/einstellungen/plan.rs"),
        ),
        (
            "einstellungen/befehl.rs",
            include_str!("../src/einstellungen/befehl.rs"),
        ),
        ("web/schreiben.rs", include_str!("../src/web/schreiben.rs")),
    ] {
        let produktiv = quelle.split("#[cfg(test)]").next().unwrap();
        for verboten in ["fs::write(", "fs::rename(", "File::create("] {
            assert!(!produktiv.contains(verboten), "{name}: {verboten}");
        }
    }
}

/// Kein Quelltext ausser dem Schreiber schreibt die Serverliste: `atomar_schreiben` und
/// `plan_schreiben` nur dort, und Dateien, die `local-servers.json` benennen, enthalten keine
/// Schreiboperation.
#[test]
fn nur_der_schreiber_schreibt_die_serverliste_im_ganzen_quellbaum() {
    fn dateien(d: &Path, aus: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dateien(&p, aus);
            } else if p.extension().is_some_and(|x| x == "rs") {
                aus.push(p);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut alle = Vec::new();
    dateien(&src, &mut alle);
    assert!(alle.len() > 20);
    for p in alle {
        let rel = p.strip_prefix(&src).unwrap().to_string_lossy().into_owned();
        if rel == "einstellungen/schreiber.rs" {
            continue;
        }
        let quelle = fs::read_to_string(&p).unwrap();
        let produktiv = quelle.split("#[cfg(test)]").next().unwrap();
        // Plan-Dateien legt `plan.rs` ueber den Schreiber ab; sonst darf keiner dieser Wege vorkommen.
        let verbote: &[&str] = if rel == "einstellungen/plan.rs" {
            &["schreiber::atomar_schreiben("]
        } else {
            &["schreiber::atomar_schreiben(", "plan_schreiben("]
        };
        for verboten in verbote {
            assert!(!produktiv.contains(verboten), "{rel}: {verboten}");
        }
        // Wer den Pfad der Liste bildet (nicht nur den Namen in einer Meldung nennt).
        let nennt_liste =
            produktiv.contains("join(lokal::DATEI") || produktiv.contains("datei_pfad()");
        if nennt_liste && rel != "einstellungen/plan.rs" {
            for verboten in [
                "fs::write(",
                "fs::rename(",
                "File::create(",
                "OpenOptions",
                "remove_file(",
                "set_permissions(",
            ] {
                assert!(!produktiv.contains(verboten), "{rel}: {verboten}");
            }
        }
    }
}
