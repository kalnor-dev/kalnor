//! Validation helpers and project lookup for conversations and projects.

use super::*;

pub(super) fn text_pruefen(wert: &Value, max: usize, was: &'static str) -> Ergebnis<String> {
    let Some(text) = wert.as_str() else {
        return Err(Fehl::eingabe(was));
    };
    let text = text.trim();
    if text.is_empty() || text.chars().count() > max || text.chars().any(char::is_control) {
        return Err(Fehl::eingabe(was));
    }
    Ok(text.to_owned())
}

pub(super) fn symbol_pruefen(wert: &Value) -> Ergebnis<String> {
    match wert.as_str() {
        Some(name) if SYMBOLE.contains(&name) => Ok(name.to_owned()),
        _ => Err(Fehl::eingabe("Invalid icon")),
    }
}

/// Ordner eines Projekts: absolut, ohne `..`, kanonisch, wenn er existiert. Nicht der
/// Datenordner und nicht der Konfigurationsordner (dort liegen Zustand und Geheimnisse).
pub(super) fn ordner_pruefen(wert: &Value, daten: &Path) -> Ergebnis<String> {
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Invalid folder"));
    };
    let roh = roh.trim();
    // `~/x` ist die Anzeigeform der Liste (cwd_display); sie wird unter HOME aufgeloest.
    let erweitert = match roh.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(rest).to_string_lossy().into_owned()),
        None => Some(roh.to_owned()),
    };
    let Some(roh) = erweitert.as_deref() else {
        return Err(Fehl::eingabe("Invalid folder"));
    };
    if roh.is_empty() || roh.len() > MAX_PFAD || roh.contains('\0') || !roh.starts_with('/') {
        return Err(Fehl::eingabe("Invalid folder"));
    }
    if roh.split('/').any(|teil| teil == "..") {
        return Err(Fehl::eingabe("Invalid folder"));
    }
    let pfad: PathBuf = Path::new(roh)
        .components()
        .filter(|k| !matches!(k, std::path::Component::CurDir))
        .collect();
    let pfad = std::fs::canonicalize(&pfad).unwrap_or(pfad);
    let mut gesperrt = vec![daten.to_path_buf()];
    gesperrt.extend(crate::konfig::konfig_verzeichnis());
    for sperre in gesperrt {
        let sperre = std::fs::canonicalize(&sperre).unwrap_or(sperre);
        if pfad.starts_with(&sperre) {
            return Err(Fehl::eingabe("Folder is not allowed for projects"));
        }
    }
    if pfad == Path::new("/") {
        return Err(Fehl::eingabe("Invalid folder"));
    }
    Ok(pfad.to_string_lossy().into_owned())
}

pub(super) fn projekt_id_neu(p: &Projekte) -> Ergebnis<String> {
    for _ in 0..32 {
        let hex = kalnor_security::crypto::random_hex(5)
            .map_err(|_| Fehl::intern("Failed to generate project ID"))?;
        let id = format!("p_{hex}");
        if !p.projects.iter().any(|x| x.id == id) {
            return Ok(id);
        }
    }
    Err(Fehl::intern("Failed to generate unique project ID"))
}

pub(in crate::web) fn projekt_id_gueltig(id: &str) -> bool {
    id.len() == 12
        && id.starts_with("p_")
        && id[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn instructions_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Invalid instructions"));
    };
    if roh.len() > MAX_INSTRUCTIONS_BYTES
        || roh.contains('\0')
        || roh
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Fehl::eingabe("Invalid instructions"));
    }
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    Ok(Some(kalnor_security::filtern(getrimmt)))
}

pub(super) fn default_backend_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Invalid default backend"));
    };
    let name = roh.trim();
    if name.is_empty()
        || name.len() > 32
        || name.contains('\0')
        || name.chars().any(char::is_control)
        || crate::backend::Backend::parsen(Some(name)).is_err()
    {
        return Err(Fehl::eingabe("Invalid default backend"));
    }
    Ok(Some(name.to_owned()))
}

pub(super) fn default_model_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Invalid default model"));
    };
    let modell = roh.trim();
    if modell.is_empty()
        || modell.chars().count() > MAX_MODELL_ZEICHEN
        || modell.starts_with('-')
        || !modell.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Fehl::eingabe("Invalid default model"));
    }
    Ok(Some(modell.to_owned()))
}

pub(super) fn default_access_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    match wert.as_str() {
        Some(stufe) if ZUGRIFF_STUFEN.contains(&stufe) => Ok(Some(stufe.to_owned())),
        _ => Err(Fehl::eingabe("Invalid default access")),
    }
}

pub(super) fn default_mcp_pruefen(wert: &Value) -> Ergebnis<Vec<String>> {
    if wert.is_null() {
        return Ok(Vec::new());
    }
    let Some(liste) = wert.as_array() else {
        return Err(Fehl::eingabe("Invalid default MCP"));
    };
    if liste.len() > MAX_DEFAULT_MCP {
        return Err(Fehl::eingabe("Invalid default MCP"));
    }
    let mut aus = Vec::with_capacity(liste.len());
    let mut gesehen = HashSet::new();
    for eintrag in liste {
        let Some(name) = eintrag.as_str() else {
            return Err(Fehl::eingabe("Invalid default MCP"));
        };
        let ok = (1..=64).contains(&name.len())
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !ok {
            return Err(Fehl::eingabe("Invalid default MCP"));
        }
        if gesehen.insert(name.to_owned()) {
            aus.push(name.to_owned());
        }
    }
    Ok(aus)
}

pub(super) fn pinned_note_pfad_ok(pfad: &str) -> bool {
    if pfad.is_empty()
        || pfad.len() > MAX_PINNED_NOTE_PFAD
        || pfad.starts_with('/')
        || pfad.starts_with('~')
        || pfad.contains(['\\', ':', '\0'])
        || pfad.chars().any(char::is_control)
    {
        return false;
    }
    let teile: Vec<&str> = pfad.split('/').collect();
    !teile.is_empty()
        && teile.len() <= 16
        && teile
            .iter()
            .all(|t| !t.is_empty() && *t != "." && *t != ".." && !t.starts_with('.'))
}

pub(super) fn pinned_notes_pruefen(wert: &Value) -> Ergebnis<Vec<String>> {
    if wert.is_null() {
        return Ok(Vec::new());
    }
    let Some(liste) = wert.as_array() else {
        return Err(Fehl::eingabe("Invalid pinned notes"));
    };
    if liste.len() > MAX_PINNED_NOTES {
        return Err(Fehl::eingabe("Invalid pinned notes"));
    }
    let mut aus = Vec::with_capacity(liste.len());
    let mut gesehen = HashSet::new();
    for eintrag in liste {
        let Some(roh) = eintrag.as_str() else {
            return Err(Fehl::eingabe("Invalid pinned notes"));
        };
        let pfad = roh.trim();
        if !pinned_note_pfad_ok(pfad) {
            return Err(Fehl::eingabe("Invalid pinned notes"));
        }
        if gesehen.insert(pfad.to_owned()) {
            aus.push(pfad.to_owned());
        }
    }
    Ok(aus)
}

/// Haengt Projekt-Instruktionen als klar abgegrenzten, geheimnisgefilterten Block an.
pub(in crate::web) fn projekt_kontext_anhaengen(prompt: String, instructions: &str) -> String {
    let gefiltert = kalnor_security::filtern(instructions.trim());
    if gefiltert.is_empty() {
        return prompt;
    }
    format!("{prompt}\n\n{PROJEKT_KONTEXT_START}\n{gefiltert}\n{PROJEKT_KONTEXT_ENDE}")
}

/// Sucht ein Projekt nach ID (ohne die Datei anzulegen).
pub(in crate::web) fn projekt_finden_nach_id(daten: &Path, id: &str) -> Ergebnis<Option<Projekt>> {
    let p = projekte_laden(&Ort::neu(daten).projekte)?;
    Ok(p.projects.into_iter().find(|x| x.id == id))
}

/// Sucht das Projekt mit dem laengsten passenden Ordner-Praefix fuer `cwd`.
pub(in crate::web) fn projekt_finden_nach_ordner(daten: &Path, cwd: &Path) -> Option<Projekt> {
    let p = projekte_laden(&Ort::neu(daten).projekte).ok()?;
    projekt_nach_ordner_in(&p.projects, cwd).cloned()
}

pub(in crate::web) fn projekt_nach_ordner_in<'a>(
    projekte: &'a [Projekt],
    cwd: &Path,
) -> Option<&'a Projekt> {
    let kanon_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut treffer: Option<(usize, &'a Projekt)> = None;
    for p in projekte {
        let Some(ref ordner) = p.folder else {
            continue;
        };
        let basis = Path::new(ordner);
        let kanon_basis = std::fs::canonicalize(basis).unwrap_or_else(|_| basis.to_path_buf());
        if kanon_cwd == kanon_basis || kanon_cwd.starts_with(&kanon_basis) {
            let laenge = kanon_basis.as_os_str().len();
            if treffer.is_none_or(|(best, _)| laenge > best) {
                treffer = Some((laenge, p));
            }
        }
    }
    treffer.map(|(_, p)| p)
}

/// Lesezugriff fuer `inbox` ohne Dateien anzulegen.
pub(in crate::web) fn projekte_und_gespraeche_lesen(
    daten: &Path,
) -> Ergebnis<(Projekte, Option<Gespraeche>)> {
    let ort = Ort::neu(daten);
    let _sperre = SPERRE.lock().unwrap_or_else(|e| e.into_inner());
    let projekte = projekte_laden(&ort.projekte)?;
    let gespraeche = datei_lesen::<Gespraeche>(&pfad_gespraeche(&ort.daten))?;
    Ok((projekte, gespraeche))
}
