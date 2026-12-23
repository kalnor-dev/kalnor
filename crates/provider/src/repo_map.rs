//! Deterministische Struktur- und Symbolkarte (`repo_map`) fuer das Werkzeug-Kind.
//!
//! Erzeugt eine kompakte Uebersicht aus Dateibaum und Top-Level-Symbolen/Signaturen
//! (Rust, TypeScript/JavaScript, Python, C#, Go) ohne externe Parser-Abhaengigkeiten.
//! Respektiert strikt Pfad- und Symlink-Grenzen, ignoriert Standard-Cache- und
//! geschuetzte Ordner sowie Geheimnisdateien und kappt deterministisch auf ein
//! konfigurierbares Zeichenbudget.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::geheimnisdatei::{GESPERRT_TEXT, ist_geheimnisdatei};
use crate::werkzeug::{WerkzeugAnfrage, WerkzeugAntwort};

/// Standard-Zeichenbudget fuer `repo_map` (~12 KiB / ~3k Tokens).
pub const STANDARD_MAX_ZEICHEN: usize = 12 * 1024;

/// Untere Grenze fuer `max_chars`.
pub const MIN_MAX_ZEICHEN: usize = 512;

/// Obere Grenze fuer `max_chars` (64 KiB).
pub const MAX_MAX_ZEICHEN: usize = 64 * 1024;

/// Standard-Verzeichnistiefe.
pub const STANDARD_MAX_TIEFE: usize = 12;

/// Maximale Anzahl durchsuchter Dateien je Aufruf.
const MAX_DATEIEN_GESCANNT: usize = 5_000;

/// Maximale Dateigroesse fuer die Symbolextraktion (512 KiB).
const MAX_DATEI_BYTES_SYMBOLE: u64 = 512 * 1024;

/// Maximale Anzahl extrahierter Symbole je Datei.
const MAX_SYMBOLE_PRO_DATEI: usize = 40;

/// Maximale Zeichenlaenge einer einzelnen Signaturzeile.
const MAX_SIGNATUR_ZEICHEN: usize = 120;

/// Maximale Anzahl Zeilen, ueber die eine mehrzeilige Signatur zusammengesetzt wird.
const MAX_SIGNATUR_ZEILEN: usize = 4;

/// Verzeichnisse, die `repo_map` immer ueberspringt (Caches, VCS, geschuetzte Ordner).
const IGNORIERTE_ORDNER: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".mypy_cache",
    ".pytest_cache",
    ".ssh",
    ".gnupg",
    ".aws",
    ".gcloud",
    ".docker",
    ".secrets",
    "secrets",
];

/// Geschuetzte Ordnernamen, die auch als direktes Ziel abgelehnt werden.
const GESPERRTE_ZIEL_ORDNER: &[&str] = &[
    ".git", ".ssh", ".gnupg", ".aws", ".gcloud", ".docker", ".secrets", "secrets",
];

/// Konfiguration fuer einen `repo_map`-Lauf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepoMapOptionen {
    /// Maximale Ausgabegroesse in Zeichen.
    pub max_zeichen: usize,
    /// Maximale Verzeichnistiefe relativ zum Startpfad.
    pub max_tiefe: usize,
    /// Ob Geheimnisdateien sichtbar sind (`--allow-secret-files`).
    pub geheimnisdateien_frei: bool,
}

impl Default for RepoMapOptionen {
    fn default() -> Self {
        Self {
            max_zeichen: STANDARD_MAX_ZEICHEN,
            max_tiefe: STANDARD_MAX_TIEFE,
            geheimnisdateien_frei: false,
        }
    }
}

/// Fuehrt das Built-in-Werkzeug `repo_map` fuer eine `WerkzeugAnfrage` aus.
///
/// # Errors
///
/// Liefert eine verstaendliche Fehlermeldung, wenn der Startpfad ungueltig,
/// geschuetzt oder nicht lesbar ist.
pub fn ausfuehren(basis: &Path, anfrage: &WerkzeugAnfrage) -> Result<WerkzeugAntwort, String> {
    let ziel = if anfrage.pfad.trim().is_empty() {
        "."
    } else {
        anfrage.pfad.as_str()
    };
    let max_zeichen = match anfrage.max_chars {
        Some(wert) => usize::try_from(wert)
            .unwrap_or(MAX_MAX_ZEICHEN)
            .clamp(MIN_MAX_ZEICHEN, MAX_MAX_ZEICHEN),
        None => STANDARD_MAX_ZEICHEN,
    };
    let max_tiefe = match anfrage.max_depth {
        Some(wert) => usize::try_from(wert)
            .unwrap_or(STANDARD_MAX_TIEFE)
            .clamp(1, 32),
        None => STANDARD_MAX_TIEFE,
    };
    let optionen = RepoMapOptionen {
        max_zeichen,
        max_tiefe,
        geheimnisdateien_frei: anfrage.geheimnisdateien_frei,
    };
    let (inhalt, gekuerzt) = repo_map_erzeugen(basis, ziel, optionen)?;
    let mut antwort = WerkzeugAntwort::erfolg(inhalt);
    if gekuerzt {
        antwort.gekuerzt = true;
        antwort.hinweis = Some(format!("repo_map wurde auf {max_zeichen} Zeichen begrenzt"));
    }
    Ok(antwort)
}

/// Erzeugt die deterministische Struktur- und Symbolkarte fuer `relativ` unterhalb von `basis`.
/// Gibt `(text, gekuerzt)` zurueck.
///
/// # Errors
///
/// Liefert eine Fehlermeldung, wenn `relativ` ausserhalb von `basis` liegt,
/// eine gesperrte Geheimnisdatei bzw. ein geschuetztes Verzeichnis trifft oder
/// das Einlesen fehlschlaegt.
pub fn repo_map_erzeugen(
    basis: &Path,
    relativ: &str,
    optionen: RepoMapOptionen,
) -> Result<(String, bool), String> {
    let start = sicherer_startpfad(basis, relativ)?;
    if !optionen.geheimnisdateien_frei && start.is_file() && pfad_geheimnis(basis, relativ, &start)
    {
        return Err(GESPERRT_TEXT.to_owned());
    }
    if ist_gesperrtes_ziel(basis, relativ, &start) {
        return Err("Pfad liegt in einem geschützten Verzeichnis".to_owned());
    }

    let (dateien, uebersprungene_geheimnisse, scan_gekappt) =
        dateien_sammeln(basis, &start, optionen)?;

    let anzeige_ziel = normalisiere_anzeigeziel(relativ);
    let budget = optionen.max_zeichen.clamp(MIN_MAX_ZEICHEN, MAX_MAX_ZEICHEN);
    let gesamt = dateien.len();

    let mut kopf = format!("# repo_map: {anzeige_ziel} ({gesamt} Dateien");
    if scan_gekappt {
        kopf.push_str(", Scan-Limit erreicht");
    }
    kopf.push(')');

    if dateien.is_empty() {
        let mut text = format!("{kopf}\n(keine Dateien)");
        if uebersprungene_geheimnisse > 0 {
            text.push_str(&format!(
                "\n({uebersprungene_geheimnisse} Geheimnisdatei(en) übersprungen)"
            ));
        }
        return Ok((kuerze_auf_zeichen(&text, budget), false));
    }

    // Platz fuer moeglichen Kuerzungs- und Geheimnis-Footer reservieren, damit
    // das Ergebnis das konfigurierte Zeichenbudget deterministisch einhaelt.
    let footer_reserve = 180_usize.min(budget / 2);
    let inhalts_grenze = budget.saturating_sub(footer_reserve);

    let mut ausgabe = kopf;
    let mut zeichen_aktuell = ausgabe.chars().count();
    let mut angezeigt = 0_usize;
    let mut gekuerzt = scan_gekappt;

    for datei in &dateien {
        let rel = relativer_pfad(basis, datei);
        let datei_zeile = format!("\n{rel}");
        let datei_len = datei_zeile.chars().count();

        if zeichen_aktuell + datei_len > inhalts_grenze {
            gekuerzt = true;
            break;
        }
        ausgabe.push_str(&datei_zeile);
        zeichen_aktuell += datei_len;
        angezeigt += 1;

        let symbole = symbole_aus_datei(datei);
        let mut weggelassene_symbole = 0_usize;
        for (idx, symbol) in symbole.iter().enumerate() {
            let sym_zeile = format!("\n  {symbol}");
            let sym_len = sym_zeile.chars().count();
            if zeichen_aktuell + sym_len > inhalts_grenze {
                weggelassene_symbole = symbole.len() - idx;
                gekuerzt = true;
                break;
            }
            ausgabe.push_str(&sym_zeile);
            zeichen_aktuell += sym_len;
        }
        if weggelassene_symbole > 0 {
            let hinweis = format!("\n  ... (+{weggelassene_symbole} weitere Symbole)");
            let hinweis_len = hinweis.chars().count();
            if zeichen_aktuell + hinweis_len <= inhalts_grenze {
                ausgabe.push_str(&hinweis);
            }
            break;
        }
    }

    if gekuerzt {
        let footer = format!(
            "\n[... repo_map bei {budget} Zeichen gekürzt; {angezeigt} von {gesamt} Dateien angezeigt; grenze path oder max_chars ein]"
        );
        if ausgabe.chars().count() + footer.chars().count() <= budget {
            ausgabe.push_str(&footer);
        }
    }
    if uebersprungene_geheimnisse > 0 {
        let hinweis = format!("\n({uebersprungene_geheimnisse} Geheimnisdatei(en) übersprungen)");
        if ausgabe.chars().count() + hinweis.chars().count() <= budget {
            ausgabe.push_str(&hinweis);
        }
    }

    Ok((kuerze_auf_zeichen(&ausgabe, budget), gekuerzt))
}

fn sicherer_startpfad(basis: &Path, relativ: &str) -> Result<PathBuf, String> {
    if relativ.is_empty() {
        return Err("Pfad fehlt".to_owned());
    }
    if relativ.contains('\0') {
        return Err("Pfad enthält unzulässige NUL-Bytes".to_owned());
    }
    let pfad = Path::new(relativ);
    if pfad.is_absolute() || pfad.has_root() {
        return Err("Pfad muss relativ zum Arbeitsverzeichnis sein".to_owned());
    }
    if pfad.components().any(|k| k == Component::ParentDir) {
        return Err("Pfad darf keine ..-Komponente enthalten".to_owned());
    }
    let ungeprueft = basis.join(pfad);
    let kanonisch =
        fs::canonicalize(&ungeprueft).map_err(|fehler| format!("Pfad nicht lesbar: {fehler}"))?;
    if !kanonisch.starts_with(basis) {
        return Err("Pfad verlässt das Arbeitsverzeichnis".to_owned());
    }
    Ok(kanonisch)
}

fn ist_gesperrtes_ziel(basis: &Path, angefragt: &str, kanonisch: &Path) -> bool {
    let hat_gesperrt = |p: &Path| {
        p.components().any(|k| {
            k.as_os_str()
                .to_str()
                .is_some_and(|name| GESPERRTE_ZIEL_ORDNER.contains(&name))
        })
    };
    let rel_kanonisch = kanonisch.strip_prefix(basis).unwrap_or(kanonisch);
    hat_gesperrt(Path::new(angefragt)) || hat_gesperrt(rel_kanonisch)
}

fn pfad_geheimnis(basis: &Path, angefragt: &str, aufgeloest: &Path) -> bool {
    ist_geheimnisdatei(Path::new(angefragt))
        || ist_geheimnisdatei(aufgeloest.strip_prefix(basis).unwrap_or(aufgeloest))
}

fn ist_ignoriert_ordner(name: &str) -> bool {
    IGNORIERTE_ORDNER.contains(&name)
}

fn dateien_sammeln(
    basis: &Path,
    start: &Path,
    optionen: RepoMapOptionen,
) -> Result<(Vec<PathBuf>, usize, bool), String> {
    let mut dateien = Vec::new();
    let mut uebersprungen = 0_usize;
    let mut scan_gekappt = false;
    let mut besucht = HashSet::new();

    if start.is_file() {
        if !optionen.geheimnisdateien_frei && pfad_geheimnis(basis, "", start) {
            uebersprungen += 1;
        } else {
            dateien.push(start.to_path_buf());
        }
        return Ok((dateien, uebersprungen, false));
    }

    sammle_rekursiv(
        basis,
        start,
        0,
        optionen,
        &mut besucht,
        &mut dateien,
        &mut uebersprungen,
        &mut scan_gekappt,
    )?;

    dateien.sort_by_key(|a| relativer_pfad(basis, a));
    dateien.dedup();
    Ok((dateien, uebersprungen, scan_gekappt))
}

#[allow(clippy::too_many_arguments)]
fn sammle_rekursiv(
    basis: &Path,
    ordner: &Path,
    tiefe: usize,
    optionen: RepoMapOptionen,
    besucht: &mut HashSet<PathBuf>,
    dateien: &mut Vec<PathBuf>,
    uebersprungen: &mut usize,
    scan_gekappt: &mut bool,
) -> Result<(), String> {
    if dateien.len() >= MAX_DATEIEN_GESCANNT {
        *scan_gekappt = true;
        return Ok(());
    }
    if !besucht.insert(ordner.to_path_buf()) {
        return Ok(());
    }

    let mut eintraege: Vec<(String, PathBuf)> = Vec::new();
    let leser = fs::read_dir(ordner)
        .map_err(|fehler| format!("Verzeichnis nicht lesbar ({}): {fehler}", ordner.display()))?;
    for eintrag in leser {
        let eintrag = eintrag.map_err(|fehler| format!("Eintrag nicht lesbar: {fehler}"))?;
        let name = eintrag.file_name().to_string_lossy().into_owned();
        eintraege.push((name, eintrag.path()));
    }
    eintraege.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, kind_pfad) in eintraege {
        if dateien.len() >= MAX_DATEIEN_GESCANNT {
            *scan_gekappt = true;
            break;
        }
        let Ok(sym_meta) = fs::symlink_metadata(&kind_pfad) else {
            continue;
        };
        let ist_symlink = sym_meta.file_type().is_symlink();
        let kanonisch = match fs::canonicalize(&kind_pfad) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if !kanonisch.starts_with(basis) {
            // Symlink zeigt aus dem Arbeitsverzeichnis heraus: strikt ignorieren.
            continue;
        }
        if kanonisch.is_dir() {
            let ignoriert = ist_ignoriert_ordner(&name)
                || kanonisch
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(ist_ignoriert_ordner);
            if ignoriert {
                continue;
            }
            if tiefe < optionen.max_tiefe {
                sammle_rekursiv(
                    basis,
                    &kanonisch,
                    tiefe + 1,
                    optionen,
                    besucht,
                    dateien,
                    uebersprungen,
                    scan_gekappt,
                )?;
            }
        } else if kanonisch.is_file() {
            let rel_roh = kind_pfad.strip_prefix(basis).unwrap_or(&kind_pfad);
            let rel_kan = kanonisch.strip_prefix(basis).unwrap_or(&kanonisch);
            if !optionen.geheimnisdateien_frei
                && (ist_geheimnisdatei(rel_roh) || ist_geheimnisdatei(rel_kan))
            {
                *uebersprungen += 1;
                continue;
            }
            // Bei internem Symlink auf normale Datei den kanonischen Pfad nehmen,
            // damit Duplikate deterministisch entfallen.
            let _ = ist_symlink;
            dateien.push(kanonisch);
        }
    }
    Ok(())
}

fn relativer_pfad(basis: &Path, pfad: &Path) -> String {
    pfad.strip_prefix(basis)
        .unwrap_or(pfad)
        .to_string_lossy()
        .replace('\\', "/")
}

fn normalisiere_anzeigeziel(relativ: &str) -> String {
    let sauber = relativ.trim().trim_end_matches('/');
    if sauber.is_empty() {
        ".".to_owned()
    } else {
        sauber.to_owned()
    }
}

fn kuerze_auf_zeichen(text: &str, max_zeichen: usize) -> String {
    if text.chars().count() <= max_zeichen {
        return text.to_owned();
    }
    text.chars().take(max_zeichen).collect()
}

/// Sprache fuer die deterministische Symbolextraktion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sprache {
    Rust,
    TypeScriptJs,
    Python,
    CSharp,
    Go,
}

fn sprache_erkennen(pfad: &Path) -> Option<Sprache> {
    let endung = pfad.extension()?.to_str()?.to_ascii_lowercase();
    match endung.as_str() {
        "rs" => Some(Sprache::Rust),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Some(Sprache::TypeScriptJs),
        "py" | "pyi" => Some(Sprache::Python),
        "cs" => Some(Sprache::CSharp),
        "go" => Some(Sprache::Go),
        _ => None,
    }
}

/// Liest eine Datei (falls klein genug und Text) und extrahiert Top-Level-Symbole.
fn symbole_aus_datei(pfad: &Path) -> Vec<String> {
    let Some(sprache) = sprache_erkennen(pfad) else {
        return Vec::new();
    };
    let Ok(meta) = fs::metadata(pfad) else {
        return Vec::new();
    };
    if meta.len() == 0 || meta.len() > MAX_DATEI_BYTES_SYMBOLE {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(pfad) else {
        return Vec::new();
    };
    if bytes.iter().take(4096).any(|&b| b == 0) {
        return Vec::new();
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Vec::new();
    };
    extrahiere_symbole(&text, sprache)
}

/// Extrahiert deterministisch Top-Level-Symbole/Signaturen fuer die erkannte Sprache.
fn extrahiere_symbole(text: &str, sprache: Sprache) -> Vec<String> {
    let zeilen: Vec<&str> = text.lines().collect();
    match sprache {
        Sprache::Rust => extrahiere_rust(&zeilen),
        Sprache::TypeScriptJs => extrahiere_ts_js(&zeilen),
        Sprache::Python => extrahiere_python(&zeilen),
        Sprache::CSharp => extrahiere_csharp(&zeilen),
        Sprache::Go => extrahiere_go(&zeilen),
    }
}

/// Entfernt Zeilenkommentare (`// ...`) ausserhalb von Anfuehrungszeichen grob und
/// aktualisiert die Blockkommentar-Tiefe (`/* ... */`).
fn bereinige_c_kommentar(zeile: &str, block_tiefe: &mut usize, verschachtelt: bool) -> String {
    let bytes = zeile.as_bytes();
    let mut aus = String::with_capacity(zeile.len());
    let mut i = 0;
    let mut in_string: Option<u8> = None;

    while i < bytes.len() {
        if *block_tiefe > 0 {
            if verschachtelt && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                *block_tiefe += 1;
                i += 2;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *block_tiefe -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(quote) = in_string {
            let ch = zeile[i..].chars().next();
            if let Some(c) = ch {
                aus.push(c);
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next_len = zeile[i + 1..].chars().next().map_or(1, char::len_utf8);
                    aus.push_str(&zeile[i + 1..i + 1 + next_len]);
                    i += 1 + next_len;
                    continue;
                }
                if bytes[i] == quote {
                    in_string = None;
                }
                i += c.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *block_tiefe += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            in_string = Some(b'"');
            aus.push('"');
            i += 1;
            continue;
        }
        if let Some(c) = zeile[i..].chars().next() {
            aus.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }
    aus
}

fn einrueckung_spalten(zeile: &str) -> usize {
    let mut spalten = 0_usize;
    for b in zeile.bytes() {
        match b {
            b' ' => spalten += 1,
            b'\t' => spalten += 4,
            _ => break,
        }
    }
    spalten
}

fn signatur_normalisieren(roh: &str, stop_zeichen: &[char]) -> String {
    let mut teil = roh;
    for &stop in stop_zeichen {
        if let Some(pos) = teil.find(stop) {
            teil = &teil[..pos];
        }
    }
    let kompakt = teil.split_whitespace().collect::<Vec<_>>().join(" ");
    let kompakt = kompakt.trim_end_matches(['{', ';', ':', ',']).trim();
    if kompakt.chars().count() > MAX_SIGNATUR_ZEICHEN {
        let mut s: String = kompakt.chars().take(MAX_SIGNATUR_ZEICHEN - 3).collect();
        s.push_str("...");
        s
    } else {
        kompakt.to_owned()
    }
}

fn mehrzeilige_signatur(
    zeilen: &[&str],
    start: usize,
    erste_bereinigt: &str,
    stop_zeichen: &[char],
    verschachtelte_kommentare: bool,
) -> String {
    let mut gesamt = erste_bereinigt.trim().to_owned();
    let hat_stop = |s: &str| stop_zeichen.iter().any(|&c| s.contains(c));
    if !hat_stop(&gesamt) {
        let mut tiefe = 0_usize;
        for folge in zeilen.iter().skip(start + 1).take(MAX_SIGNATUR_ZEILEN - 1) {
            let sauber = bereinige_c_kommentar(folge, &mut tiefe, verschachtelte_kommentare);
            let getrimmt = sauber.trim();
            if getrimmt.is_empty() {
                break;
            }
            gesamt.push(' ');
            gesamt.push_str(getrimmt);
            if hat_stop(getrimmt) {
                break;
            }
        }
    }
    signatur_normalisieren(&gesamt, stop_zeichen)
}

fn hat_schluesselwort_prefix<'a>(text: &'a str, wort: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(wort)?;
    let naechstes = rest.chars().next()?;
    if naechstes.is_whitespace() || matches!(naechstes, '<' | '(' | '!') {
        Some(rest)
    } else {
        None
    }
}

fn extrahiere_rust(zeilen: &[&str]) -> Vec<String> {
    let mut symbole = Vec::new();
    let mut block_tiefe = 0_usize;

    for (idx, zeile) in zeilen.iter().enumerate() {
        let sauber = bereinige_c_kommentar(zeile, &mut block_tiefe, true);
        if einrueckung_spalten(&sauber) != 0 {
            continue;
        }
        let t = sauber.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if ist_rust_toplevel_symbol(t) {
            let sig = mehrzeilige_signatur(zeilen, idx, t, &['{', ';'], true);
            if !sig.is_empty() {
                symbole.push(sig);
                if symbole.len() >= MAX_SYMBOLE_PRO_DATEI {
                    break;
                }
            }
        }
    }
    symbole
}

fn ist_rust_toplevel_symbol(zeile: &str) -> bool {
    let mut rest = zeile;
    loop {
        rest = rest.trim_start();
        if let Some(nach_pub) = rest.strip_prefix("pub") {
            if let Some(nach_klammer) = nach_pub.strip_prefix('(') {
                if let Some((_, danach)) = nach_klammer.split_once(')') {
                    rest = danach;
                    continue;
                }
                return false;
            }
            if nach_pub.starts_with(char::is_whitespace) {
                rest = nach_pub;
                continue;
            }
        }
        if let Some(nach_extern) = hat_schluesselwort_prefix(rest, "extern") {
            let mut r = nach_extern.trim_start();
            if let Some(nach_quote) = r.strip_prefix('"') {
                if let Some((_, danach)) = nach_quote.split_once('"') {
                    r = danach;
                } else {
                    return false;
                }
            }
            rest = r;
            continue;
        }
        let mut weiter = false;
        for modifikator in ["default", "const", "async", "unsafe"] {
            if let Some(danach) = hat_schluesselwort_prefix(rest, modifikator) {
                rest = danach;
                weiter = true;
                break;
            }
        }
        if !weiter {
            break;
        }
    }
    rest = rest.trim_start();
    ["fn", "struct", "enum", "trait", "impl"]
        .iter()
        .any(|kw| hat_schluesselwort_prefix(rest, kw).is_some())
}

fn extrahiere_ts_js(zeilen: &[&str]) -> Vec<String> {
    let mut symbole = Vec::new();
    let mut block_tiefe = 0_usize;

    for (idx, zeile) in zeilen.iter().enumerate() {
        let sauber = bereinige_c_kommentar(zeile, &mut block_tiefe, false);
        if einrueckung_spalten(&sauber) != 0 {
            continue;
        }
        let t = sauber.trim();
        if t.is_empty() {
            continue;
        }
        if ist_ts_js_symbol(t) {
            let stop: &[char] = if t.contains(" type ") || t.starts_with("type ") {
                &[';']
            } else {
                &['{', ';']
            };
            let sig = mehrzeilige_signatur(zeilen, idx, t, stop, false);
            if !sig.is_empty() {
                symbole.push(sig);
                if symbole.len() >= MAX_SYMBOLE_PRO_DATEI {
                    break;
                }
            }
        }
    }
    symbole
}

fn ist_ts_js_symbol(zeile: &str) -> bool {
    let mut rest = zeile.trim_start();
    if let Some(nach_export) = hat_schluesselwort_prefix(rest, "export") {
        rest = nach_export.trim_start();
        for modifikator in ["default", "declare", "async", "abstract"] {
            if let Some(danach) = hat_schluesselwort_prefix(rest, modifikator) {
                rest = danach.trim_start();
            }
        }
        return ["function", "class", "interface", "type", "enum"]
            .iter()
            .any(|kw| hat_schluesselwort_prefix(rest, kw).is_some());
    }
    // Auch nicht-exportierte Top-Level-Deklarationen erkennen.
    for modifikator in ["declare", "async", "abstract"] {
        if let Some(danach) = hat_schluesselwort_prefix(rest, modifikator) {
            rest = danach.trim_start();
        }
    }
    ["function", "class", "interface", "type"]
        .iter()
        .any(|kw| hat_schluesselwort_prefix(rest, kw).is_some())
}

fn extrahiere_python(zeilen: &[&str]) -> Vec<String> {
    let mut symbole = Vec::new();
    let mut in_docstring: Option<&str> = None;

    for (idx, zeile) in zeilen.iter().enumerate() {
        let getrimmt = zeile.trim();
        if let Some(delim) = in_docstring {
            if getrimmt.contains(delim) {
                in_docstring = None;
            }
            continue;
        }
        if getrimmt.is_empty() || getrimmt.starts_with('#') {
            continue;
        }
        if let Some(delim) = startet_python_docstring(getrimmt) {
            let rest = &getrimmt[delim.len()..];
            if !rest.contains(delim) {
                in_docstring = Some(delim);
            }
            continue;
        }
        if einrueckung_spalten(zeile) != 0 {
            continue;
        }
        if hat_schluesselwort_prefix(getrimmt, "def").is_some()
            || hat_schluesselwort_prefix(getrimmt, "class").is_some()
            || getrimmt
                .strip_prefix("async")
                .map(str::trim_start)
                .is_some_and(|r| hat_schluesselwort_prefix(r, "def").is_some())
        {
            let mut gesamt = entfern_python_kommentar(getrimmt);
            if python_signatur_ende(&gesamt).is_none() {
                for folge in zeilen.iter().skip(idx + 1).take(MAX_SIGNATUR_ZEILEN - 1) {
                    let sauber = entfern_python_kommentar(folge.trim());
                    if sauber.is_empty() {
                        break;
                    }
                    gesamt.push(' ');
                    gesamt.push_str(&sauber);
                    if python_signatur_ende(&gesamt).is_some() {
                        break;
                    }
                }
            }
            let ohne_doppelpunkt = match python_signatur_ende(&gesamt) {
                Some(pos) => &gesamt[..pos],
                None => gesamt.as_str(),
            };
            let sig = signatur_normalisieren(ohne_doppelpunkt, &[]);
            if !sig.is_empty() {
                symbole.push(sig);
                if symbole.len() >= MAX_SYMBOLE_PRO_DATEI {
                    break;
                }
            }
        }
    }
    symbole
}

/// Findet den abschliessenden `:` einer Python-`def`/`class`-Signatur ausserhalb
/// von Klammern (`()`, `[]`, `{}`) und Anfuehrungszeichen, damit Typ-Annotationen
/// wie `def f(x: int) -> bool:` vollstaendig erhalten bleiben.
fn python_signatur_ende(text: &str) -> Option<usize> {
    let mut tiefe = 0_usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for (idx, c) in text.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                in_quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => in_quote = Some(c),
            '(' | '[' | '{' => tiefe += 1,
            ')' | ']' | '}' => tiefe = tiefe.saturating_sub(1),
            ':' if tiefe == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

fn startet_python_docstring(getrimmt: &str) -> Option<&'static str> {
    let ohne_prefix = getrimmt.trim_start_matches(['r', 'R', 'u', 'U', 'f', 'F', 'b', 'B']);
    if ohne_prefix.starts_with("\"\"\"") {
        Some("\"\"\"")
    } else if ohne_prefix.starts_with("'''") {
        Some("'''")
    } else {
        None
    }
}

fn entfern_python_kommentar(zeile: &str) -> String {
    let mut aus = String::with_capacity(zeile.len());
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for c in zeile.chars() {
        if let Some(q) = in_quote {
            aus.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                in_quote = None;
            }
            continue;
        }
        if c == '#' {
            break;
        }
        if c == '"' || c == '\'' {
            in_quote = Some(c);
        }
        aus.push(c);
    }
    aus
}

fn extrahiere_csharp(zeilen: &[&str]) -> Vec<String> {
    let mut symbole = Vec::new();
    let mut block_tiefe = 0_usize;

    for (idx, zeile) in zeilen.iter().enumerate() {
        let sauber = bereinige_c_kommentar(zeile, &mut block_tiefe, false);
        // C#-Typen stehen oft 1 Ebene eingerueckt in `namespace Foo { ... }`.
        if einrueckung_spalten(&sauber) > 8 {
            continue;
        }
        let t = sauber.trim();
        if t.is_empty() || t.starts_with('[') || t.starts_with("using ") {
            continue;
        }
        if ist_csharp_symbol(t) {
            let sig = mehrzeilige_signatur(zeilen, idx, t, &['{', ';'], false);
            if !sig.is_empty() {
                symbole.push(sig);
                if symbole.len() >= MAX_SYMBOLE_PRO_DATEI {
                    break;
                }
            }
        }
    }
    symbole
}

fn ist_csharp_symbol(zeile: &str) -> bool {
    let mut rest = zeile.trim_start();
    loop {
        let mut weiter = false;
        for modifikator in [
            "public",
            "internal",
            "private",
            "protected",
            "static",
            "sealed",
            "abstract",
            "partial",
            "readonly",
            "ref",
            "file",
            "new",
            "unsafe",
        ] {
            if let Some(danach) = hat_schluesselwort_prefix(rest, modifikator) {
                rest = danach.trim_start();
                weiter = true;
                break;
            }
        }
        if !weiter {
            break;
        }
    }
    ["class", "interface", "record", "struct", "enum"]
        .iter()
        .any(|kw| hat_schluesselwort_prefix(rest, kw).is_some())
}

fn extrahiere_go(zeilen: &[&str]) -> Vec<String> {
    let mut symbole = Vec::new();
    let mut block_tiefe = 0_usize;

    for (idx, zeile) in zeilen.iter().enumerate() {
        let sauber = bereinige_c_kommentar(zeile, &mut block_tiefe, false);
        if einrueckung_spalten(&sauber) != 0 {
            continue;
        }
        let t = sauber.trim();
        if t.is_empty() {
            continue;
        }
        if hat_schluesselwort_prefix(t, "func").is_some()
            || hat_schluesselwort_prefix(t, "type").is_some()
        {
            let sig = mehrzeilige_signatur(zeilen, idx, t, &['{'], false);
            if !sig.is_empty() {
                symbole.push(sig);
                if symbole.len() >= MAX_SYMBOLE_PRO_DATEI {
                    break;
                }
            }
        }
    }
    symbole
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[test]
    fn repo_map_extrahiert_symbole_fuer_rust_ts_python_csharp_und_go() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();

        fs::create_dir_all(basis.join("src")).unwrap();
        fs::write(
            basis.join("src/lib.rs"),
            "/* pub fn in_kommentar() {} */\n\
             pub struct Motor {\n    pub n: u32,\n}\n\
             pub enum Zustand { Aus, An }\n\
             pub trait Antrieb { fn start(&self); }\n\
             impl Antrieb for Motor {\n    fn start(&self) {}\n}\n\
             pub async fn starten(\n    id: u64,\n) -> Result<(), String> {\n    Ok(())\n}\n",
        )
        .unwrap();
        fs::write(
            basis.join("src/app.ts"),
            "// export function kommentiert() {}\n\
             export interface Config { port: number; }\n\
             export type RunId = string;\n\
             export class Service {\n  run() {}\n}\n\
             export async function boot(cfg: Config): Promise<void> {\n}\n",
        )
        .unwrap();
        fs::write(
            basis.join("src/worker.py"),
            "\"\"\"\ndef im_docstring(): pass\n\"\"\"\n\
             class Scheduler:\n    def inner(self): pass\n\
             async def dispatch(\n    task_id: str,\n) -> bool:\n    return True\n",
        )
        .unwrap();
        fs::write(
            basis.join("src/Model.cs"),
            "namespace Demo {\n\
                 public interface IStore {}\n\
                 public sealed class Auftrag : IStore {}\n\
                 public record Ergebnis(int Code);\n\
             }\n",
        )
        .unwrap();
        fs::write(
            basis.join("src/main.go"),
            "package main\n\
             type Server struct {\n    Port int\n}\n\
             func (s *Server) Start(addr string) error {\n    return nil\n}\n\
             func main() {}\n",
        )
        .unwrap();

        let (karte, gekuerzt) = repo_map_erzeugen(&basis, ".", RepoMapOptionen::default()).unwrap();
        assert!(!gekuerzt, "{karte}");
        assert!(karte.contains("src/lib.rs"), "{karte}");
        assert!(karte.contains("pub struct Motor"), "{karte}");
        assert!(karte.contains("pub enum Zustand"), "{karte}");
        assert!(karte.contains("pub trait Antrieb"), "{karte}");
        assert!(karte.contains("impl Antrieb for Motor"), "{karte}");
        assert!(
            karte.contains("pub async fn starten( id: u64, ) -> Result<(), String>"),
            "{karte}"
        );
        assert!(!karte.contains("in_kommentar"), "{karte}");

        assert!(karte.contains("src/app.ts"), "{karte}");
        assert!(karte.contains("export interface Config"), "{karte}");
        assert!(karte.contains("export type RunId = string"), "{karte}");
        assert!(karte.contains("export class Service"), "{karte}");
        assert!(
            karte.contains("export async function boot(cfg: Config): Promise<void>"),
            "{karte}"
        );
        assert!(!karte.contains("kommentiert"), "{karte}");

        assert!(karte.contains("src/worker.py"), "{karte}");
        assert!(karte.contains("class Scheduler"), "{karte}");
        assert!(
            karte.contains("async def dispatch( task_id: str, ) -> bool"),
            "{karte}"
        );
        assert!(!karte.contains("im_docstring"), "{karte}");

        assert!(karte.contains("src/Model.cs"), "{karte}");
        assert!(karte.contains("public interface IStore"), "{karte}");
        assert!(
            karte.contains("public sealed class Auftrag : IStore"),
            "{karte}"
        );
        assert!(
            karte.contains("public record Ergebnis(int Code)"),
            "{karte}"
        );

        assert!(karte.contains("src/main.go"), "{karte}");
        assert!(karte.contains("type Server struct"), "{karte}");
        assert!(
            karte.contains("func (s *Server) Start(addr string) error"),
            "{karte}"
        );
        assert!(karte.contains("func main()"), "{karte}");
    }

    #[test]
    fn repo_map_ignoriert_standard_und_geschuetzte_ordner_sowie_geheimnisse() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();

        for ordner in [".git", "target", "node_modules", ".ssh", "secrets"] {
            fs::create_dir_all(basis.join(ordner)).unwrap();
            fs::write(basis.join(ordner).join("versteckt.rs"), "pub fn nein() {}").unwrap();
        }
        fs::write(basis.join(".env"), "API_KEY=geheim").unwrap();
        fs::write(basis.join("ok.rs"), "pub fn sichtbar() {}").unwrap();

        let (karte, _) = repo_map_erzeugen(&basis, ".", RepoMapOptionen::default()).unwrap();
        assert!(karte.contains("ok.rs"), "{karte}");
        assert!(karte.contains("pub fn sichtbar()"), "{karte}");
        assert!(!karte.contains("versteckt.rs"), "{karte}");
        assert!(!karte.contains("pub fn nein"), "{karte}");
        assert!(!karte.contains(".env"), "{karte}");
        assert!(karte.contains("Geheimnisdatei(en) übersprungen"), "{karte}");

        // Direkter Zugriff auf geschuetzten Ordner wird abgelehnt.
        assert!(repo_map_erzeugen(&basis, ".git", RepoMapOptionen::default()).is_err());
        assert!(repo_map_erzeugen(&basis, ".ssh", RepoMapOptionen::default()).is_err());
        assert!(repo_map_erzeugen(&basis, ".env", RepoMapOptionen::default()).is_err());
    }

    #[test]
    fn repo_map_verhindert_traversal_und_symlink_ausbruch() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();
        fs::write(basis.join("innen.rs"), "pub fn innen() {}").unwrap();

        #[cfg(unix)]
        {
            let aussen = tempfile::tempdir().unwrap();
            fs::write(aussen.path().join("fremd.rs"), "pub fn fremd() {}").unwrap();
            symlink(aussen.path(), basis.join("link_aussen")).unwrap();
            symlink(
                aussen.path().join("fremd.rs"),
                basis.join("datei_aussen.rs"),
            )
            .unwrap();
            symlink(&basis, basis.join("zyklus")).unwrap();
            assert!(repo_map_erzeugen(&basis, "link_aussen", RepoMapOptionen::default()).is_err());
            assert!(
                repo_map_erzeugen(&basis, "datei_aussen.rs", RepoMapOptionen::default()).is_err()
            );
        }

        assert!(repo_map_erzeugen(&basis, "../", RepoMapOptionen::default()).is_err());
        assert!(repo_map_erzeugen(&basis, "/etc", RepoMapOptionen::default()).is_err());

        let (karte, _) = repo_map_erzeugen(&basis, ".", RepoMapOptionen::default()).unwrap();
        assert!(karte.contains("innen.rs"), "{karte}");
        assert!(!karte.contains("fremd.rs"), "{karte}");
        assert!(!karte.contains("pub fn fremd"), "{karte}");
    }

    #[test]
    fn repo_map_ist_deterministisch_und_respektiert_zeichenbudget() {
        let dir = tempfile::tempdir().unwrap();
        let basis = dir.path().canonicalize().unwrap();

        for i in 0..40 {
            let pfad = basis.join(format!("mod_{i:02}.rs"));
            let mut inhalt = String::new();
            for j in 0..10 {
                inhalt.push_str(&format!(
                    "pub fn funktion_{i:02}_{j:02}(wert: usize) -> usize {{ wert }}\n"
                ));
            }
            fs::write(pfad, inhalt).unwrap();
        }

        let opt = RepoMapOptionen {
            max_zeichen: 1024,
            max_tiefe: STANDARD_MAX_TIEFE,
            geheimnisdateien_frei: false,
        };
        let (karte1, gekuerzt1) = repo_map_erzeugen(&basis, ".", opt).unwrap();
        let (karte2, gekuerzt2) = repo_map_erzeugen(&basis, ".", opt).unwrap();

        assert!(gekuerzt1);
        assert_eq!(gekuerzt1, gekuerzt2);
        assert_eq!(karte1, karte2, "repo_map muss 100% deterministisch sein");
        assert!(
            karte1.chars().count() <= 1024,
            "Budget ueberschritten: {}",
            karte1.chars().count()
        );
        assert!(
            karte1.contains("repo_map bei 1024 Zeichen gekürzt"),
            "{karte1}"
        );
        assert!(karte1.contains("mod_00.rs"), "{karte1}");
    }
}
