//! Ollama-Modelle ueber das Manifest zur Modell-Datei aufloesen (nur lesend).
//!
//! Ollama legt Manifeste unter `<Wurzel>/manifests/<Host>/<Namespace>/<Name>/<Tag>`
//! ab und die Schichten als Blobs unter `<Wurzel>/blobs/sha256-<Hash>`. Kalnor
//! liest nur das Manifest und bindet die Modell-Schicht (eine GGUF-Datei) lesend
//! ein; es schreibt nie in den Ollama-Ordner.

use std::path::{Path, PathBuf};

/// Medientyp der Modell-Schicht (GGUF).
const MODELL_SCHICHT: &str = "application/vnd.ollama.image.model";
/// Obergrenze eines Manifests.
const MANIFEST_GRENZE: u64 = 1024 * 1024;
/// Standard-Registry und -Namespace von Ollama.
const STANDARD_HOST: &str = "registry.ollama.ai";
const STANDARD_NAMESPACE: &str = "library";
/// Obergrenze beim Auflisten.
const LISTE_GRENZE: usize = 1000;

/// Wurzel des Ollama-Modellordners, die tatsaechlich Modelle enthaelt (sonst die erste
/// vorhandene). Eine leere Wurzel gewinnt nie gegen eine mit Modellen.
#[must_use]
pub fn modelle_wurzel() -> Option<PathBuf> {
    modelle_wurzeln().into_iter().next()
}

/// Alle vorhandenen Modellordner (mit `manifests/`), ohne Doppelte; Wurzeln mit Modellen
/// stehen vor leeren, sonst gilt die Suchreihenfolge: `OLLAMA_MODELS`, `~/.ollama/models`,
/// `/usr/share/ollama/.ollama/models`, `/var/lib/ollama`.
#[must_use]
pub fn modelle_wurzeln() -> Vec<PathBuf> {
    let mut kandidaten: Vec<PathBuf> = Vec::new();
    if let Some(wert) = std::env::var_os("OLLAMA_MODELS").filter(|w| !w.is_empty()) {
        kandidaten.push(PathBuf::from(wert));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        kandidaten.push(PathBuf::from(home).join(".ollama").join("models"));
    }
    kandidaten.extend(system_wurzeln());
    wurzeln_ordnen(kandidaten)
}

/// Feste Systemwurzeln (Systemdienst). Nur in Debug-Builds ersetzt
/// `KALNOR_OLLAMA_SYSTEMWURZELN` (`none` oder durch `:` getrennte Liste) sie, damit Tests
/// nie echte Systemordner sehen.
fn system_wurzeln() -> Vec<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(wert) = std::env::var_os("KALNOR_OLLAMA_SYSTEMWURZELN") {
        if wert == "none" {
            return Vec::new();
        }
        return std::env::split_paths(&wert).collect();
    }
    vec![
        PathBuf::from("/usr/share/ollama/.ollama/models"),
        PathBuf::from("/var/lib/ollama"),
    ]
}

fn wurzeln_ordnen(kandidaten: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut gesehen: Vec<PathBuf> = Vec::new();
    let mut mit: Vec<PathBuf> = Vec::new();
    let mut leer: Vec<PathBuf> = Vec::new();
    for pfad in kandidaten {
        if !pfad.join("manifests").is_dir() {
            continue;
        }
        let echt = std::fs::canonicalize(&pfad).unwrap_or_else(|_| pfad.clone());
        if gesehen.contains(&echt) {
            continue;
        }
        gesehen.push(echt);
        if installierte(&pfad).is_empty() {
            leer.push(pfad);
        } else {
            mit.push(pfad);
        }
    }
    mit.extend(leer);
    mit
}

fn teil_gueltig(teil: &str) -> bool {
    !teil.is_empty()
        && teil.len() <= 128
        && teil
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && teil
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Zerlegt `NAME[:TAG]` in (Host, Namespace, Name, Tag).
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn ein Namensbestandteil ungueltig ist oder zu
/// viele Pfadsegmente vorliegen.
pub fn name_zerlegen(spec: &str) -> Result<(String, String, String, String), String> {
    let (pfad, tag) = match spec.rsplit_once(':') {
        Some((pfad, tag)) if !tag.contains('/') => (pfad, tag),
        _ => (spec, "latest"),
    };
    let teile: Vec<&str> = pfad.split('/').collect();
    let (host, namespace, name) = match teile.as_slice() {
        [name] => (STANDARD_HOST, STANDARD_NAMESPACE, *name),
        [namespace, name] => (STANDARD_HOST, *namespace, *name),
        [host, namespace, name] => (*host, *namespace, *name),
        _ => return Err(format!("Ollama-Name {spec:?} ungültig")),
    };
    for teil in [host, namespace, name, tag] {
        if !teil_gueltig(teil) {
            return Err(format!(
                "Ollama-Name {spec:?} ungültig (erlaubt: Buchstaben, Ziffern, ., _, -)"
            ));
        }
    }
    Ok((
        host.to_owned(),
        namespace.to_owned(),
        name.to_owned(),
        tag.to_owned(),
    ))
}

fn blob_pfad(wurzel: &Path, digest: &str) -> Result<PathBuf, String> {
    let hex = digest
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("Digest {digest:?} nicht unterstützt"))?;
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("Digest {digest:?} ungültig"));
    }
    Ok(wurzel.join("blobs").join(format!("sha256-{hex}")))
}

/// Fehler mit fester Kategorie (Text nur fuer CLI und Log).
pub type ModellFehler = (super::Kategorie, String);

fn nicht_lesbar(text: String) -> ModellFehler {
    (super::Kategorie::ModellNichtLesbar, text)
}

/// Ordnet einen IO-Fehler zu: nur ENOENT/ENOTDIR/EACCES/EPERM/ELOOP heissen "nicht lesbar",
/// alles andere (EIO ...) ist ein Dateisystemfehler.
fn io_kategorie(fehler: &std::io::Error) -> super::Kategorie {
    use rustix::io::Errno;
    match fehler.raw_os_error().map(Errno::from_raw_os_error) {
        Some(Errno::NOENT | Errno::NOTDIR | Errno::ACCESS | Errno::PERM | Errno::LOOP) => {
            super::Kategorie::ModellNichtLesbar
        }
        _ => super::Kategorie::Dateisystem,
    }
}

fn io_fehler(fehler: &std::io::Error, text: String) -> ModellFehler {
    (io_kategorie(fehler), text)
}

fn ungueltig(text: String) -> ModellFehler {
    (super::Kategorie::ModellUngueltig, text)
}

/// Loest `NAME[:TAG]` (ohne `ollama:`) ueber das Manifest zur Modell-Datei auf.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn Name, Manifest oder Blob ungueltig sind oder das
/// Blob ausserhalb des Ollama-`blobs`-Ordners liegt.
pub fn aufloesen(name: &str, wurzel: &Path) -> Result<PathBuf, String> {
    aufloesen_kat(name, wurzel).map_err(|(_, text)| text)
}

fn aufloesen_kat(name: &str, wurzel: &Path) -> Result<PathBuf, ModellFehler> {
    let (host, namespace, modell, tag) = name_zerlegen(name).map_err(ungueltig)?;
    let manifest = wurzel
        .join("manifests")
        .join(&host)
        .join(&namespace)
        .join(&modell)
        .join(&tag);
    let meta = std::fs::metadata(&manifest).map_err(|fehler| {
        nicht_lesbar(format!("Ollama-Modell {name} nicht gefunden ({fehler})"))
    })?;
    if !meta.is_file() || meta.len() > MANIFEST_GRENZE {
        return Err(ungueltig(format!("Manifest von {name} unbrauchbar")));
    }
    let text = std::fs::read_to_string(&manifest).map_err(|fehler| {
        io_fehler(
            &fehler,
            format!("Manifest von {name} nicht lesbar: {fehler}"),
        )
    })?;
    let wert: serde_json::Value = serde_json::from_str(&text)
        .map_err(|fehler| ungueltig(format!("Manifest von {name} ungültig: {fehler}")))?;
    let schichten = wert
        .get("layers")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| ungueltig(format!("Manifest von {name} ohne Schichten")))?;
    let mut modell_digest: Option<&str> = None;
    for schicht in schichten {
        let typ = schicht
            .get("mediaType")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let digest = schicht.get("digest").and_then(serde_json::Value::as_str);
        if typ.contains("projector") || typ.contains("adapter") {
            return Err(ungueltig(format!(
                "Ollama-Modell {name} hat eine Projektor- oder Adapter-Schicht ({typ}); \
                 Vision und LoRA sind für verwaltete llama.cpp-Server noch nicht unterstützt"
            )));
        }
        if typ == MODELL_SCHICHT {
            if modell_digest.is_some() {
                return Err(ungueltig(format!(
                    "Manifest von {name} hat mehrere Modell-Schichten"
                )));
            }
            modell_digest = digest;
        }
    }
    let digest = modell_digest
        .ok_or_else(|| ungueltig(format!("Manifest von {name} ohne Modell-Schicht")))?;
    let blob = blob_pfad(wurzel, digest).map_err(ungueltig)?;
    // Das Blob muss eine regulaere Datei unter der Wurzel sein (kein Symlink hinaus).
    let kanonisch = std::fs::canonicalize(&blob).map_err(|fehler| {
        io_fehler(&fehler, format!("Modell-Datei von {name} fehlt ({fehler})"))
    })?;
    let basis = std::fs::canonicalize(wurzel.join("blobs"))
        .map_err(|fehler| io_fehler(&fehler, format!("blobs-Ordner fehlt ({fehler})")))?;
    if !kanonisch.starts_with(&basis) || !kanonisch.is_file() {
        return Err(ungueltig(format!(
            "Modell-Datei von {name} liegt nicht im blobs-Ordner von Ollama"
        )));
    }
    Ok(kanonisch)
}

/// Verzeichnisse und Dateien, die nie in die Huelle gelangen duerfen: die
/// geschuetzten Pfade von Kalnor plus die Anmeldeordner von claude und codex.
fn gesperrte_pfade() -> Result<Vec<(String, PathBuf)>, String> {
    let mut liste = crate::konfig::geschuetzte_pfade().map_err(|f| f.to_string())?;
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home = PathBuf::from(home);
        for unter in [".claude", ".codex", ".config/kalnor", ".ssh", ".gnupg"] {
            liste.push((format!("~/{unter}"), home.join(unter)));
        }
    }
    for (name, var) in [
        ("CODEX_HOME", "CODEX_HOME"),
        ("CLAUDE_CONFIG_DIR", "CLAUDE_CONFIG_DIR"),
    ] {
        if let Some(pfad) = std::env::var_os(var).filter(|p| !p.is_empty()) {
            liste.push((name.to_owned(), PathBuf::from(pfad)));
        }
    }
    Ok(liste)
}

/// Identitaet einer Datei (aus `fstat` auf dem geoeffneten Deskriptor). Die Huelle
/// bekommt nur den Pfad; nach ihrem Start wird die eingebundene Datei dagegen
/// verglichen (siehe `lauf::huelle_pruefen`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ident {
    /// Geraetenummer des Dateisystems (`st_dev`).
    pub dev: u64,
    /// Inode-Nummer der Datei (`st_ino`).
    pub ino: u64,
    /// Dateigroesse in Bytes (`st_size`).
    pub size: u64,
    /// Letzte Aenderungszeit in Nanosekunden seit Unix-Epoche.
    pub mtime_ns: i128,
}

impl Ident {
    /// Identitaet aus Metadaten.
    #[must_use]
    pub fn aus_meta(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        }
    }
}

/// Prueft die aufgeloeste (kanonische) Datei: regulaere Datei mit GGUF-Magic, nicht in
/// einem geschuetzten Pfad. Die Pruefung gilt dem Ziel, nie dem Namen des Verweises.
/// Liefert die Identitaet der geoeffneten Datei.
fn ziel_pruefen(angabe: &str, kanonisch: &Path) -> Result<(Ident, std::fs::File), ModellFehler> {
    let gesperrt = gesperrte_pfade().map_err(ungueltig)?;
    crate::konfig::ueberschneidung_pruefen(
        &[("Modell-Datei".to_owned(), kanonisch.to_path_buf())],
        &gesperrt,
        "Modell der llama.cpp-Hülle",
    )
    .map_err(|_| {
        ungueltig(format!(
            "Modell {angabe:?}: Ziel liegt in einem geschützten Ordner"
        ))
    })?;
    let mut datei = std::fs::File::open(kanonisch).map_err(|fehler| {
        io_fehler(
            &fehler,
            format!("Modell {angabe:?} nicht lesbar ({fehler})"),
        )
    })?;
    let meta = datei
        .metadata()
        .map_err(|fehler| io_fehler(&fehler, format!("Modell {angabe:?}: {fehler}")))?;
    if !meta.is_file() {
        return Err(ungueltig(format!(
            "Modell {angabe:?} ist keine reguläre Datei"
        )));
    }
    gguf_magic_pruefen(&mut datei, angabe).map_err(ungueltig)?;
    Ok((Ident::aus_meta(&meta), datei))
}

/// Liest die ersten vier Bytes und verlangt den GGUF-Magic.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die Datei kuerzer als 4 Bytes ist oder nicht mit
/// `GGUF` beginnt.
pub fn gguf_magic_pruefen(datei: &mut std::fs::File, angabe: &str) -> Result<(), String> {
    let mut magic = [0u8; 4];
    std::io::Read::read_exact(datei, &mut magic)
        .map_err(|_| format!("Modell {angabe:?}: Datei zu kurz"))?;
    if &magic != b"GGUF" {
        return Err(format!("Modell {angabe:?}: keine GGUF-Datei (Magic fehlt)"));
    }
    Ok(())
}

/// Loest eine Modellangabe auf: `ollama:NAME:TAG` oder absoluter Pfad zu `.gguf`.
/// Das Ergebnis ist kanonisch, eine reguläre GGUF-Datei und nicht geschuetzt.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die Angabe nicht aufgeloest werden kann, keine
/// regulaere GGUF-Datei ist oder in einem geschuetzten Ordner liegt.
pub fn modell_datei(angabe: &str) -> Result<PathBuf, String> {
    modell_datei_ident(angabe).map(|(pfad, _)| pfad)
}

/// Eine geprueft aufgeloeste Modell-Datei: kanonischer Pfad, Identitaet und der
/// geoeffnete Deskriptor, auf dem geprueft wurde (Quelle fuer den Klon in `bindung`).
#[derive(Debug)]
pub struct Geprueft {
    /// Kanonischer Pfad der geprueften Datei.
    pub pfad: PathBuf,
    /// Identitaet (`dev`, `ino`, Groesse, `mtime_ns`) beim Pruefzeitpunkt.
    pub ident: Ident,
    /// Offener Dateideskriptor auf die gepruefte Datei.
    pub datei: std::fs::File,
}

/// Wie [`modell_datei`], mit Identitaet und geoeffnetem Deskriptor der geprueften Datei.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die Datei fehlt, nicht lesbar ist, keine
/// regulaere GGUF-Datei ist oder in einem geschuetzten Ordner liegt.
pub fn modell_datei_geprueft(angabe: &str) -> Result<Geprueft, String> {
    modell_datei_kategorisiert(angabe).map_err(|(_, text)| text)
}

/// Wie [`modell_datei_geprueft`], mit Fehlerkategorie (nicht lesbar oder ungueltig).
///
/// # Errors
/// Gibt [`ModellFehler`] mit passender [`super::Kategorie`] zurueck, wenn Aufloesung,
/// Zugriffsschutzpruefung oder GGUF-Magic-Pruefung fehlschlagen.
pub fn modell_datei_kategorisiert(angabe: &str) -> Result<Geprueft, ModellFehler> {
    let pfad = modell_datei_roh(angabe)?;
    let (ident, datei) = ziel_pruefen(angabe, &pfad)?;
    Ok(Geprueft { pfad, ident, datei })
}

/// Wie [`modell_datei`], mit der Identitaet der geprueften Datei.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die Datei nicht aufgeloest oder geprueft werden
/// kann.
pub fn modell_datei_ident(angabe: &str) -> Result<(PathBuf, Ident), String> {
    modell_datei_geprueft(angabe).map(|g| (g.pfad, g.ident))
}

fn modell_datei_roh(angabe: &str) -> Result<PathBuf, ModellFehler> {
    if let Some(name) = angabe.strip_prefix("ollama:") {
        let wurzeln = modelle_wurzeln();
        if wurzeln.is_empty() {
            return Err(nicht_lesbar(
                "Ollama-Modellordner nicht gefunden (OLLAMA_MODELS, ~/.ollama/models, /usr/share/ollama/.ollama/models, /var/lib/ollama)"
                    .to_owned(),
            ));
        }
        // Die Wurzel, in der das Manifest liegt, gewinnt; ihr Fehler (kaputtes Manifest,
        // fehlender Blob) zaehlt mehr als "nicht gefunden" anderer Wurzeln.
        let mut fehler: Option<ModellFehler> = None;
        for wurzel in &wurzeln {
            match aufloesen_kat(name, wurzel) {
                Ok(pfad) => return Ok(pfad),
                Err(f) => {
                    let nur_fehlend = f.1.contains("nicht gefunden");
                    if fehler.is_none()
                        || (!nur_fehlend
                            && fehler
                                .as_ref()
                                .is_some_and(|e| e.1.contains("nicht gefunden")))
                    {
                        fehler = Some(f);
                    }
                }
            }
        }
        return Err(fehler.unwrap_or_else(|| ungueltig(String::new())));
    }
    let pfad = Path::new(angabe);
    if !pfad.is_absolute() {
        return Err(ungueltig(format!(
            "Modell {angabe:?}: erwartet ollama:NAME:TAG oder einen absoluten Pfad zu einer .gguf-Datei"
        )));
    }
    if pfad.extension().is_none_or(|ende| ende != "gguf") {
        return Err(ungueltig(format!(
            "Modell {angabe:?}: Dateiendung .gguf erwartet"
        )));
    }
    let kanonisch = std::fs::canonicalize(pfad).map_err(|fehler| {
        io_fehler(
            &fehler,
            format!("Modell-Datei {angabe} nicht lesbar ({fehler})"),
        )
    })?;
    if !kanonisch.is_file() {
        return Err(ungueltig(format!("Modell {angabe:?} ist keine Datei")));
    }
    // Die Endung gilt dem Ziel eines Verweises, nicht seinem Namen.
    if kanonisch.extension().is_none_or(|ende| ende != "gguf") {
        return Err(ungueltig(format!(
            "Modell {angabe:?}: Ziel hat nicht die Endung .gguf"
        )));
    }
    Ok(kanonisch)
}

/// Ollama-Modelle (`name:tag`), die als Manifest vorliegen; ohne Vision/LoRA-Schichten
/// kaemen sie in Frage, die Pruefung geschieht erst beim Aufloesen.
#[must_use]
pub fn installierte(wurzel: &Path) -> Vec<String> {
    let mut ergebnis = Vec::new();
    let basis = wurzel.join("manifests");
    let Ok(hosts) = std::fs::read_dir(&basis) else {
        return ergebnis;
    };
    for host in hosts.flatten() {
        let host_name = host.file_name().to_string_lossy().into_owned();
        for namespace in std::fs::read_dir(host.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let ns_name = namespace.file_name().to_string_lossy().into_owned();
            for modell in std::fs::read_dir(namespace.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let m_name = modell.file_name().to_string_lossy().into_owned();
                for tag in std::fs::read_dir(modell.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    if !tag.path().is_file() {
                        continue;
                    }
                    let t_name = tag.file_name().to_string_lossy().into_owned();
                    let kurz = match (host_name.as_str(), ns_name.as_str()) {
                        (STANDARD_HOST, STANDARD_NAMESPACE) => m_name.clone(),
                        (STANDARD_HOST, _) => format!("{ns_name}/{m_name}"),
                        _ => format!("{host_name}/{ns_name}/{m_name}"),
                    };
                    let eintrag = format!("{kurz}:{t_name}");
                    if name_zerlegen(&eintrag).is_ok() {
                        ergebnis.push(eintrag);
                    }
                    if ergebnis.len() >= LISTE_GRENZE {
                        ergebnis.sort();
                        return ergebnis;
                    }
                }
            }
        }
    }
    ergebnis.sort();
    ergebnis
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn wurzel(manifest: &str) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let ordner = t
            .path()
            .join("manifests/registry.ollama.ai/library/qwen3-coder");
        std::fs::create_dir_all(&ordner).unwrap();
        std::fs::write(ordner.join("30b"), manifest).unwrap();
        std::fs::create_dir_all(t.path().join("blobs")).unwrap();
        std::fs::write(
            t.path().join("blobs").join(format!("sha256-{HEX}")),
            b"GGUF",
        )
        .unwrap();
        t
    }

    #[test]
    fn leere_wurzel_gewinnt_nie_gegen_wurzel_mit_modellen() {
        let leer = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(leer.path().join("manifests")).unwrap();
        let voll = wurzel(&manifest(&schicht(MODELL_SCHICHT, HEX)));
        let ohne = tempfile::tempdir().unwrap();
        let ordnung = wurzeln_ordnen(vec![
            leer.path().to_owned(),
            ohne.path().to_owned(),
            voll.path().to_owned(),
            voll.path().join("."),
        ]);
        assert_eq!(
            ordnung,
            vec![voll.path().to_owned(), leer.path().to_owned()]
        );
        assert_eq!(
            installierte(&ordnung[0]),
            vec!["qwen3-coder:30b".to_owned()]
        );
        assert!(aufloesen("qwen3-coder:30b", &ordnung[0]).is_ok());
        assert!(aufloesen("qwen3-coder:30b", &ordnung[1]).is_err());
    }

    fn manifest(schichten: &str) -> String {
        format!(r#"{{"schemaVersion":2,"layers":[{schichten}]}}"#)
    }

    fn schicht(typ: &str, hex: &str) -> String {
        format!(r#"{{"mediaType":"{typ}","digest":"sha256:{hex}","size":4}}"#)
    }

    #[test]
    fn manifest_fuehrt_zur_modell_datei() {
        let m = manifest(&format!(
            "{},{}",
            schicht("application/vnd.ollama.image.template", &"a".repeat(64)),
            schicht("application/vnd.ollama.image.model", HEX)
        ));
        let t = wurzel(&m);
        let pfad = aufloesen("qwen3-coder:30b", t.path()).unwrap();
        assert!(pfad.ends_with(format!("blobs/sha256-{HEX}")));
        assert_eq!(std::fs::read(&pfad).unwrap(), b"GGUF");
        let liste = installierte(t.path());
        assert_eq!(liste, vec!["qwen3-coder:30b".to_owned()]);
    }

    #[test]
    fn projektor_und_adapter_werden_abgelehnt() {
        for typ in [
            "application/vnd.ollama.image.projector",
            "application/vnd.ollama.image.adapter",
        ] {
            let m = manifest(&format!(
                "{},{}",
                schicht("application/vnd.ollama.image.model", HEX),
                schicht(typ, HEX)
            ));
            let t = wurzel(&m);
            let fehler = aufloesen("qwen3-coder:30b", t.path()).unwrap_err();
            assert!(fehler.contains("Projektor- oder Adapter"), "{fehler}");
        }
    }

    #[test]
    fn kaputte_manifeste_und_namen_werden_abgelehnt() {
        let t = wurzel("{kaputt");
        assert!(aufloesen("qwen3-coder:30b", t.path()).is_err());
        let t = wurzel(&manifest(&schicht(
            "application/vnd.ollama.image.model",
            "zz",
        )));
        assert!(
            aufloesen("qwen3-coder:30b", t.path())
                .unwrap_err()
                .contains("Digest")
        );
        let t = wurzel(&manifest(&schicht(
            "application/vnd.ollama.image.model",
            &"b".repeat(64),
        )));
        assert!(
            aufloesen("qwen3-coder:30b", t.path())
                .unwrap_err()
                .contains("fehlt")
        );
        let t = wurzel(&manifest(""));
        assert!(
            aufloesen("qwen3-coder:30b", t.path())
                .unwrap_err()
                .contains("Modell-Schicht")
        );
        for schlecht in ["../x:1", "a/b/c/d:1", "x:../y", "", "x y:1", "/abs:1"] {
            assert!(name_zerlegen(schlecht).is_err(), "{schlecht}");
        }
        assert!(aufloesen("fehlt:1", t.path()).is_err());
    }

    #[test]
    fn namen_werden_zerlegt() {
        assert_eq!(
            name_zerlegen("qwen3:8b").unwrap(),
            (
                "registry.ollama.ai".into(),
                "library".into(),
                "qwen3".into(),
                "8b".into()
            )
        );
        assert_eq!(name_zerlegen("llama3").unwrap().3, "latest");
        assert_eq!(
            name_zerlegen("hf.co/user/repo:Q4_K_M").unwrap(),
            (
                "hf.co".into(),
                "user".into(),
                "repo".into(),
                "Q4_K_M".into()
            )
        );
    }

    #[test]
    fn blob_als_symlink_hinaus_wird_abgelehnt() {
        let m = manifest(&schicht("application/vnd.ollama.image.model", HEX));
        let t = wurzel(&m);
        let blob = t.path().join("blobs").join(format!("sha256-{HEX}"));
        std::fs::remove_file(&blob).unwrap();
        let aussen = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink(aussen.path(), &blob).unwrap();
        assert!(
            aufloesen("qwen3-coder:30b", t.path())
                .unwrap_err()
                .contains("nicht im blobs")
        );
    }

    #[test]
    fn io_fehler_nach_errno() {
        let e = |n| std::io::Error::from_raw_os_error(n);
        for n in [libc_enoent(), 20, 13, 1, 40] {
            assert_eq!(
                io_kategorie(&e(n)),
                super::super::Kategorie::ModellNichtLesbar,
                "errno {n}"
            );
        }
        for n in [5, 28, 12] {
            assert_eq!(
                io_kategorie(&e(n)),
                super::super::Kategorie::Dateisystem,
                "errno {n}"
            );
        }
        assert_eq!(
            io_kategorie(&std::io::Error::other("x")),
            super::super::Kategorie::Dateisystem
        );
    }

    fn libc_enoent() -> i32 {
        2
    }

    #[test]
    fn pfad_modelle_brauchen_absolut_und_gguf() {
        assert!(modell_datei("relativ.gguf").is_err());
        assert!(modell_datei("/tmp/x.bin").is_err());
        assert!(modell_datei("/nicht/da/x.gguf").is_err());
    }
}
