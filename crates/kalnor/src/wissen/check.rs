//! Bestandspruefung der Wissensquelle (`kalnor wissen check`).
//!
//! Prueft Frontmatter, defekte Wiki-Links, veraltete Notizen, offene Konflikte,
//! Geheimnismuster, URL-Passwoerter, UTF-8-BOMs und den Git-Status.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(windows))]
use std::fs::{self, File};
#[cfg(not(windows))]
use std::io::Read;
use std::path::Path;
#[cfg(not(windows))]
use std::process::Command;

use serde::Serialize;
use time::OffsetDateTime;

use super::frontmatter::iso_datum_gueltig;
#[cfg(windows)]
use super::windows;
use super::{
    BINAER_ENDUNGEN, MAX_DATEI_BYTES, Quellen, lese_regulaer_begrenzt, offene_konflikte,
    parse_frontmatter, sammle_aus_quellen, validiere_frontmatter, wiki_links,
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
                aus.push(format!("{name}:{}: privater Schluessel", zeilennummer(i)));
                i += 11;
                continue;
            }
        }
        if wortgrenze_vorher(i) {
            if b[i..].starts_with(b"github_pat_") {
                let mut e = i + 11;
                while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'_') {
                    e += 1;
                }
                if e - (i + 11) >= 30 {
                    aus.push(format!("{name}:{}: GitHub-Token", zeilennummer(i)));
                    i = e;
                    continue;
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
                    aus.push(format!("{name}:{}: GitHub-Token", zeilennummer(i)));
                    i = e;
                    continue;
                }
            } else if b[i..].starts_with(b"sk-ant-") {
                let mut e = i + 7;
                while e < b.len() && (b[e].is_ascii_alphanumeric() || matches!(b[e], b'_' | b'-')) {
                    e += 1;
                }
                if e - (i + 7) >= 28 {
                    aus.push(format!("{name}:{}: Anthropic-/OpenAI-Key", zeilennummer(i)));
                    i = e;
                    continue;
                }
            } else if b[i..].starts_with(b"sk-") {
                let mut e = i + 3;
                while e < b.len() && (b[e].is_ascii_alphanumeric() || matches!(b[e], b'_' | b'-')) {
                    e += 1;
                }
                if e - (i + 3) >= 28 {
                    aus.push(format!("{name}:{}: Anthropic-/OpenAI-Key", zeilennummer(i)));
                    i = e;
                    continue;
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
                    aus.push(format!("{name}:{}: Slack-Token", zeilennummer(i)));
                    i = e;
                    continue;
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
                    aus.push(format!("{name}:{}: AWS-Key", zeilennummer(i)));
                    i += 20;
                    continue;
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
                    aus.push(format!("{name}:{}: Google-API-Key", zeilennummer(i)));
                    i += 39;
                    continue;
                }
            } else if b[i..].starts_with(b"eyJ") {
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
                            aus.push(format!("{name}:{}: JWT", zeilennummer(i)));
                            i = p3;
                            continue;
                        }
                    }
                }
            }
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
            .map_err(|_| "Git-Index: nicht UTF-8 kodierter Pfad eines freigegebenen Scopes")?;
        let pfad = Path::new(name);
        if ist_binaer_suffix(pfad) || name.split('/').any(|t| t.eq_ignore_ascii_case("secrets")) {
            continue;
        }
        if !name.split('/').all(windows::git_teil_zulaessig) {
            return Err("Git-Index: ungueltiger Pfad eines freigegebenen Scopes".to_owned());
        }
        let bytes = match basis.lies(pfad, MAX_DATEI_BYTES.min(MAX_SCAN_BYTES - gelesen)) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err("Git-Bestand ueberschreitet die Pruefgrenze".to_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{name}: Git-Datei nicht sicher lesbar ({e})")),
        };
        gelesen += bytes.len() as u64;
        if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
            bom.push(name.to_owned());
        }
        let text = String::from_utf8_lossy(&bytes);
        scanne_geheimnismuster(name, &text, &mut geheim);
        scanne_url_passwoerter(name, &text, &mut geheim);
        if geheim.len() + bom.len() > MAX_BEFUNDE {
            return Err("Git-Bestand: zu viele Befunde".to_owned());
        }
    }
    Ok((geheim, bom))
}

#[derive(Debug, Default, Serialize)]
pub struct CheckBericht {
    pub notes_total: usize,
    pub frontmatter: Vec<String>,
    pub links: Vec<String>,
    pub stale: Vec<String>,
    pub drafts: Vec<String>,
    pub conflicts: Vec<String>,
    pub secrets: Vec<String>,
    pub bom: Vec<String>,
    pub orphans: Vec<String>,
    pub errors_total: usize,
}

/// Prueft den Wissensbestand gegen Schema, Wiki-Links, Fristen, Konflikte, Secrets und BOM.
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

    let mut texte: Vec<(String, String)> = Vec::with_capacity(notizen.len());
    let mut stems: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut bericht = CheckBericht {
        notes_total: notizen.len(),
        ..Default::default()
    };

    #[cfg(windows)]
    let mut gelesen = 0usize;
    for (rel, quelle) in &notizen {
        if let Some(stem) = Path::new(rel).file_stem().and_then(|s| s.to_str()) {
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
            Ok(Some(t)) => texte.push((rel.clone(), t)),
            Ok(None) => bericht
                .frontmatter
                .push(format!("{rel}: Datei groesser als 1 MiB")),
            Err(e) => bericht.frontmatter.push(format!("{rel}: unlesbar ({e})")),
        }
    }

    let mut verlinkt: BTreeSet<String> = BTreeSet::new();
    for (rel, text) in &texte {
        let fm = parse_frontmatter(text);
        for err in validiere_frontmatter(&fm) {
            bericht.frontmatter.push(format!("{rel}: {err}"));
        }
        for ziel in wiki_links(text) {
            if let Some(treffer) = stems.get(&ziel) {
                verlinkt.extend(treffer.iter().cloned());
                if treffer.len() > 1 {
                    bericht.links.push(format!(
                        "{rel}: [[{ziel}]] mehrdeutig ({} Ziele)",
                        treffer.len()
                    ));
                }
            } else {
                bericht.links.push(format!("{rel}: [[{ziel}]]"));
            }
        }
        if let Some(sa) = fm.get("stale_after").filter(|s| !s.is_empty())
            && iso_datum_gueltig(sa)
            && sa.as_str() < heute.as_str()
        {
            bericht.stale.push(format!("{rel} (seit {sa})"));
        }
        if fm.get("status").map(String::as_str) == Some("draft") {
            bericht.drafts.push(rel.clone());
        }
        let k = offene_konflikte(text);
        if k > 0 {
            bericht.conflicts.push(format!("{rel} ({k})"));
        }
    }

    for (rel, _) in &notizen {
        let teile: Vec<&str> = rel.split('/').collect();
        if !verlinkt.contains(rel) && !rel.ends_with("profil.md") && !teile.contains(&"inbox") {
            bericht.orphans.push(rel.clone());
        }
    }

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
            let scope = scopes.first().ok_or("Keine freigegebene Quelle")?;
            let (geheim, bom) = pruefe_git_bestand_windows(&wurzeln[scope], scopes)?;
            bericht.secrets.extend(geheim);
            bericht.bom.extend(bom);
        }
    }

    bericht.errors_total = bericht.frontmatter.len()
        + bericht.links.len()
        + bericht.stale.len()
        + bericht.conflicts.len()
        + bericht.secrets.len()
        + bericht.bom.len()
        + if include_drafts {
            bericht.drafts.len()
        } else {
            0
        };
    Ok(bericht)
}

// ---------- Suche & Lesen (`kalnor wissen search|read`) ----------
