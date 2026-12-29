//! Kontextabhängige Live-Vorschläge für die angedockte Select-Box im Terminal-Chat:
//! Slash-Befehle, Argumente, Modelle, Backends, Zugriff, Reasoning, MCP, Skills,
//! gespeicherte Läufe und `@`-Dateipfade.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::Value;

use crate::backend::Backend;
use crate::chat::bildschirm::OverlayEintrag;
use crate::chat::slash::BEFEHLE;

/// Ein einzelner auswählbarer Vorschlag für die Select-Box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::chat) struct VorschlagEintrag {
    /// Text, der `start..ende` im Eingabepuffer ersetzt.
    pub(in crate::chat) einfuegen: String,
    /// Hauptbeschriftung in der Zeile.
    pub(in crate::chat) label: String,
    /// Kurzer Zusatz rechts (Beschreibung, Zustand, Dateityp).
    pub(in crate::chat) meta: String,
    /// Ob der Eintrag dem aktuellen Zustand entspricht (`*`).
    pub(in crate::chat) aktiv: bool,
    /// Ob der Eintrag direkt nutzbar/startbar ist.
    pub(in crate::chat) bereit: bool,
    /// Ob nach dem Einfügen automatisch ein Leerzeichen ergänzt wird (außer bei `/`-Ordnern).
    pub(in crate::chat) weiter: bool,
    /// Ob `Enter` die fertiggestellte Zeile sofort abschicken soll.
    pub(in crate::chat) direkt_senden: bool,
}

/// Berechneter Kontext der offenen Select-Box für die aktuelle Cursorposition.
#[derive(Clone, Debug)]
pub(in crate::chat) struct VorschlagKontext {
    pub(in crate::chat) titel: &'static str,
    pub(in crate::chat) start: usize,
    pub(in crate::chat) ende: usize,
    pub(in crate::chat) eintraege: Vec<VorschlagEintrag>,
    /// `true`, wenn der eingetippte Text bereits exakt dem Befehl/Argument entspricht,
    /// sodass `Enter` die bestehende Zeile direkt abschickt (z. B. `/model` → Voll-Picker).
    pub(in crate::chat) exakt: bool,
}

/// Gemeinsamer Datenbestand für alle Vorschlagskategorien.
#[derive(Clone, Debug)]
pub(in crate::chat) struct VorschlagDaten {
    pub(in crate::chat) aktuell_backend: Backend,
    pub(in crate::chat) aktuell_modell: Option<String>,
    pub(in crate::chat) aktuell_zugriff: String,
    pub(in crate::chat) aktuell_reasoning: Option<String>,
    pub(in crate::chat) effort_stufen: Vec<&'static str>,
    pub(in crate::chat) backends: Vec<VorschlagEintrag>,
    pub(in crate::chat) modelle: Vec<VorschlagEintrag>,
    pub(in crate::chat) backends_json: Option<(Instant, Vec<Value>)>,
    pub(in crate::chat) mcp_server: Vec<VorschlagEintrag>,
    pub(in crate::chat) skills: Vec<VorschlagEintrag>,
    pub(in crate::chat) laeufe: Vec<VorschlagEintrag>,
    pub(in crate::chat) dateien: Vec<String>,
}

impl Default for VorschlagDaten {
    fn default() -> Self {
        Self {
            aktuell_backend: Backend::Claude,
            aktuell_modell: None,
            aktuell_zugriff: "read".to_owned(),
            aktuell_reasoning: None,
            effort_stufen: Vec::new(),
            backends: Vec::new(),
            modelle: Vec::new(),
            backends_json: None,
            mcp_server: Vec::new(),
            skills: Vec::new(),
            laeufe: Vec::new(),
            dateien: Vec::new(),
        }
    }
}

/// Threadsicherer Speicher mit Versionszähler für Live-Updates aus dem Hintergrund.
pub(in crate::chat) struct VorschlagSpeicher {
    daten: Mutex<VorschlagDaten>,
    version: AtomicU64,
}

impl Default for VorschlagSpeicher {
    fn default() -> Self {
        Self {
            daten: Mutex::new(VorschlagDaten::default()),
            version: AtomicU64::new(0),
        }
    }
}

impl VorschlagSpeicher {
    pub(in crate::chat) fn neu(daten: VorschlagDaten) -> Self {
        Self {
            daten: Mutex::new(daten),
            version: AtomicU64::new(1),
        }
    }

    pub(in crate::chat) fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub(in crate::chat) fn snapshot(&self) -> VorschlagDaten {
        self.daten
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(in crate::chat) fn aendern(&self, f: impl FnOnce(&mut VorschlagDaten)) {
        let mut w = self
            .daten
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut w);
        drop(w);
        self.version.fetch_add(1, Ordering::Release);
    }

    pub(in crate::chat) fn backends_json_frisch(
        &self,
        max_alter: std::time::Duration,
    ) -> Option<Vec<Value>> {
        let w = self
            .daten
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (ts, liste) = w.backends_json.as_ref()?;
        (ts.elapsed() < max_alter).then(|| liste.clone())
    }
}

impl VorschlagEintrag {
    pub(super) fn zu_overlay(&self) -> OverlayEintrag {
        OverlayEintrag {
            id: self.einfuegen.clone(),
            label: self.label.clone(),
            meta: self.meta.clone(),
            gruppe: String::new(),
            aktiv: self.aktiv,
            bereit: self.bereit,
        }
    }
}

/// Wandelt die gemeinsame Backend-JSON-Liste in Select-Box-Einträge für `/backend` und `/model`.
pub(in crate::chat) fn eintraege_aus_backends(
    liste: &[Value],
    aktuell_backend: Backend,
    aktuell_modell: Option<&str>,
) -> (Vec<VorschlagEintrag>, Vec<VorschlagEintrag>) {
    let mut backends = Vec::new();
    let mut modelle = Vec::new();
    for eintrag in liste {
        let name = eintrag["backend"].as_str().unwrap_or("?");
        let Ok(backend) = Backend::parsen(Some(name)) else {
            continue;
        };
        let anbieter = eintrag["provider"].as_str().unwrap_or("");
        let startbar = eintrag["startable"].as_bool().unwrap_or(false);
        let grund = eintrag["reason"].as_str().unwrap_or("");
        let standard = eintrag["default_model"].as_str();
        let meta = if startbar {
            anbieter.to_owned()
        } else {
            format!("{anbieter} — {grund}")
        };
        backends.push(VorschlagEintrag {
            einfuegen: name.to_owned(),
            label: name.to_owned(),
            meta,
            aktiv: backend == aktuell_backend,
            bereit: startbar,
            weiter: false,
            direkt_senden: true,
        });
        for modell in eintrag["models"].as_array().into_iter().flatten() {
            let Some(id) = modell["id"].as_str() else {
                continue;
            };
            let mut m_meta = vec![name.to_owned()];
            if modell["loaded"].as_bool() == Some(true) {
                m_meta.push("loaded".to_owned());
            }
            if let Some(ctx) = modell["context"].as_u64() {
                m_meta.push(format!("ctx {ctx}"));
            }
            if Some(id) == standard {
                m_meta.push("default".to_owned());
            }
            if !startbar && !grund.is_empty() {
                m_meta.push(grund.to_owned());
            }
            let aktiv = backend == aktuell_backend
                && match aktuell_modell {
                    Some(g) => g == id,
                    None => Some(id) == standard,
                };
            modelle.push(VorschlagEintrag {
                einfuegen: id.to_owned(),
                label: id.to_owned(),
                meta: m_meta.join(" · "),
                aktiv,
                bereit: startbar,
                weiter: false,
                direkt_senden: true,
            });
        }
    }
    (backends, modelle)
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    ".cargo",
    "dist",
    "build",
];

/// Durchsucht `cwd` per Breitensuche ohne Symlinks für schnelle `@`-Vorschläge.
pub(in crate::chat) fn dateien_scannen(cwd: &Path, max_tiefe: usize, limit: usize) -> Vec<String> {
    let mut ergebnis = Vec::new();
    let mut schlange: VecDeque<(PathBuf, usize)> = VecDeque::new();
    schlange.push_back((cwd.to_path_buf(), 0));
    while let Some((ordner, tiefe)) = schlange.pop_front() {
        if ergebnis.len() >= limit {
            break;
        }
        let Ok(eintraege) = std::fs::read_dir(&ordner) else {
            continue;
        };
        let mut kinder: Vec<(String, PathBuf, bool)> = Vec::new();
        for eintrag in eintraege.flatten() {
            let Ok(ft) = eintrag.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = eintrag.file_name().to_string_lossy().into_owned();
            if ft.is_dir() && SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            kinder.push((name, eintrag.path(), ft.is_dir()));
        }
        kinder.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, pfad, ist_ordner) in kinder {
            if ergebnis.len() >= limit {
                break;
            }
            let Ok(rel) = pfad.strip_prefix(cwd) else {
                continue;
            };
            let mut text = rel.to_string_lossy().replace('\\', "/");
            if ist_ordner {
                text.push('/');
                if tiefe < max_tiefe {
                    schlange.push_back((pfad, tiefe + 1));
                }
            }
            ergebnis.push(text);
        }
    }
    ergebnis
}

/// Ermittelt die passenden Vorschläge für die aktuelle Eingabe und Cursorposition.
pub(in crate::chat) fn ermitteln(
    text: &str,
    cursor: usize,
    daten: &VorschlagDaten,
) -> Option<VorschlagKontext> {
    let kopf = text.get(..cursor)?;
    if kopf.contains('\n') {
        return None;
    }
    if text[cursor..].starts_with(|c: char| !c.is_whitespace()) {
        return None;
    }
    let eingabe = kopf.trim_start_matches([' ', '\t']);
    if eingabe.starts_with('/') && !eingabe.starts_with("//") {
        let start_basis = cursor - eingabe.len();
        return slash_ermitteln(eingabe, start_basis, cursor, daten);
    }
    at_ermitteln(kopf, cursor, daten)
}

fn slash_ermitteln(
    eingabe: &str,
    start_basis: usize,
    cursor: usize,
    daten: &VorschlagDaten,
) -> Option<VorschlagKontext> {
    let Some((befehl, rest)) = eingabe.split_once(char::is_whitespace) else {
        return befehle_vorschlagen(eingabe, start_basis, cursor);
    };
    let arg_roh = rest.trim_start();
    let arg_start = cursor - arg_roh.len();
    match befehl {
        "/model" => filter_eintraege("Models", arg_start, cursor, arg_roh, &daten.modelle, true),
        "/backend" => filter_eintraege(
            "Backends",
            arg_start,
            cursor,
            arg_roh,
            &daten.backends,
            true,
        ),
        "/access" => {
            let eintraege = zugriff_eintraege(daten);
            filter_eintraege("Access", arg_start, cursor, arg_roh, &eintraege, false)
        }
        "/reasoning" | "/effort" => {
            let eintraege = reasoning_eintraege(daten);
            filter_eintraege("Reasoning", arg_start, cursor, arg_roh, &eintraege, false)
        }
        "/mcp" => mcp_vorschlagen(arg_roh, arg_start, cursor, daten),
        "/skills" => skills_vorschlagen(arg_roh, arg_start, cursor, daten),
        "/runs" => filter_eintraege(
            "Saved Runs",
            arg_start,
            cursor,
            arg_roh,
            &daten.laeufe,
            false,
        ),
        "/apply" | "/discard" => {
            let yes = vec![VorschlagEintrag {
                einfuegen: "yes".to_owned(),
                label: "yes".to_owned(),
                meta: "Skip confirmation prompt".to_owned(),
                aktiv: false,
                bereit: true,
                weiter: false,
                direkt_senden: true,
            }];
            filter_eintraege("Confirm", arg_start, cursor, arg_roh, &yes, false)
        }
        _ => None,
    }
}

fn befehl_alias_match(name: &str, suche: &str) -> bool {
    matches!(
        (name, suche),
        ("/clear", "/new" | "new")
            | ("/cls", "/clean" | "clean" | "/redraw" | "redraw")
            | ("/reasoning", "/effort" | "effort")
            | ("/exit", "/quit" | "quit")
            | ("/help", "/h")
    )
}

fn befehle_vorschlagen(eingabe: &str, start: usize, ende: usize) -> Option<VorschlagKontext> {
    let suche = eingabe.to_lowercase();
    let exakt = BEFEHLE.iter().any(|(name, _, _)| *name == suche)
        || matches!(
            suche.as_str(),
            "/new" | "/clean" | "/redraw" | "/effort" | "/quit" | "/h"
        );
    let mut treffer: Vec<(u8, VorschlagEintrag)> = Vec::new();
    for &(name, arg, desc) in BEFEHLE {
        let desc_low = desc.to_lowercase();
        let score = if name == suche || befehl_alias_match(name, &suche) {
            0
        } else if name.starts_with(&suche) {
            1
        } else if suche.len() > 1 && name.contains(&suche[1..]) {
            2
        } else if suche.len() > 3 && desc_low.contains(&suche[1..]) {
            3
        } else {
            continue;
        };
        let meta = if arg.is_empty() {
            desc.to_owned()
        } else {
            format!("{arg}  {desc}")
        };
        treffer.push((
            score,
            VorschlagEintrag {
                einfuegen: name.to_owned(),
                label: name.to_owned(),
                meta,
                aktiv: false,
                bereit: true,
                weiter: !arg.is_empty(),
                direkt_senden: arg.is_empty(),
            },
        ));
    }
    if treffer.is_empty() {
        return None;
    }
    if eingabe != "/" {
        treffer.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    }
    Some(VorschlagKontext {
        titel: "Commands",
        start,
        ende,
        eintraege: treffer.into_iter().map(|(_, e)| e).collect(),
        exakt,
    })
}

fn zugriff_eintraege(daten: &VorschlagDaten) -> Vec<VorschlagEintrag> {
    const STUFEN: [(&str, &str); 4] = [
        ("none", "No tools"),
        ("read", "Read files & search"),
        ("write", "Edit files in workcopy"),
        ("exec", "Run commands in sandbox"),
    ];
    STUFEN
        .into_iter()
        .filter(|(stufe, _)| crate::web::modelle::zugriff_erlaubt(daten.aktuell_backend, stufe))
        .map(|(stufe, desc)| VorschlagEintrag {
            einfuegen: stufe.to_owned(),
            label: stufe.to_owned(),
            meta: desc.to_owned(),
            aktiv: daten.aktuell_zugriff == stufe,
            bereit: true,
            weiter: false,
            direkt_senden: true,
        })
        .collect()
}

fn reasoning_eintraege(daten: &VorschlagDaten) -> Vec<VorschlagEintrag> {
    let mut out: Vec<VorschlagEintrag> = daten
        .effort_stufen
        .iter()
        .map(|&stufe| {
            let desc = match stufe {
                "low" => "Fast, minimal reasoning",
                "medium" => "Balanced depth",
                "high" => "Deep reasoning",
                "xhigh" => "Extended deep reasoning",
                "max" => "Maximum reasoning budget",
                _ => "Reasoning level",
            };
            VorschlagEintrag {
                einfuegen: stufe.to_owned(),
                label: stufe.to_owned(),
                meta: desc.to_owned(),
                aktiv: daten.aktuell_reasoning.as_deref() == Some(stufe),
                bereit: true,
                weiter: false,
                direkt_senden: true,
            }
        })
        .collect();
    out.push(VorschlagEintrag {
        einfuegen: "off".to_owned(),
        label: "off".to_owned(),
        meta: "Use backend default / disable reasoning".to_owned(),
        aktiv: daten.aktuell_reasoning.is_none(),
        bereit: true,
        weiter: false,
        direkt_senden: true,
    });
    out
}

fn mcp_vorschlagen(
    arg_roh: &str,
    arg_start: usize,
    cursor: usize,
    daten: &VorschlagDaten,
) -> Option<VorschlagKontext> {
    if let Some(rest) = arg_roh.strip_prefix("write")
        && rest.starts_with(char::is_whitespace)
    {
        let q = rest.trim_start();
        let q_start = cursor - q.len();
        if q.contains(char::is_whitespace) {
            return None;
        }
        let mut list = vec![VorschlagEintrag {
            einfuegen: "none".to_owned(),
            label: "none".to_owned(),
            meta: "Disable MCP write access".to_owned(),
            aktiv: false,
            bereit: true,
            weiter: false,
            direkt_senden: true,
        }];
        list.extend(daten.mcp_server.iter().cloned());
        return filter_eintraege("MCP Write", q_start, cursor, q, &list, false);
    }
    if arg_roh.contains(char::is_whitespace) {
        return None;
    }
    let mut list = vec![
        VorschlagEintrag {
            einfuegen: "none".to_owned(),
            label: "none".to_owned(),
            meta: "Disable all MCP servers".to_owned(),
            aktiv: false,
            bereit: true,
            weiter: false,
            direkt_senden: true,
        },
        VorschlagEintrag {
            einfuegen: "write".to_owned(),
            label: "write".to_owned(),
            meta: "Allow write tools for servers".to_owned(),
            aktiv: false,
            bereit: true,
            weiter: true,
            direkt_senden: false,
        },
    ];
    list.extend(daten.mcp_server.iter().cloned());
    filter_eintraege("MCP Servers", arg_start, cursor, arg_roh, &list, false)
}

fn skills_vorschlagen(
    arg_roh: &str,
    arg_start: usize,
    cursor: usize,
    daten: &VorschlagDaten,
) -> Option<VorschlagKontext> {
    if arg_roh.contains(char::is_whitespace) {
        return None;
    }
    let mut list = vec![
        VorschlagEintrag {
            einfuegen: "all".to_owned(),
            label: "all".to_owned(),
            meta: "Enable all installed skills".to_owned(),
            aktiv: false,
            bereit: true,
            weiter: false,
            direkt_senden: true,
        },
        VorschlagEintrag {
            einfuegen: "none".to_owned(),
            label: "none".to_owned(),
            meta: "Disable all skills".to_owned(),
            aktiv: false,
            bereit: true,
            weiter: false,
            direkt_senden: true,
        },
    ];
    list.extend(daten.skills.iter().cloned());
    filter_eintraege("Skills", arg_start, cursor, arg_roh, &list, false)
}

fn filter_eintraege(
    titel: &'static str,
    start: usize,
    ende: usize,
    query: &str,
    quelle: &[VorschlagEintrag],
    verstecke_nicht_bereit: bool,
) -> Option<VorschlagKontext> {
    let suche = query.trim().to_lowercase();
    let exakt = !suche.is_empty() && quelle.iter().any(|e| e.label.to_lowercase() == suche);
    let score_fn = |e: &VorschlagEintrag| -> Option<u8> {
        if suche.is_empty() {
            return Some(if e.aktiv { 0 } else { 1 });
        }
        let lbl = e.label.to_lowercase();
        let meta = e.meta.to_lowercase();
        if lbl == suche {
            Some(0)
        } else if lbl.starts_with(&suche) {
            Some(1)
        } else if lbl.contains(&suche) || meta.contains(&suche) {
            Some(2)
        } else {
            None
        }
    };
    let mut bereite: Vec<(u8, VorschlagEintrag)> = Vec::new();
    let mut alle: Vec<(u8, VorschlagEintrag)> = Vec::new();
    for e in quelle {
        if let Some(s) = score_fn(e) {
            if e.bereit {
                bereite.push((s, e.clone()));
            }
            alle.push((s, e.clone()));
        }
    }
    let mut gewaehlt = if verstecke_nicht_bereit && !bereite.is_empty() {
        bereite
    } else {
        alle
    };
    if gewaehlt.is_empty() {
        return None;
    }
    gewaehlt.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    gewaehlt.truncate(40);
    Some(VorschlagKontext {
        titel,
        start,
        ende,
        eintraege: gewaehlt.into_iter().map(|(_, e)| e).collect(),
        exakt,
    })
}

fn at_ermitteln(kopf: &str, cursor: usize, daten: &VorschlagDaten) -> Option<VorschlagKontext> {
    let at_pos = kopf.rfind('@')?;
    if at_pos > 0 && !kopf[..at_pos].ends_with(char::is_whitespace) {
        return None;
    }
    let query = &kopf[at_pos + 1..];
    if query.contains(char::is_whitespace) {
        return None;
    }
    let suche = query.to_lowercase();
    let exakt = !suche.is_empty() && daten.dateien.iter().any(|p| p.to_lowercase() == suche);
    let mut treffer: Vec<(u8, &str)> = Vec::new();
    for pfad in &daten.dateien {
        let low = pfad.to_lowercase();
        let basis = low.trim_end_matches('/').rsplit('/').next().unwrap_or(&low);
        let score = if suche.is_empty() {
            1
        } else if low == suche {
            0
        } else if low.starts_with(&suche) {
            1
        } else if basis.starts_with(&suche) {
            2
        } else if low.contains(&suche) {
            3
        } else {
            continue;
        };
        treffer.push((score, pfad.as_str()));
    }
    if treffer.is_empty() {
        return None;
    }
    treffer.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    treffer.truncate(40);
    let eintraege = treffer
        .into_iter()
        .map(|(_, p)| {
            let einfuegen = if p.contains(' ') {
                format!("@\"{p}\"")
            } else {
                format!("@{p}")
            };
            VorschlagEintrag {
                einfuegen,
                label: p.to_owned(),
                meta: if p.ends_with('/') { "dir" } else { "file" }.to_owned(),
                aktiv: false,
                bereit: true,
                weiter: true,
                direkt_senden: false,
            }
        })
        .collect();
    Some(VorschlagKontext {
        titel: "Files (@)",
        start: at_pos,
        ende: cursor,
        eintraege,
        exakt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_daten() -> VorschlagDaten {
        VorschlagDaten {
            aktuell_backend: Backend::Claude,
            aktuell_modell: None,
            aktuell_zugriff: "read".to_owned(),
            aktuell_reasoning: Some("high".to_owned()),
            effort_stufen: vec!["low", "medium", "high"],
            backends: vec![
                VorschlagEintrag {
                    einfuegen: "claude".to_owned(),
                    label: "claude".to_owned(),
                    meta: "Anthropic".to_owned(),
                    aktiv: true,
                    bereit: true,
                    weiter: false,
                    direkt_senden: true,
                },
                VorschlagEintrag {
                    einfuegen: "codex".to_owned(),
                    label: "codex".to_owned(),
                    meta: "OpenAI".to_owned(),
                    aktiv: false,
                    bereit: true,
                    weiter: false,
                    direkt_senden: true,
                },
            ],
            modelle: vec![
                VorschlagEintrag {
                    einfuegen: "claude-sonnet-5-5".to_owned(),
                    label: "claude-sonnet-5-5".to_owned(),
                    meta: "claude · default".to_owned(),
                    aktiv: true,
                    bereit: true,
                    weiter: false,
                    direkt_senden: true,
                },
                VorschlagEintrag {
                    einfuegen: "gpt-5.4".to_owned(),
                    label: "gpt-5.4".to_owned(),
                    meta: "openai — missing key".to_owned(),
                    aktiv: false,
                    bereit: false,
                    weiter: false,
                    direkt_senden: true,
                },
            ],
            dateien: vec![
                "README.md".to_owned(),
                "src/".to_owned(),
                "src/my file.rs".to_owned(),
            ],
            ..VorschlagDaten::default()
        }
    }

    #[test]
    fn slash_und_argument_vorschlaege_funktionieren() {
        let d = test_daten();
        let c = ermitteln("/cl", 3, &d).unwrap();
        assert_eq!(c.titel, "Commands");
        assert_eq!(
            c.eintraege
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["/clear", "/cls"]
        );
        assert!(!c.exakt);

        let m_exakt = ermitteln("/model", 6, &d).unwrap();
        assert!(m_exakt.exakt);

        let m = ermitteln("/model ", 7, &d).unwrap();
        assert_eq!(m.titel, "Models");
        assert_eq!(m.eintraege.len(), 1);
        assert_eq!(m.eintraege[0].label, "claude-sonnet-5-5");

        let m_fallback = ermitteln("/model gpt", 10, &d).unwrap();
        assert_eq!(m_fallback.eintraege[0].label, "gpt-5.4");

        let a = ermitteln("/access w", 9, &d).unwrap();
        assert_eq!(a.eintraege[0].label, "write");
        assert!(a.eintraege[0].direkt_senden);
    }

    #[test]
    fn at_dateien_und_grenzfaelle() {
        let d = test_daten();
        assert!(ermitteln("user@host.de", 12, &d).is_none());
        assert!(ermitteln("//comment", 9, &d).is_none());
        assert!(ermitteln("hello world", 11, &d).is_none());

        let f = ermitteln("Check @my", 9, &d).unwrap();
        assert_eq!(f.titel, "Files (@)");
        assert_eq!(f.start, 6);
        assert_eq!(f.eintraege[0].einfuegen, "@\"src/my file.rs\"");

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("README.md"), "hi").unwrap();
        std::fs::write(tmp.path().join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(tmp.path().join(".git/HEAD"), "ref").unwrap();
        let gescannt = dateien_scannen(tmp.path(), 3, 50);
        assert!(gescannt.contains(&"README.md".to_owned()));
        assert!(gescannt.contains(&"src/".to_owned()));
        assert!(gescannt.contains(&"src/main.rs".to_owned()));
        assert!(!gescannt.iter().any(|p| p.contains(".git")));
    }
}
