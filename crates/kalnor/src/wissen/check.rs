//! Bestandspruefung der Wissensquelle (`kalnor wissen check`).
//!
//! Prueft Frontmatter, defekte Wiki-Links, veraltete Notizen, offene Konflikte,
//! Geheimnismuster, URL-Passwoerter, UTF-8-BOMs und den Git-Status.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(windows))]
use std::fs::{self, File};
#[cfg(not(windows))]
use std::io::Read;
use std::path::{Component, Path};
#[cfg(not(windows))]
use std::process::Command;

use serde::Serialize;
use time::OffsetDateTime;

use super::frontmatter::{
    iso_datum_gueltig, relative_markdown_links, validiere_frontmatter_erweitert,
};
#[cfg(windows)]
use super::windows;
use super::{
    BINAER_ENDUNGEN, MAX_DATEI_BYTES, Quellen, ist_archiv_pfad, lese_regulaer_begrenzt,
    offene_konflikte, parse_frontmatter, parse_private_terms, sammle_aus_quellen, wiki_links,
};

fn ist_binaer_suffix(pfad: &Path) -> bool {
    pfad.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let klein = ext.to_ascii_lowercase();
            BINAER_ENDUNGEN.contains(&klein.as_str())
        })
}

fn zeilenzaehler(text: &[u8]) -> impl FnMut(usize) -> usize + '_ {
    let mut letzte_position = 0;
    let mut zeile = 1;
    move |position| {
        zeile += text[letzte_position..position]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count();
        letzte_position = position;
        zeile
    }
}

fn ist_url_platzhalter(wert: &str) -> bool {
    let k = wert.to_ascii_lowercase();
    if matches!(
        k.as_str(),
        "pass"
            | "password"
            | "passwort"
            | "secret"
            | "geheim"
            | "changeme"
            | "example"
            | "user"
            | "username"
            | "aws_secret_key"
    ) {
        return true;
    }
    if k.starts_with("your") || k.starts_with("dein") {
        return true;
    }
    if wert.bytes().all(|b| b == b'x' || b == b'X') || wert.bytes().all(|b| b == b'*') {
        return true;
    }
    (k.starts_with('<') && k.ends_with('>'))
        || (k.starts_with('%') && k.ends_with('%'))
        || (k.starts_with("${") && k.ends_with('}'))
        || (k.starts_with('$')
            && k[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

pub(super) fn scanne_url_passwoerter(name: &str, text: &str, aus: &mut Vec<String>) {
    let b = text.as_bytes();
    let mut zeilennummer = zeilenzaehler(b);
    let mut i = 0;
    while i + 3 < b.len() {
        if &b[i..i + 3] != b"://" {
            i += 1;
            continue;
        }
        let user_start = i + 3;
        let mut p = user_start;
        while p < b.len() && !b[p].is_ascii_whitespace() && !matches!(b[p], b':' | b'@' | b'/') {
            p += 1;
        }
        if p - user_start < 2 || p >= b.len() || b[p] != b':' {
            i += 3;
            continue;
        }
        let pass_start = p + 1;
        let mut q = pass_start;
        while q < b.len()
            && !b[q].is_ascii_whitespace()
            && !matches!(
                b[q],
                b':' | b'@' | b'/' | b'<' | b'>' | b'*' | b'[' | b']' | b'{' | b'}'
            )
        {
            q += 1;
        }
        if q - pass_start < 6 || q >= b.len() || b[q] != b'@' {
            i += 3;
            continue;
        }
        let host_start = q + 1;
        if host_start < b.len()
            && (b[host_start].is_ascii_alphanumeric() || matches!(b[host_start], b'.' | b'-'))
        {
            if let Ok(pass) = std::str::from_utf8(&b[pass_start..q])
                && !ist_url_platzhalter(pass)
            {
                aus.push(format!("{name}:{}: Passwort in URL", zeilennummer(i)));
            }
            i = host_start + 1;
        } else {
            i += 3;
        }
    }
}

fn erkenne_token_an(b: &[u8], i: usize) -> Option<(usize, &'static str)> {
    if b[i..].starts_with(b"github_pat_") {
        let mut e = i + 11;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'_') {
            e += 1;
        }
        if e - (i + 11) >= 30 {
            return Some((e, "GitHub-Token"));
        }
    } else if i + 4 < b.len()
        && b[i] == b'g'
        && b[i + 1] == b'h'
        && matches!(b[i + 2], b'p' | b'o' | b'u' | b's' | b'r')
        && b[i + 3] == b'_'
    {
        let mut e = i + 4;
        while e < b.len() && b[e].is_ascii_alphanumeric() {
            e += 1;
        }
        if e - (i + 4) >= 30 {
            return Some((e, "GitHub-Token"));
        }
    } else if b[i..].starts_with(b"sk-ant-") {
        let mut e = i + 7;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || matches!(b[e], b'_' | b'-')) {
            e += 1;
        }
        if e - (i + 7) >= 28 {
            return Some((e, "Anthropic-/OpenAI-Key"));
        }
    } else if b[i..].starts_with(b"sk-") {
        let mut e = i + 3;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || matches!(b[e], b'_' | b'-')) {
            e += 1;
        }
        if e - (i + 3) >= 28 {
            return Some((e, "Anthropic-/OpenAI-Key"));
        }
    } else if i + 5 < b.len()
        && b[i..].starts_with(b"xox")
        && matches!(b[i + 3], b'b' | b'a' | b'p' | b'r' | b's')
        && b[i + 4] == b'-'
    {
        let mut e = i + 5;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'-') {
            e += 1;
        }
        if e - (i + 5) >= 12 {
            return Some((e, "Slack-Token"));
        }
    } else if b[i..].starts_with(b"AKIA") && i + 20 <= b.len() {
        let token = &b[i + 4..i + 20];
        let ende_ok =
            i + 20 == b.len() || !(b[i + 20].is_ascii_alphanumeric() || b[i + 20] == b'_');
        if ende_ok
            && token
                .iter()
                .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
        {
            return Some((i + 20, "AWS-Key"));
        }
    } else if b[i..].starts_with(b"AIza") && i + 39 <= b.len() {
        let token = &b[i + 4..i + 39];
        let ende_ok =
            i + 39 == b.len() || !(b[i + 39].is_ascii_alphanumeric() || b[i + 39] == b'_');
        if ende_ok
            && token
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Some((i + 39, "Google-API-Key"));
        }
    } else if b[i..].starts_with(b"eyJ") {
        return erkenne_jwt_ende(b, i).map(|e| (e, "JWT"));
    }
    None
}

fn erkenne_jwt_ende(b: &[u8], i: usize) -> Option<usize> {
    let jwt_char = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
    let mut p = i + 3;
    while p < b.len() && jwt_char(b[p]) {
        p += 1;
    }
    if p - i >= 13 && p < b.len() && b[p] == b'.' && b[p + 1..].starts_with(b"eyJ") {
        let s2 = p + 1;
        let mut p2 = s2 + 3;
        while p2 < b.len() && jwt_char(b[p2]) {
            p2 += 1;
        }
        if p2 - s2 >= 13 && p2 < b.len() && b[p2] == b'.' {
            let s3 = p2 + 1;
            let mut p3 = s3;
            while p3 < b.len() && jwt_char(b[p3]) {
                p3 += 1;
            }
            if p3 - s3 >= 10 {
                return Some(p3);
            }
        }
    }
    None
}

pub(super) fn scanne_geheimnismuster(name: &str, text: &str, aus: &mut Vec<String>) {
    let b = text.as_bytes();
    let mut zeilennummer = zeilenzaehler(b);
    let wortgrenze_vorher = |idx: usize| -> bool {
        idx == 0 || !(b[idx - 1].is_ascii_alphanumeric() || b[idx - 1] == b'_')
    };
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"-----BEGIN ") {
            let rest = &text[i + 11..];
            let kopf_ok = [
                "PRIVATE KEY",
                "RSA PRIVATE KEY",
                "OPENSSH PRIVATE KEY",
                "EC PRIVATE KEY",
                "DSA PRIVATE KEY",
                "PGP PRIVATE KEY",
            ]
            .iter()
            .any(|p| rest.starts_with(p));
            if kopf_ok {
                aus.push(format!("{name}:{}: private key", zeilennummer(i)));
                i += 11;
                continue;
            }
        }
        if wortgrenze_vorher(i)
            && let Some((ende, art)) = erkenne_token_an(b, i)
        {
            aus.push(format!("{name}:{}: {art}", zeilennummer(i)));
            i = ende;
            continue;
        }
        i += 1;
    }
}

#[cfg(not(windows))]
fn git_ls_files(repo: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "-z"])
        .output()
        .map_err(|e| format!("git ls-files: {e}"))?;
    if !out.status.success() {
        return Err("git ls-files fehlgeschlagen".to_owned());
    }
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

#[cfg(not(windows))]
fn pruefe_git_bestand(repo: &Path) -> (Vec<String>, Vec<String>) {
    let Ok(dateien) = git_ls_files(repo) else {
        return (Vec::new(), Vec::new());
    };
    let mut geheim = Vec::new();
    let mut bom = Vec::new();
    for name in dateien {
        let pfad = repo.join(&name);
        if ist_binaer_suffix(&pfad) || !pfad.is_file() {
            continue;
        }
        if let Ok(mut f) = File::open(&pfad) {
            let mut kopf = [0_u8; 3];
            if f.read_exact(&mut kopf).is_ok() && kopf == [0xef, 0xbb, 0xbf] {
                bom.push(name.clone());
            }
        }
        if name.starts_with("secrets/") {
            continue;
        }
        if let Ok(bytes) = fs::read(&pfad) {
            let text = String::from_utf8_lossy(&bytes);
            scanne_geheimnismuster(&name, &text, &mut geheim);
            scanne_url_passwoerter(&name, &text, &mut geheim);
        }
    }
    (geheim, bom)
}

#[cfg(windows)]
fn pruefe_git_bestand_windows(
    basis: &windows::Wurzel,
    scopes: &BTreeSet<&str>,
) -> Result<(Vec<String>, Vec<String>), String> {
    const MAX_SCAN_BYTES: u64 = 128 * 1024 * 1024;
    const MAX_BEFUNDE: usize = 10_000;
    let index = basis.git_index()?;
    let mut geheim = Vec::new();
    let mut bom = Vec::new();
    let mut gelesen = 0;
    let mut besucht = BTreeSet::new();
    for datei in index.entries() {
        let name = datei.path(&index);
        let Some(slash) = name.iter().position(|&b| b == b'/') else {
            continue;
        };
        // Berechtigungen pruefen, bevor der Pfad vom Dateisystem bezogen wird.
        if !scopes
            .iter()
            .any(|s| s.as_bytes().eq_ignore_ascii_case(&name[..slash]))
            || !matches!(
                datei.mode,
                gix_index::entry::Mode::FILE | gix_index::entry::Mode::FILE_EXECUTABLE
            )
            || !besucht.insert(name)
        {
            continue;
        }
        let name = std::str::from_utf8(name)
            .map_err(|_| "Git index: non-UTF-8 path in authorized scope")?;
        let pfad = Path::new(name);
        if ist_binaer_suffix(pfad) || name.split('/').any(|t| t.eq_ignore_ascii_case("secrets")) {
            continue;
        }
        if !name.split('/').all(windows::git_teil_zulaessig) {
            return Err("Git-Index: ungueltiger Pfad eines freigegebenen Scopes".to_owned());
        }
        let bytes = match basis.lies(pfad, MAX_DATEI_BYTES.min(MAX_SCAN_BYTES - gelesen)) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err("Git inventory exceeds check limit".to_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{name}: git file not safely readable ({e})")),
        };
        gelesen += bytes.len() as u64;
        if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
            bom.push(name.to_owned());
        }
        let text = String::from_utf8_lossy(&bytes);
        scanne_geheimnismuster(name, &text, &mut geheim);
        scanne_url_passwoerter(name, &text, &mut geheim);
        if geheim.len() + bom.len() > MAX_BEFUNDE {
            return Err("Git inventory: too many findings".to_owned());
        }
    }
    Ok((geheim, bom))
}

/// Zusammenfassung aller Wartungsbefunde eines `kalnor wissen check`-Laufs.
#[derive(Debug, Default, Serialize)]
pub struct CheckBericht {
    /// Gesamtzahl der geprueften Notizen.
    pub notes_total: usize,
    /// Frontmatter- und Lesbarkeitsfehler.
    pub frontmatter: Vec<String>,
    /// Kaputte oder mehrdeutige Wiki-Links.
    pub links: Vec<String>,
    /// Notizen mit ueberschrittenem `stale_after`-Datum.
    pub stale: Vec<String>,
    /// Notizen mit `status: draft`.
    pub drafts: Vec<String>,
    /// Notizen mit offenen `KONFLIKT`-Bloecken.
    pub conflicts: Vec<String>,
    /// Gefundene Geheimnismuster in versionierten Dateien.
    pub secrets: Vec<String>,
    /// Dateien mit UTF-8-BOM.
    pub bom: Vec<String>,
    /// Private terms found in non-archive `public/` or `work/` notes.
    pub scope_leaks: Vec<String>,
    /// Verwaiste Notizen ohne eingehende Wiki-Links.
    pub orphans: Vec<String>,
    /// Informational warnings (e.g. active notes referencing archive-only targets).
    pub warnings: Vec<String>,
    /// Summe der fehlerrelevanten Befunde (inklusive Drafts nur bei `include_drafts`).
    pub errors_total: usize,
}

const MAX_CHECK_CONFIG_BYTES: u64 = 64 * 1024;

/// Load optional repo-local `private_terms` from `<root>/.kalnor/knowledge-check.json`
/// and merge them with `quellen.private_terms` (case-insensitive dedup).
fn lade_private_terms(quellen: &Quellen) -> Vec<String> {
    let mut terms = quellen.private_terms.clone();
    #[cfg(not(windows))]
    {
        let mut roots: BTreeSet<&Path> = BTreeSet::new();
        for root in quellen.read_roots.values() {
            roots.insert(root.as_path());
        }
        for root in roots {
            let cfg_path = root.join(".kalnor/knowledge-check.json");
            let Ok(Some(text)) = lese_regulaer_begrenzt(&cfg_path, MAX_CHECK_CONFIG_BYTES) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            for term in parse_private_terms(val.get("private_terms")) {
                if !terms.iter().any(|t| t.eq_ignore_ascii_case(&term)) {
                    terms.push(term);
                }
            }
        }
    }
    terms
}

/// Normalize a relative Markdown link target against `base_dir` without leaving the repo root.
fn normalisiere_rel_pfad(base_dir: &Path, target: &str) -> Option<String> {
    let raw = if base_dir.as_os_str().is_empty() {
        Path::new(target).to_path_buf()
    } else {
        base_dir.join(target)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in raw.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => parts.push(seg.to_str()?.to_owned()),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn contains_term_boundary(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.to_ascii_lowercase();
    let hb = h.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    let mut from = 0usize;
    while let Some(pos) = h[from..].find(needle_lower) {
        let idx = from + pos;
        let end = idx + nb.len();
        let left_ok = idx == 0 || !is_word(hb[idx - 1]);
        let right_ok = end == hb.len() || !is_word(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        from = idx + 1;
    }
    false
}

fn pruefe_relative_links(
    rel: &str,
    text: &str,
    is_active: bool,
    scope_root: Option<&Path>,
    bericht: &mut CheckBericht,
) {
    let base_dir = Path::new(rel).parent().unwrap_or_else(|| Path::new(""));
    for target in relative_markdown_links(text) {
        let rel_norm = normalisiere_rel_pfad(base_dir, &target);
        let root_norm = normalisiere_rel_pfad(Path::new(""), &target);
        let Some(root) = scope_root else {
            continue;
        };
        let found = rel_norm
            .as_deref()
            .filter(|p| root.join(p).exists())
            .or_else(|| root_norm.as_deref().filter(|p| root.join(p).exists()));
        match found {
            None => bericht
                .links
                .push(format!("{rel}: [{target}] (broken relative link)")),
            Some(resolved) if is_active && ist_archiv_pfad(resolved) => bericht
                .warnings
                .push(format!("{rel}: [{target}] points to archive ({resolved})")),
            Some(_) => {}
        }
    }
}

fn pruefe_scope_isolation(
    rel: &str,
    text: &str,
    private_terms: &[String],
    bericht: &mut CheckBericht,
) {
    if private_terms.is_empty() || !(rel.starts_with("public/") || rel.starts_with("work/")) {
        return;
    }
    for term in private_terms {
        if contains_term_boundary(text, &term.to_ascii_lowercase()) {
            bericht
                .scope_leaks
                .push(format!("{rel}: private term '{term}' in non-private scope"));
        }
    }
}

struct CheckKontext<'a> {
    stems: &'a BTreeMap<String, BTreeSet<String>>,
    live_stems: &'a BTreeSet<String>,
    archive_stems: &'a BTreeSet<String>,
    heute: &'a str,
    private_terms: &'a [String],
    root_for: &'a dyn Fn(&str) -> Option<&'a Path>,
}

fn pruefe_notizinhalte(
    texte: &[(String, String, BTreeMap<String, String>)],
    ctx: &CheckKontext<'_>,
    bericht: &mut CheckBericht,
) -> BTreeSet<String> {
    let mut verlinkt: BTreeSet<String> = BTreeSet::new();
    for (rel, text, fm) in texte {
        let ist_archiv = ist_archiv_pfad(rel);
        let status = fm.get("status").map(String::as_str).unwrap_or("");
        let ist_inaktiv = ist_archiv || status == "deprecated";
        let ist_aktiv = status == "active" && !ist_archiv;

        for err in validiere_frontmatter_erweitert(rel, fm, ist_archiv) {
            bericht.frontmatter.push(format!("{rel}: {err}"));
        }
        for ziel in wiki_links(text) {
            if let Some(treffer) = ctx.stems.get(&ziel) {
                verlinkt.extend(treffer.iter().cloned());
                if ist_aktiv && !ctx.live_stems.contains(&ziel) && ctx.archive_stems.contains(&ziel)
                {
                    bericht
                        .warnings
                        .push(format!("{rel}: [[{ziel}]] points only to archive"));
                }
            } else {
                bericht.links.push(format!("{rel}: [[{ziel}]]"));
            }
        }
        if !ist_archiv {
            pruefe_relative_links(rel, text, ist_aktiv, (ctx.root_for)(rel), bericht);
            pruefe_scope_isolation(rel, text, ctx.private_terms, bericht);
        }
        if !ist_inaktiv
            && let Some(sa) = fm.get("stale_after").filter(|s| !s.is_empty())
            && iso_datum_gueltig(sa)
            && sa.as_str() < ctx.heute
        {
            bericht.stale.push(format!("{rel} (seit {sa})"));
        }
        if status == "draft" && !ist_archiv {
            bericht.drafts.push(rel.clone());
        }
        let k = offene_konflikte(text);
        if k > 0 && !ist_inaktiv {
            bericht.conflicts.push(format!("{rel} ({k})"));
        }
    }
    verlinkt
}

fn melde_mehrdeutige_stems(stems: &BTreeMap<String, BTreeSet<String>>, bericht: &mut CheckBericht) {
    for (stem, pfade) in stems {
        if pfade.len() > 1 {
            let liste: Vec<&str> = pfade.iter().map(String::as_str).collect();
            bericht
                .links
                .push(format!("ambiguous stem '{stem}': {}", liste.join(", ")));
        }
    }
}

fn melde_waisen(
    texte: &[(String, String, BTreeMap<String, String>)],
    verlinkt: &BTreeSet<String>,
    bericht: &mut CheckBericht,
) {
    for (rel, _, fm) in texte {
        let teile: Vec<&str> = rel.split('/').collect();
        let inaktiv =
            ist_archiv_pfad(rel) || fm.get("status").map(String::as_str) == Some("deprecated");
        if !inaktiv
            && !verlinkt.contains(rel)
            && !rel.ends_with("profil.md")
            && !teile.contains(&"inbox")
        {
            bericht.orphans.push(rel.clone());
        }
    }
}

fn berechne_fehler_summe(bericht: &CheckBericht, include_drafts: bool) -> usize {
    bericht.frontmatter.len()
        + bericht.links.len()
        + bericht.stale.len()
        + bericht.conflicts.len()
        + bericht.secrets.len()
        + bericht.bom.len()
        + bericht.scope_leaks.len()
        + if include_drafts {
            bericht.drafts.len()
        } else {
            0
        }
}

/// Prueft den Wissensbestand gegen Schema, Wiki-Links, Fristen, Konflikte, Secrets und BOM.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Notizsammlung oder (unter Windows) der Git-Bestand nicht
/// gelesen werden kann.
pub fn pruefe_bestand(quellen: &Quellen, include_drafts: bool) -> Result<CheckBericht, String> {
    #[cfg(not(windows))]
    let notizen = sammle_aus_quellen(quellen, false)?;
    #[cfg(windows)]
    let WindowsNotizen { wurzeln, notizen } = windows_notizen(quellen, None)?;
    let heute_date = OffsetDateTime::now_utc().date();
    let heute = format!(
        "{:04}-{:02}-{:02}",
        heute_date.year(),
        heute_date.month() as u8,
        heute_date.day()
    );

    let mut texte: Vec<(String, String, BTreeMap<String, String>)> =
        Vec::with_capacity(notizen.len());
    let mut stems: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut live_stems: BTreeSet<String> = BTreeSet::new();
    let mut archive_stems: BTreeSet<String> = BTreeSet::new();
    let mut bericht = CheckBericht {
        notes_total: notizen.len(),
        ..Default::default()
    };

    #[cfg(windows)]
    let mut gelesen = 0usize;
    for (rel, quelle) in &notizen {
        let stem_opt = Path::new(rel).file_stem().and_then(|s| s.to_str());
        if let Some(stem) = stem_opt {
            stems
                .entry(stem.to_owned())
                .or_default()
                .insert(rel.clone());
        }
        #[cfg(not(windows))]
        let text = lese_regulaer_begrenzt(quelle, MAX_DATEI_BYTES);
        #[cfg(windows)]
        let text = wurzeln[quelle]
            .lies(Path::new(rel), MAX_DATEI_BYTES)
            .map(|bytes| bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
            .map_err(|e| e.to_string());
        match text {
            Ok(Some(t)) => {
                let fm = parse_frontmatter(&t);
                let inaktiv = ist_archiv_pfad(rel)
                    || fm.get("status").map(String::as_str) == Some("deprecated");
                if let Some(stem) = stem_opt {
                    if inaktiv {
                        archive_stems.insert(stem.to_owned());
                    } else {
                        live_stems.insert(stem.to_owned());
                    }
                }
                texte.push((rel.clone(), t, fm));
            }
            Ok(None) => bericht
                .frontmatter
                .push(format!("{rel}: file larger than 1 MiB")),
            Err(e) => bericht.frontmatter.push(format!("{rel}: unlesbar ({e})")),
        }
    }

    melde_mehrdeutige_stems(&stems, &mut bericht);
    let private_terms = lade_private_terms(quellen);
    let root_for = |rel: &str| -> Option<&Path> {
        let scope = rel.split('/').next()?;
        quellen
            .read_roots
            .get(scope)
            .map(std::path::PathBuf::as_path)
    };
    let ctx = CheckKontext {
        stems: &stems,
        live_stems: &live_stems,
        archive_stems: &archive_stems,
        heute: &heute,
        private_terms: &private_terms,
        root_for: &root_for,
    };
    let verlinkt = pruefe_notizinhalte(&texte, &ctx, &mut bericht);
    melde_waisen(&texte, &verlinkt, &mut bericht);

    #[cfg(not(windows))]
    if quellen.full_desktop
        && let Some(basis) = quellen.read_roots.values().next()
        && basis.join(".git").exists()
    {
        let (geheim, bom) = pruefe_git_bestand(basis);
        bericht.secrets = geheim;
        bericht.bom = bom;
    }
    #[cfg(windows)]
    if quellen.full_desktop {
        let mut scopes_je_wurzel: BTreeMap<&Path, BTreeSet<&str>> = BTreeMap::new();
        for (scope, wurzel) in &quellen.read_roots {
            scopes_je_wurzel.entry(wurzel).or_default().insert(scope);
        }
        for scopes in scopes_je_wurzel.values() {
            let scope = scopes.first().ok_or("No authorized source")?;
            let (geheim, bom) = pruefe_git_bestand_windows(&wurzeln[scope], scopes)?;
            bericht.secrets.extend(geheim);
            bericht.bom.extend(bom);
        }
    }

    bericht.errors_total = berechne_fehler_summe(&bericht, include_drafts);
    Ok(bericht)
}

// ---------- Suche & Lesen (`kalnor wissen search|read`) ----------
