#![cfg(target_os = "linux")]

//! Einstellungs-Assistent P6: `kalnor settings optimize` gegen temporaere Ordner.
//!
//! Hardware kommt von einem Skript statt `nvidia-smi` (nur Debug-Build), das Modell ist eine
//! duenn besetzte GGUF-Datei mit MoE-Kopf; es laeuft nie ein Server und nie ein Modell.

mod gemeinsam;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct U {
    _t: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    home: PathBuf,
    modell: PathBuf,
    smi: PathBuf,
    meminfo: PathBuf,
}

fn umfeld() -> U {
    let t = tempfile::tempdir().expect("Tempdir");
    let w = fs::canonicalize(t.path()).expect("kanonisch");
    let home = w.join("home");
    let konfig = w.join("konfig");
    let bin = w.join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&konfig).unwrap();
    fs::create_dir_all(&bin).unwrap();
    for ordner in [&konfig, &bin] {
        fs::set_permissions(ordner, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let smi = bin.join("nvidia-smi");
    // RTX 4070: 12282 MiB, 1971 belegt, 10311 frei.
    fs::write(
        &smi,
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 1971, 10311, 620.70.06\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&smi, fs::Permissions::from_mode(0o755)).unwrap();
    let modell = w.join("qwen30.gguf");
    gemeinsam::schreibe_moe_modell(&modell, 18);
    let meminfo = w.join("meminfo");
    fs::write(
        &meminfo,
        "MemTotal:       67108864 kB\nMemAvailable:   58720256 kB\n",
    )
    .unwrap();
    U {
        daten: w.join("daten"),
        konfig,
        home,
        modell,
        smi,
        meminfo,
        _t: t,
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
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

impl U {
    fn lauf(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut b: Command = gemeinsam::kalnor_befehl();
        b.args(args)
            .env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home)
            .env("KALNOR_CLAUDE_BIN", "/nonexistent/kalnor-kein-claude")
            .env("KALNOR_NVIDIA_SMI", &self.smi)
            .env("KALNOR_MEMINFO", &self.meminfo)
            .env("KALNOR_LOCAL_BASE_URL", "")
            .env("KALNOR_LOCAL_ERKENNUNG", "none")
            .stdin(Stdio::null());
        for (k, v) in env {
            b.env(k, v);
        }
        b.output().expect("kalnor")
    }

    fn optimize(&self, args: &[&str]) -> Output {
        let mut a = vec!["settings", "optimize", "--server", "q30"];
        a.extend_from_slice(args);
        self.lauf(&a, &[])
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let o = self.optimize(&a);
        assert!(o.status.success(), "{}", text(&o));
        serde_json::from_slice(&o.stdout).expect("JSON")
    }

    /// Serverliste mit dem verwalteten Server `q30` (ungeschickte Werte) und einem fremden.
    fn setze(&self, verwaltet: &str) {
        let datei = format!(
            r#"{{"version":1,"servers":[{{"name":"q30","kind":"llamacpp","base_url":"http://127.0.0.1:8099/v1","managed":{{"model":{},{verwaltet}}}}},{{"name":"fremd","kind":"ollama","base_url":"http://127.0.0.1:11999/v1"}}]}}"#,
            serde_json::to_string(self.modell.to_str().unwrap()).unwrap()
        );
        fs::write(self.konfig.join("local-servers.json"), datei).unwrap();
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.konfig.join("local-servers.json")).unwrap()
    }

    fn plaene(&self) -> usize {
        fs::read_dir(self.daten.join("settings/plans")).map_or(0, Iterator::count)
    }

    fn verwaltet(&self) -> Value {
        let w: Value = serde_json::from_slice(&self.bytes()).unwrap();
        w["servers"][0]["managed"].clone()
    }
}

const UNGESCHICKT: &str = r#""ctx":131072,"gpu_layers":99,"cpu_moe":0"#;

fn felder(plan: &Value) -> BTreeMap<String, (Value, Value)> {
    plan["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["field"].as_str().unwrap().to_owned(),
                (c["old"].clone(), c["new"].clone()),
            )
        })
        .collect()
}

#[test]
fn optimize_zeigt_plan_mit_begruendung_ohne_etwas_zu_aendern_und_ohne_pfade() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let vorher = abbild(&u.konfig);
    // Ohne Terminal und ohne --yes oder --json: Exit 2, vor jeder Rechnung und Ablage.
    let o = u.optimize(&[]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(!u.daten.exists());
    let plan = u.json(&[]);
    assert_eq!(plan["kind"], "optimize");
    assert_eq!(plan["goal"], "balanced");
    assert_eq!(plan["server"], "q30");
    assert!(
        plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"estimate_only".into())
    );
    let f = felder(&plan);
    assert_eq!(f["managed.ctx"].1, 32768, "{plan}");
    assert_eq!(f["managed.cache_type_k"], (Value::Null, "q8_0".into()));
    assert_eq!(f["managed.cache_type_v"], (Value::Null, "q8_0".into()));
    // Alle Schichten auf der GPU (99 gilt als „alle“), MoE-Experten im RAM nach Messreihe etwa 28 bis 33.
    assert!(!f.contains_key("managed.gpu_layers"), "{plan}");
    let moe = f["managed.cpu_moe"].1.as_u64().unwrap();
    assert!((28..=36).contains(&moe), "cpu_moe {moe}");
    for c in plan["changes"].as_array().unwrap() {
        assert_eq!(c["source"], "estimate");
        assert_eq!(c["effect"], "next_start");
        assert!(!c["reason"].as_str().unwrap().is_empty());
    }
    // Nie angefasst: Threads, Entwurfsmodell, extra_args, Modell, Alias, GPU, Leerlauf.
    for verboten in [
        "managed.threads",
        "managed.draft_model",
        "managed.extra_args",
        "managed.model",
        "managed.alias",
        "managed.gpu",
        "managed.idle_stop_min",
    ] {
        assert!(!f.contains_key(verboten), "{verboten}");
    }
    assert!(
        plan["unchanged"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["code"] == "parallelism_fixed")
    );
    // JSON ohne Pfade; Konfiguration unveraendert; der Plan liegt in der Ablage.
    let roh = plan.to_string();
    for muster in [
        u.modell.to_str().unwrap(),
        u.konfig.to_str().unwrap(),
        u.daten.to_str().unwrap(),
    ] {
        assert!(!roh.contains(muster), "{muster} in {roh}");
    }
    assert_eq!(abbild(&u.konfig), vorher);
    assert_eq!(u.plaene(), 1);
}

#[test]
fn ziele_ordnen_den_kontext_und_die_auslagerung() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let schnell = felder(&u.json(&["--target", "speed"]));
    let mitte = felder(&u.json(&["--target", "balanced"]));
    let lang = felder(&u.json(&["--target", "context"]));
    assert_eq!(schnell["managed.ctx"].1, 16384);
    assert_eq!(mitte["managed.ctx"].1, 32768);
    assert_eq!(lang["managed.ctx"].1, 65536);
    let moe = |m: &BTreeMap<String, (Value, Value)>| m["managed.cpu_moe"].1.as_u64().unwrap();
    // Mehr Kontext braucht mehr KV-Cache, also mehr Experten im RAM.
    assert!(moe(&schnell) <= moe(&mitte) && moe(&mitte) <= moe(&lang));
    // Unbekanntes Ziel: Bedienfehler.
    let o = u.optimize(&["--target", "turbo", "--json"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
}

#[test]
fn uebernehmen_ueber_den_schreiber_dann_passt_es_und_zuruecknehmen_stellt_bytes_her() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let original = u.bytes();
    let o = u.optimize(&["--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let t = text(&o);
    assert!(
        t.contains("Optimieren (Ausgewogen)") && t.contains("Schätzung"),
        "{t}"
    );
    assert!(t.contains("c-0001"), "{t}");
    let m = u.verwaltet();
    assert_eq!(m["ctx"], 32768);
    assert_eq!(m["cache_type_k"], "q8_0");
    assert_eq!(m["cache_type_v"], "q8_0");
    assert_eq!(m["gpu_layers"], 99, "gpu_layers bleibt, wie es war");
    let verlauf = fs::read_to_string(u.daten.join("settings/history.jsonl")).unwrap();
    assert!(verlauf.contains(r#""kind":"optimize""#), "{verlauf}");
    assert!(!verlauf.contains(u.modell.to_str().unwrap()));
    // Zweiter Lauf: die Empfehlung passt schon, kein Plan, keine neue Ablage, Exit 0.
    let plaene = u.plaene();
    let j = u.json(&[]);
    assert_eq!(j["status"], "nothing_to_change", "{j}");
    assert!(j["plan_id"].is_null() && j["changes"].as_array().unwrap().is_empty());
    assert_eq!(u.plaene(), plaene);
    let o = u.optimize(&[]);
    assert_eq!(o.status.code(), Some(2));
    let o = u.lauf(&["settings", "optimize", "--server", "q30", "--yes"], &[]);
    assert_eq!(o.status.code(), Some(0));
    assert!(text(&o).contains("Schon passend"), "{}", text(&o));
    // Zurueck auf die Ausgangsbytes.
    let o = u.lauf(&["settings", "undo", "--yes"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(u.bytes(), original);
}

#[test]
fn plan_aus_optimize_laesst_sich_mit_apply_uebernehmen_und_aendert_sich_nicht_mit_dem_vram() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let plan = u.json(&[]);
    let id = plan["plan_id"].as_str().unwrap();
    let hash = plan["plan_sha256"].as_str().unwrap();
    // Anderes VRAM beim Uebernehmen aendert den gezeigten Plan nicht.
    let anders = u.home.join("smi2");
    fs::write(
        &anders,
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 9000, 3282, 620.70.06\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&anders, fs::Permissions::from_mode(0o755)).unwrap();
    let o = u.lauf(
        &["settings", "apply", id, "--sha256", hash, "--yes"],
        &[("KALNOR_NVIDIA_SMI", anders.to_str().unwrap())],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(u.verwaltet()["ctx"], 32768);
}

#[test]
fn nicht_verwaltet_unbekannt_und_nicht_bewertbar() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let o = u.lauf(
        &["settings", "optimize", "--server", "fremd", "--json"],
        &[],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("nicht verwaltet"), "{}", text(&o));
    let o = u.lauf(
        &["settings", "optimize", "--server", "gibtsnicht", "--json"],
        &[],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    // Speicherwirksames extra_args: nicht bewertbar, keine Aenderungszeile, kein Plan.
    u.setze(&format!(
        r#"{UNGESCHICKT},"extra_args":["--no-kv-offload"]"#
    ));
    let j = u.json(&[]);
    assert_eq!(j["status"], "not_rated", "{j}");
    assert_eq!(j["code"], "extra_args_unrated");
    assert!(j["changes"].as_array().unwrap().is_empty());
    assert!(j["text"].as_str().unwrap().contains("--no-kv-offload"));
    assert_eq!(u.plaene(), 0, "kein Plan abgelegt");
    // Gemischte Cache-Typen bleiben (user_cache_type) und zaehlen in die Rechnung.
    u.setze(
        r#""ctx":131072,"gpu_layers":99,"cpu_moe":0,"cache_type_k":"f16","cache_type_v":"q8_0""#,
    );
    let plan = u.json(&[]);
    let f = felder(&plan);
    assert!(!f.contains_key("managed.cache_type_k") && !f.contains_key("managed.cache_type_v"));
    assert!(
        plan["unchanged"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["code"] == "user_cache_type")
    );
    // Unbekannter Cache-Typ: nicht bewertbar.
    u.setze(r#""ctx":4096,"cache_type_k":"q4_0","cache_type_v":"q4_0""#);
    assert_eq!(u.json(&[])["status"], "not_rated");
}

#[test]
fn ohne_lesbare_gpu_oder_modell_gibt_es_keinen_vorschlag() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let o = u.lauf(
        &["settings", "optimize", "--server", "q30", "--json"],
        &[("KALNOR_NVIDIA_SMI", "/nicht/da")],
    );
    assert!(o.status.success(), "{}", text(&o));
    let j: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["status"], "not_rated");
    assert_eq!(j["code"], "gpu_unavailable");
    // Modell fehlt.
    fs::remove_file(&u.modell).unwrap();
    let j = u.json(&[]);
    assert_eq!(j["code"], "model_unreadable");
    assert!(!j.to_string().contains(u.modell.to_str().unwrap()));
    assert_eq!(u.plaene(), 0);
}

#[test]
fn zu_grosses_modell_wird_nicht_vorgeschlagen() {
    let u = umfeld();
    // 400 GiB: auch mit allen Experten im RAM weit ueber VRAM und RAM.
    gemeinsam::schreibe_moe_modell(&u.modell, 400);
    u.setze(UNGESCHICKT);
    let j = u.json(&[]);
    assert_eq!(j["status"], "not_rated", "{j}");
    assert_eq!(j["code"], "too_large");
    assert_eq!(u.plaene(), 0);
}

#[test]
fn optimize_ist_lesend_ausser_dem_plan_und_sperrt_bei_umgebungsersetzung() {
    let u = umfeld();
    u.setze(UNGESCHICKT);
    let vorher = abbild(&u.konfig);
    let _ = u.json(&[]);
    assert_eq!(abbild(&u.konfig), vorher);
    // Liste per Umgebungsvariable ersetzt: der Plan wird verweigert.
    let o = u.lauf(
        &["settings", "optimize", "--server", "q30", "--json"],
        &[("KALNOR_LOCAL_BASE_URL", "http://127.0.0.1:9/v1")],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    // Ungueltige Datei: nicht angefasst.
    fs::write(u.konfig.join("local-servers.json"), "kaputt").unwrap();
    let o = u.optimize(&["--json"]);
    assert!(!o.status.success());
    assert_eq!(u.bytes(), b"kaputt");
}
