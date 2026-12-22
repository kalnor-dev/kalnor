//! Lokale Vorschau und Bestandspruefung der Git-Identitaetsregeln unter Windows.

#[path = "git_identitaet/regeln.rs"]
mod regeln;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use crate::env_args::EnvGitIdentityArgs;
use crate::fehler::Fehler;
use crate::wissen::windows::Wurzel;

use super::inventory::safe_host_owner_repo;
use super::{finde_env_dir, registry_lesen};

const MAX_GIT_KONFIG: u64 = 1024 * 1024;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    Github,
    Gitea,
    Missing,
    Unknown,
}

impl Origin {
    fn anzeige(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitea => "Gitea",
            Self::Missing => "fehlt",
            Self::Unknown => "unbekannt oder nicht unterstuetzt",
        }
    }
}

pub(super) fn ausfuehren(args: EnvGitIdentityArgs) -> Result<i32, Fehler> {
    if args.check {
        return Err(Fehler::Bedienung(
            "Git-Remote-Zugriffspruefung ist unter Windows nicht verfuegbar.              Mit --dry-run ist eine lokale Vorschau moeglich.".to_owned(),
        ));
    }
    if !args.dry_run {
        return Err(Fehler::Bedienung(
            "Git-Identitaeten koennen unter Windows mit --dry-run lokal angezeigt werden.              Automatische Aenderungen an Git-Konfiguration, SSH-Alias und Remote sind nicht verfuegbar.".to_owned(),
        ));
    }
    let env_dir = finde_env_dir(args.env_dir.as_deref())?;
    let text = registry_lesen(&env_dir.join("environment.json"))?
        .ok_or_else(|| Fehler::Bedienung("environment.json fehlt".to_owned()))?;
    let wert: Value = serde_json::from_str(&text)
        .map_err(|_| Fehler::Bedienung("environment.json ist ungueltig".to_owned()))?;
    let basis = windows_basis(&wert)?;
    Wurzel::oeffnen(Path::new(&basis)).map_err(|_| {
        Fehler::Bedienung("Windows-Repo-Basis muss ein lokaler NTFS-Ordner sein".to_owned())
    })?;
    let repo = args.repo.unwrap_or_else(|| standard_repo(&env_dir));
    let remote = remote_typ(&std::path::absolute(repo)?)?;
    let regeln = regeln::soll_regeln(&[basis]);

    if args.json {
        let includes: Vec<_> = regeln
            .iter()
            .map(|(bedingung, pfad)| json!({"condition": bedingung, "path": pfad}))
            .collect();
        println!(
            "{}",
            json!({
                "include_if": includes,
                "origin_kind": remote,
                "remote_checked": false,
            })
        );
        return Ok(0);
    }
    println!("Vorschau der includeIf-Regeln (lokal, ohne Konfigurationsaenderung):");
    for (bedingung, datei) in regeln {
        println!("  includeIf.{bedingung}.path = {datei}");
    }
    println!(
        "Lokales origin: {}. Remote-Zugriff nicht geprueft.",
        remote.anzeige()
    );
    Ok(0)
}

/// Prueft die verwalteten direkten includeIf-Eintraege in der Benutzerdatei.
///
/// Git startet nicht; weitere Dateien und freie Includes werden nicht aufgeloest.
/// Fehlertexte enthalten keine Werte oder Pfade aus der Benutzerdatei.
pub(super) fn lokale_regeln_pruefen(registry: &Value, home: &Path) -> Result<usize, &'static str> {
    let basis = windows_basis(registry).map_err(|_| "Windows-Repo-Basis ist ungueltig")?;
    let soll = regeln::soll_regeln(&[basis]);
    let bedingungen: BTreeSet<_> = soll.iter().map(|(bed, _)| bed.as_bytes()).collect();
    let text = registry_lesen(&home.join(".gitconfig"))
        .map_err(|_| "Benutzerdatei .gitconfig ist nicht vertrauenswuerdig lesbar")?
        .ok_or("Benutzerdatei .gitconfig fehlt")?;
    let config = gix_config::File::try_from(text.as_str())
        .map_err(|_| "Benutzerdatei .gitconfig ist ungueltig")?;
    let mut ist = Vec::new();
    for section in config.sections() {
        let header = section.header();
        if !header.name().eq_ignore_ascii_case(b"includeIf") {
            continue;
        }
        let Some(bedingung) = header.subsection_name() else {
            continue;
        };
        let bedingung: &[u8] = bedingung.as_ref();
        if bedingungen.contains(bedingung) {
            ist.extend(
                section
                    .values("path")
                    .into_iter()
                    .map(|pfad| (bedingung, pfad)),
            );
        }
    }
    if !ist
        .iter()
        .map(|(bed, pfad)| (*bed, pfad.as_slice()))
        .eq(soll
            .iter()
            .map(|(bed, pfad)| (bed.as_bytes(), pfad.as_bytes())))
    {
        return Err("Verwaltete includeIf-Eintraege fehlen, weichen ab oder sind anders sortiert");
    }
    Ok(soll.len())
}

fn standard_repo(env_dir: &Path) -> PathBuf {
    if env_dir
        .file_name()
        .is_some_and(|name| name == "env" || name == "ai")
        && let Some(parent) = env_dir.parent()
    {
        return parent.to_path_buf();
    }
    env_dir.to_path_buf()
}

fn windows_basis(wert: &Value) -> Result<String, Fehler> {
    let basis = wert["repo_basis"]["desktop"]["windows"]
        .as_str()
        .unwrap_or_default()
        .replace('\\', "/");
    let basis = basis.trim_end_matches('/');
    let gueltig = matches!(
        basis.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]
    ) && crate::terminal::terminal_sicher_zeile(basis) == basis
        && basis.get(3..).is_some_and(|rest| {
            rest.split('/').all(|teil| {
                !teil.is_empty()
                    && !teil.ends_with(['.', ' '])
                    && !teil.contains(['[', ']', '*', '?', ':', '"', '<', '>', '|'])
            })
        });
    if !gueltig {
        return Err(Fehler::Bedienung(
            "repo_basis.desktop.windows muss ein absoluter Laufwerkspfad ohne Git-Globzeichen sein"
                .to_owned(),
        ));
    }
    Ok(basis.to_owned())
}

fn remote_typ(repo: &Path) -> Result<Origin, Fehler> {
    let wurzel = Wurzel::oeffnen(repo)
        .map_err(|_| Fehler::Bedienung("Repository muss lokal auf NTFS liegen".to_owned()))?;
    let bytes = wurzel
        .lies(Path::new(".git/config"), MAX_GIT_KONFIG)
        .ok()
        .flatten()
        .ok_or_else(|| Fehler::Bedienung("Keine sicher lesbare lokale .git/config".to_owned()))?;
    let config = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| gix_config::File::try_from(text).ok())
        .ok_or_else(|| Fehler::Bedienung("Lokale .git/config ist ungueltig".to_owned()))?;
    let Some(url) = config.string("remote.origin.url") else {
        return Ok(Origin::Missing);
    };
    let host = std::str::from_utf8(url.as_ref())
        .ok()
        .and_then(safe_host_owner_repo)
        .map(|(host, _)| host);
    Ok(match host.as_deref() {
        Some("github.com") => Origin::Github,
        Some("git.example.invalid") => Origin::Gitea,
        _ => Origin::Unknown,
    })
}
