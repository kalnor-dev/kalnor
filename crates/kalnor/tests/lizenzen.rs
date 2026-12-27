//! Lizenz-Tor: Jede Fremdbibliothek im Abhaengigkeitsbaum muss unter einer
//! freizuegigen Lizenz nutzbar sein. Bei SPDX-Ausdruecken mit OR genuegt eine
//! erlaubte Alternative, bei AND muessen alle Teile erlaubt sein.
//!
//! Copyleft (GPL, LGPL, AGPL, MPL, EUPL, ...), fehlende oder unbekannte
//! Lizenzangaben lassen den Test scheitern. Eine neue Lizenz kommt nur nach
//! Pruefung in die Liste, siehe docs/lizenzen.md.

use std::collections::BTreeMap;
use std::process::Command;

const ERLAUBT: &[&str] = &[
    "MIT",
    "MIT-0",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "0BSD",
    "Unlicense",
    "BSL-1.0",
    "Unicode-3.0",
    "CDLA-Permissive-2.0",
];

#[derive(Debug)]
enum Ausdruck {
    Lizenz(String),
    Und(Vec<Ausdruck>),
    Oder(Vec<Ausdruck>),
}

fn zerlege(text: &str) -> Vec<String> {
    text.replace('/', " OR ")
        .replace('(', " ( ")
        .replace(')', " ) ")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

struct Leser {
    teile: Vec<String>,
    pos: usize,
}

impl Leser {
    fn naechstes(&self) -> Option<&str> {
        self.teile.get(self.pos).map(String::as_str)
    }

    fn oder(&mut self) -> Result<Ausdruck, String> {
        let mut glieder = vec![self.und()?];
        while self.naechstes() == Some("OR") {
            self.pos += 1;
            glieder.push(self.und()?);
        }
        Ok(if glieder.len() == 1 {
            glieder.remove(0)
        } else {
            Ausdruck::Oder(glieder)
        })
    }

    fn und(&mut self) -> Result<Ausdruck, String> {
        let mut glieder = vec![self.atom()?];
        while self.naechstes() == Some("AND") {
            self.pos += 1;
            glieder.push(self.atom()?);
        }
        Ok(if glieder.len() == 1 {
            glieder.remove(0)
        } else {
            Ausdruck::Und(glieder)
        })
    }

    fn atom(&mut self) -> Result<Ausdruck, String> {
        match self.naechstes() {
            Some("(") => {
                self.pos += 1;
                let innen = self.oder()?;
                if self.naechstes() != Some(")") {
                    return Err("schliessende Klammer fehlt".into());
                }
                self.pos += 1;
                Ok(innen)
            }
            Some(id) if !matches!(id, ")" | "AND" | "OR" | "WITH") => {
                let mut name = id.to_owned();
                self.pos += 1;
                if self.naechstes() == Some("WITH") {
                    let ausnahme = self
                        .teile
                        .get(self.pos + 1)
                        .ok_or("Ausnahme nach WITH fehlt")?
                        .clone();
                    name = format!("{name} WITH {ausnahme}");
                    self.pos += 2;
                }
                Ok(Ausdruck::Lizenz(name))
            }
            anders => Err(format!("unerwartet: {anders:?}")),
        }
    }
}

fn parse(text: &str) -> Result<Ausdruck, String> {
    let mut leser = Leser {
        teile: zerlege(text),
        pos: 0,
    };
    let ausdruck = leser.oder()?;
    if leser.pos != leser.teile.len() {
        return Err(format!("Rest nach Position {}", leser.pos));
    }
    Ok(ausdruck)
}

fn erlaubt(a: &Ausdruck) -> bool {
    match a {
        Ausdruck::Lizenz(name) => ERLAUBT.contains(&name.as_str()),
        Ausdruck::Und(teile) => teile.iter().all(erlaubt),
        Ausdruck::Oder(teile) => teile.iter().any(erlaubt),
    }
}

fn zulaessig(text: &str) -> bool {
    parse(text).is_ok_and(|a| erlaubt(&a))
}

#[test]
fn spdx_auswertung() {
    assert!(zulaessig("MIT OR Apache-2.0"));
    assert!(zulaessig("MIT/Apache-2.0"));
    assert!(zulaessig("(MIT OR Apache-2.0) AND Unicode-3.0"));
    assert!(zulaessig(
        "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"
    ));
    assert!(zulaessig("MIT OR Apache-2.0 OR LGPL-2.1-or-later"));
    assert!(!zulaessig("LGPL-2.1-or-later"));
    assert!(!zulaessig("MIT AND GPL-3.0-only"));
    assert!(!zulaessig("MPL-2.0"));
    assert!(!zulaessig("AGPL-3.0-or-later OR GPL-3.0-only"));
    assert!(!zulaessig("Apache-2.0 WITH Foo-exception"));
    assert!(!zulaessig("(MIT"));
    assert!(!zulaessig(""));
}

#[test]
fn alle_abhaengigkeiten_haben_eine_erlaubte_lizenz() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");
    let ausgabe = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--offline",
            "--manifest-path",
            manifest,
        ])
        .output()
        .expect("cargo metadata startet");
    assert!(
        ausgabe.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    let daten: serde_json::Value = serde_json::from_slice(&ausgabe.stdout).unwrap();
    let mut verstoesse: BTreeMap<String, String> = BTreeMap::new();
    let mut anzahl = 0;
    for paket in daten["packages"].as_array().unwrap() {
        if paket["source"].is_null() {
            continue; // eigene Workspace-Crates
        }
        anzahl += 1;
        let name = format!(
            "{} {}",
            paket["name"].as_str().unwrap_or("?"),
            paket["version"].as_str().unwrap_or("?")
        );
        match paket["license"].as_str() {
            Some(lizenz) if zulaessig(lizenz) => {}
            Some(lizenz) => {
                verstoesse.insert(name, lizenz.to_owned());
            }
            None => {
                verstoesse.insert(name, "keine SPDX-Angabe".to_owned());
            }
        }
    }
    assert!(anzahl > 0, "keine Fremdbibliotheken gefunden");
    assert!(
        verstoesse.is_empty(),
        "Lizenz nicht freigegeben (siehe docs/lizenzen.md): {verstoesse:#?}"
    );
}
