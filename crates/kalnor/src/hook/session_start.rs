//! `kalnor hook session-start`: kompakter Wissens-Einstieg fuer SessionStart.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(windows))]
use std::path::PathBuf;

#[cfg(not(windows))]
use crate::wissen::sammle_notizen;
use crate::wissen::{Quellen, quellen_laden};
#[cfg(windows)]
use crate::wissen::{freigegebene_notiz_ids, windows::Wurzel};

const MAP_BYTES: usize = 800;
const ARCHIV: [&str; 2] = ["archiv", "archive"];

#[cfg(not(windows))]
fn freigegebene_notiz_ids(quellen: &Quellen) -> Result<Vec<String>, String> {
    let mut nach_wurzel: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    for scope in ["private", "work", "public"] {
        if let Some(root) = quellen.read_roots.get(scope) {
            nach_wurzel.entry(root.clone()).or_default().push(scope);
        }
    }

    let mut notizen = Vec::new();
    for (root, scopes) in nach_wurzel {
        notizen.extend(
            sammle_notizen(&root, &scopes)?
                .into_iter()
                .map(|(rel, _)| rel),
        );
    }
    Ok(notizen)
}

fn themenkarte(quellen: &Quellen) -> Result<(String, usize), String> {
    let mut counts: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut archiv = 0usize;
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for rel in freigegebene_notiz_ids(quellen)? {
        if !seen.insert(rel.clone()) {
            continue;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.len() > 1 && parts[..parts.len() - 1].iter().any(|p| ARCHIV.contains(p)) {
            archiv += 1;
            continue;
        }
        let scope = parts[0].to_owned();
        let gruppe = if parts.len() > 2 {
            parts[1].to_owned()
        } else {
            ".".to_owned()
        };
        *counts.entry(scope).or_default().entry(gruppe).or_insert(0) += 1;
    }

    if seen.is_empty() {
        return Err("source has no notes".to_owned());
    }

    let mut eintraege: Vec<(usize, String, String)> = Vec::new();
    for (scope, map) in &counts {
        for (gruppe, n) in map {
            eintraege.push((*n, scope.clone(), gruppe.clone()));
        }
    }
    eintraege.sort_by(|a, b| b.cmp(a));

    let mut zeilen: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
    let mut rest = 0usize;
    let mut used = 0usize;
    for (n, s, g) in eintraege {
        let teil_len = g.len() + 1 + n.to_string().len();
        if used + teil_len + 2 > MAP_BYTES {
            rest += n;
            continue;
        }
        used += teil_len + 2;
        zeilen.entry(s).or_default().push((g, n));
    }

    let mut out = Vec::new();
    for (scope, mut gruppen) in zeilen {
        gruppen.sort_by(|a, b| a.0.cmp(&b.0));
        let liste: Vec<String> = gruppen
            .into_iter()
            .map(|(g, n)| format!("{g} {n}"))
            .collect();
        out.push(format!("{scope}: {}", liste.join(", ")));
    }
    if rest > 0 {
        out.push(format!("weitere kleine Gruppen: {rest} Notizen"));
    }
    out.push(format!(
        "Archives ({archiv} notes) are not a current source."
    ));
    Ok((out.join("\n"), seen.len()))
}

#[cfg(not(windows))]
fn index_pfade(quellen: &Quellen) -> Vec<String> {
    let mut pfade = Vec::new();
    for root in quellen.read_roots.values() {
        let index = root.join("INDEX.md");
        if index.is_file() {
            let s = index.to_string_lossy().into_owned();
            if !pfade.contains(&s) {
                pfade.push(s);
            }
        }
    }
    pfade
}

#[cfg(windows)]
fn index_pfade(quellen: &Quellen) -> Vec<String> {
    use std::path::Path;

    // Ein gemeinsamer Legacy-Index kann Eintraege aller Scopes enthalten.
    let erste_wurzel = quellen.read_roots.values().next();
    if quellen.read_roots.len() != 3
        || (quellen.legacy
            && !quellen
                .read_roots
                .values()
                .all(|root| Some(root) == erste_wurzel))
    {
        return Vec::new();
    }
    quellen
        .read_roots
        .values()
        .filter_map(|root| {
            let basis = Wurzel::oeffnen(root).ok()?;
            basis.oeffne_datei(Path::new("INDEX.md")).ok()?;
            basis
                .pfad()
                .join("INDEX.md")
                .into_os_string()
                .into_string()
                .ok()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Erzeugt den kompakten SessionStart-Kontext aus den freigegebenen Wissensquellen.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn die Themenkarte der Wissensquellen nicht erstellt werden kann.
pub fn kontext_mit(quellen: &Quellen) -> Result<String, String> {
    let (karte, gesamt) = themenkarte(quellen)?;
    let pfade = index_pfade(quellen);
    #[cfg(not(windows))]
    let suche = {
        let wurzeln: BTreeSet<String> = quellen
            .read_roots
            .values()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        let wurzel_liste: Vec<String> = wurzeln.into_iter().collect();
        format!(
            "No INDEX.md found; search notes with rg under: {}",
            wurzel_liste.join(", ")
        )
    };
    #[cfg(windows)]
    let suche =
        "Search authorized notes with kalnor wissen search and read with kalnor wissen read."
            .to_owned();
    let abschluss = if pfade.is_empty() {
        suche
    } else {
        format!("Full index (read with absolute path): {}", pfade.join(", "))
    };

    Ok(format!(
        "## Kalnor-Wissen (SessionStart-Hook, kompakt)\n\n\
         Bei Fragen zu lokalen Projekten, Infrastruktur oder bereits dokumentierten Entscheidungen zuerst das Wissen pruefen (Brain First): 1. INDEX.md lesen, 2. passende Notiz lesen, 3. erst dann rg, 4. genau eine weitere Datei. Nicht erst experimentieren oder nach bekanntem Kontext fragen.\n\n\
         Themenkarte ({gesamt} Notizen, Gruppe Anzahl):\n\
         {karte}\n\n\
         {abschluss}\n"
    ))
}

/// Laedt `sources.json` und rendert den kompakten SessionStart-Kontext.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `sources.json` nicht geladen oder die Themenkarte nicht erstellt werden kann.
pub fn kontext_text() -> Result<String, String> {
    let quellen = quellen_laden()?;
    kontext_mit(&quellen)
}

/// CLI-Einstieg: gibt Kontext auf stdout aus; liefert stets Exit 0 (fail-open).
pub fn ausfuehren() -> i32 {
    match kontext_text() {
        Ok(text) => print!("{text}"),
        Err(_) => eprintln!("kalnor: knowledge sources unavailable; context omitted"),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    #[cfg(not(windows))]
    fn themenkarte_zaehlt_gruppen_und_archive_getrennt() {
        let t = tempfile::tempdir().unwrap();
        let w = t.path().join("wissen");
        for rel in [
            "private/projekte/a.md",
            "private/wissen/b.md",
            "private/archiv/alt.md",
            "public/kontext/c.md",
        ] {
            let p = w.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "---\ntitle: X\n---\n").unwrap();
        }
        fs::write(w.join("INDEX.md"), "# Index\n").unwrap();

        let mut read = BTreeMap::new();
        read.insert("private".to_owned(), w.clone());
        read.insert("public".to_owned(), w.clone());
        let q = Quellen {
            legacy: true,
            full_desktop: false,
            read_roots: read,
            write_roots: BTreeMap::new(),
            private_terms: Vec::new(),
            compact_types: Vec::new(),
            daily_dir: None,
            tracks_repos: BTreeMap::new(),
            embeddings: None,
        };
        let text = kontext_mit(&q).unwrap();
        assert!(
            text.contains("Themenkarte (4 Notizen, Gruppe Anzahl):"),
            "{text}"
        );
        assert!(text.contains("private: projekte 1, wissen 1"), "{text}");
        assert!(
            text.contains("Archives (1 notes) are not a current source."),
            "{text}"
        );
        assert!(
            text.contains("Full index (read with absolute path):"),
            "{text}"
        );
    }

    #[test]
    fn themenkarte_kappung_unter_800_bytes() {
        let t = tempfile::tempdir().unwrap();
        let w = t.path().join("wissen");
        for i in 0..80 {
            let p = w.join(format!("private/sehr-langer-gruppenname-{i:02}/n.md"));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x").unwrap();
        }
        let mut read = BTreeMap::new();
        read.insert("private".to_owned(), w);
        let q = Quellen {
            legacy: true,
            full_desktop: false,
            read_roots: read,
            write_roots: BTreeMap::new(),
            private_terms: Vec::new(),
            compact_types: Vec::new(),
            daily_dir: None,
            tracks_repos: BTreeMap::new(),
            embeddings: None,
        };
        let text = kontext_mit(&q).unwrap();
        assert!(text.contains("weitere kleine Gruppen:"), "{text}");
        assert!(text.len() < 2000, "laenge={}", text.len());
    }
}
