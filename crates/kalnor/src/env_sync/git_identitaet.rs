//! `kalnor env git-identity`: maschinenweite `includeIf`-Regeln, SSH-Alias
//! fuer GitHub und sichere Remote-Zugriffsprobe.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::fehler::Fehler;

use super::{
    atomar_schreiben_modus, finde_env_dir, home_dir, repo_root_fuer, run_mit_timeout,
    which_programm,
};

const MAIL: &str = "user@example.invalid";
const NAME: &str = "Example User";
const NOREPLY: &str = "0+user@users.noreply.github.com";
#[path = "git_identitaet/regeln.rs"]
mod regeln;
use regeln::ALIAS;

const LS_REMOTE_TIMEOUT: Duration = Duration::from_secs(15);

fn basen(env_dir: &Path) -> Vec<String> {
    let Ok(txt) = fs::read_to_string(env_dir.join("environment.json")) else {
        return vec!["~/dev".to_owned()];
    };
    let Ok(val) = serde_json::from_str::<Value>(&txt) else {
        return vec!["~/dev".to_owned()];
    };
    let Some(obj) = val
        .get("repo_basis")
        .and_then(|r| r.get("desktop"))
        .and_then(Value::as_object)
    else {
        return vec!["~/dev".to_owned()];
    };
    let mut set = BTreeSet::new();
    for (k, v) in obj {
        if !k.starts_with('_')
            && let Some(s) = v.as_str()
        {
            set.insert(s.trim_end_matches('/').to_owned());
        }
    }
    if set.is_empty() {
        vec!["~/dev".to_owned()]
    } else {
        set.into_iter().collect()
    }
}

#[must_use]
pub(crate) fn soll_regeln(env_dir: &Path) -> Vec<(String, String)> {
    regeln::soll_regeln(&basen(env_dir))
}

/// Erkennt Hosts in `scheme://...` und SCP-Syntax ohne Credentials nach aussen zu tragen.
#[must_use]
pub(crate) fn remote_host(url: &str) -> String {
    if url.contains("://") {
        return super::url_host(url);
    }
    let before_colon = match url.split_once(':') {
        Some((vor, nach)) if !nach.is_empty() && !nach.contains(['?', '#']) => vor,
        _ => return String::new(),
    };
    if before_colon.contains('/') {
        return String::new();
    }
    let host = before_colon
        .split_once('@')
        .map(|(_, h)| h)
        .unwrap_or(before_colon);
    if host.is_empty() {
        String::new()
    } else {
        host.to_ascii_lowercase()
    }
}

/// Extrahiert sichere credentialfreie GitHub-Pfade fuers SSH-Alias-Umschreiben.
#[must_use]
pub(crate) fn github_pfad(url: &str) -> Option<String> {
    for prefix in ["git@github.com:", "github.com:"] {
        if let Some(pfad) = url.strip_prefix(prefix) {
            if !pfad.is_empty() && !pfad.contains(['?', '#']) {
                return Some(pfad.to_owned());
            }
            return None;
        }
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme_lc = scheme.to_ascii_lowercase();
    if !matches!(scheme_lc.as_str(), "https" | "http" | "ssh") {
        return None;
    }
    if rest.contains(['?', '#']) {
        return None;
    }
    let (authority, path_raw) = rest.split_once('/')?;
    if path_raw.trim_matches('/').is_empty() {
        return None;
    }
    let (user_opt, host_port) = match authority.split_once('@') {
        Some((u, hp)) => {
            if u.contains(':') {
                return None; // Password vorhanden
            }
            (Some(u), hp)
        }
        None => (None, authority),
    };
    if let Some(u) = user_opt
        && !(scheme_lc == "ssh" && u == "git")
    {
        return None;
    }
    let (host, port_opt) = match host_port.split_once(':') {
        Some((h, p)) => (h.to_ascii_lowercase(), Some(p.parse::<u16>().ok()?)),
        None => (host_port.to_ascii_lowercase(), None),
    };
    if host != "github.com" {
        return None;
    }
    let erlaubter_port = match scheme_lc.as_str() {
        "https" => matches!(port_opt, None | Some(443)),
        "http" => matches!(port_opt, None | Some(80)),
        "ssh" => matches!(port_opt, None | Some(22)),
        _ => false,
    };
    if !erlaubter_port {
        return None;
    }
    Some(path_raw.trim_start_matches('/').to_owned())
}

fn github_ssh_remote(url: &str) -> bool {
    if remote_host(url) == ALIAS || url.starts_with("git@github.com:") {
        return true;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("ssh") {
        return false;
    }
    let auth = rest.split('/').next().unwrap_or("");
    let Some((user, hp)) = auth.split_once('@') else {
        return false;
    };
    let host = hp.split(':').next().unwrap_or("");
    user == "git" && host.eq_ignore_ascii_case("github.com")
}

fn zugriffsfehler(stderr: &str) -> &'static str {
    let text = stderr.to_ascii_lowercase();
    for needle in [
        "permission denied",
        "publickey",
        "authentication failed",
        "http 401",
        "http 403",
        "returned error: 403",
    ] {
        if text.contains(needle) {
            return "Authentifizierung abgelehnt";
        }
    }
    for needle in [
        "could not resolve",
        "name or service not known",
        "temporary failure in name resolution",
        "nodename nor servname",
    ] {
        if text.contains(needle) {
            return "Namensaufloesung fehlgeschlagen";
        }
    }
    for needle in [
        "connection timed out",
        "connection refused",
        "no route to host",
    ] {
        if text.contains(needle) {
            return "Verbindung fehlgeschlagen";
        }
    }
    "Git-Transportfehler"
}

fn remote_url(git: &Path, repo: &Path) -> String {
    run_mit_timeout(
        git,
        &["-C", &repo.to_string_lossy(), "remote", "get-url", "origin"],
        Duration::from_secs(5),
        &[],
    )
    .ok()
    .filter(|(c, _, _)| *c == 0)
    .map(|(_, o, _)| o.trim().to_owned())
    .unwrap_or_default()
}

/// Fuehrt nur die SSH/Remote-Probe auf `origin HEAD` ohne interaktive Prompts aus.
pub fn zugriff_pruefen(repo: &Path, home: &Path) -> String {
    let Some(git) = which_programm("git") else {
        return "KEIN Zugriff - git fehlt".to_owned();
    };
    let url = remote_url(&git, repo);
    let env = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "Never"),
        ("SSH_ASKPASS_REQUIRE", "never"),
    ];
    match run_mit_timeout(
        &git,
        &[
            "-C",
            &repo.to_string_lossy(),
            "ls-remote",
            "--exit-code",
            "origin",
            "HEAD",
        ],
        LS_REMOTE_TIMEOUT,
        &env,
    ) {
        Ok((0, _, _)) => "Zugriff steht".to_owned(),
        Ok((_, _, err)) => {
            let key = home.join(".ssh/github_personal");
            if github_ssh_remote(&url) && !key.is_file() {
                format!(
                    "KEIN Zugriff - {} fehlt. Schluessel erzeugen und bei GitHub hinterlegen, dann erneut laufen lassen.",
                    key.display()
                )
            } else {
                format!("KEIN Zugriff - {}", zugriffsfehler(&err))
            }
        }
        Err(_) => format!(
            "KEIN Zugriff - Zeitlimit nach {} Sekunden",
            LS_REMOTE_TIMEOUT.as_secs()
        ),
    }
}

fn ssh_alias(home: &Path) -> Result<String, String> {
    let cfg = home.join(".ssh/config");
    let key = home.join(".ssh/github_personal");
    if cfg.is_file()
        && let Ok(t) = fs::read_to_string(&cfg)
        && t.contains(&format!("Host {ALIAS}"))
    {
        return Ok("SSH-Alias vorhanden".to_owned());
    }
    if let Some(p) = cfg.parent() {
        fs::create_dir_all(p).map_err(|e| format!(".ssh anlegen: {e}"))?;
        let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o700));
    }
    let block = format!(
        "\nHost {ALIAS}\n    HostName github.com\n    User git\n    IdentityFile {}\n    IdentitiesOnly yes\n",
        key.display()
    );
    let mut fh = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&cfg)
        .map_err(|e| format!(".ssh/config oeffnen: {e}"))?;
    fh.write_all(block.as_bytes())
        .map_err(|e| format!(".ssh/config schreiben: {e}"))?;
    let _ = fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600));
    Ok("SSH-Alias angelegt".to_owned())
}

fn global_git_get(git: &Path, schluessel: &str) -> String {
    run_mit_timeout(
        git,
        &["config", "--global", "--get", schluessel],
        Duration::from_secs(5),
        &[],
    )
    .ok()
    .filter(|(c, _, _)| *c == 0)
    .map(|(_, o, _)| o.trim().to_owned())
    .unwrap_or_default()
}

fn global_git_set(git: &Path, args: &[&str]) -> Result<(), String> {
    let mut full = vec!["config", "--global"];
    full.extend_from_slice(args);
    match run_mit_timeout(git, &full, Duration::from_secs(5), &[]) {
        Ok((0, _, _)) => Ok(()),
        Ok((c, _, err)) => Err(format!("git config fehlgeschlagen (Exit {c}): {err}")),
        Err(e) => Err(e),
    }
}

fn identitaetsdateien_schreiben(home: &Path, meldungen: &mut Vec<String>) -> Result<(), String> {
    let ident = home.join(".gitconfig-personal");
    if ident.is_file() {
        meldungen.push("Identitaetsdatei vorhanden".to_owned());
    } else {
        atomar_schreiben_modus(
            &ident,
            format!("[user]\n\temail = {MAIL}\n\tname = {NAME}\n").as_bytes(),
            0o644,
        )
        .map_err(|e| format!("Identitaetsdatei: {e}"))?;
        meldungen.push("Identitaetsdatei angelegt".to_owned());
    }

    let noreply_file = home.join(".gitconfig-github-noreply");
    let noreply_inhalt = format!("[user]\n\temail = {NOREPLY}\n");
    if fs::read_to_string(&noreply_file).ok().as_deref() == Some(noreply_inhalt.as_str()) {
        meldungen.push("noreply-Datei vorhanden".to_owned());
    } else {
        atomar_schreiben_modus(&noreply_file, noreply_inhalt.as_bytes(), 0o644)
            .map_err(|e| format!("noreply-Datei: {e}"))?;
        meldungen.push("noreply-Datei geschrieben".to_owned());
    }

    let firma = home.join(".gitconfig-work");
    if !firma.is_file() {
        meldungen.push(format!(
            "HINWEIS: {} fehlt, die Firmenregeln greifen erst mit dieser Datei",
            firma.display()
        ));
    }
    Ok(())
}

fn maschinenregeln(git: &Path, env_dir: &Path, home: &Path) -> Result<Vec<String>, String> {
    let mut meldungen = Vec::new();
    for (schluessel, wert) in [("user.name", NAME), ("user.email", MAIL)] {
        if global_git_get(git, schluessel) != wert {
            global_git_set(git, &[schluessel, wert])?;
            meldungen.push(format!("{schluessel} als Standard gesetzt"));
        }
    }
    identitaetsdateien_schreiben(home, &mut meldungen)?;

    let ist_raw = run_mit_timeout(
        git,
        &[
            "config",
            "--global",
            "--get-regexp",
            r"^includeif\..*\.path$",
        ],
        Duration::from_secs(5),
        &[],
    )
    .ok()
    .filter(|(c, _, _)| *c == 0)
    .map(|(_, o, _)| o)
    .unwrap_or_default();

    let verwaltet: BTreeSet<_> = [
        home.join(".gitconfig-github-noreply"),
        home.join(".gitconfig-personal"),
        home.join(".gitconfig-work"),
    ]
    .into_iter()
    .collect();

    let mut ist = Vec::new();
    for zeile in ist_raw.lines() {
        if let Some((schluessel, datei)) = zeile.split_once(' ') {
            let trimmed = datei.trim();
            let pfad = PathBuf::from(super::expand_home(trimmed, home));
            if verwaltet.contains(&pfad)
                && let Some(cond) = schluessel
                    .strip_prefix("includeif.")
                    .and_then(|s| s.strip_suffix(".path"))
            {
                ist.push((cond.to_owned(), trimmed.to_owned()));
            }
        }
    }

    let soll = soll_regeln(env_dir);
    if ist == soll {
        meldungen.push(format!("Identitaetsregeln aktuell ({})", soll.len()));
        return Ok(meldungen);
    }
    let mut entfernt = BTreeSet::new();
    for (bed, _) in &ist {
        if entfernt.insert(bed.clone()) {
            global_git_set(git, &["--unset-all", &format!("includeIf.{bed}.path")])?;
        }
    }
    for (bed, datei) in &soll {
        global_git_set(git, &[&format!("includeIf.{bed}.path"), datei])?;
    }
    meldungen.push(format!(
        "Identitaetsregeln geschrieben ({}, vorher {})",
        soll.len(),
        ist.len()
    ));
    Ok(meldungen)
}

/// CLI-Einstieg fuer `kalnor env git-identity`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Home-/Umgebungsordner oder `git` fehlen, `repo` kein
/// Git-Repository ist oder SSH-/Git-Konfigurationsschritte fehlschlagen.
pub fn ausfuehren(
    check_only: bool,
    repo_override: Option<&Path>,
    env_dir_override: Option<&Path>,
) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let repo = repo_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| repo_root_fuer(&env_dir));
    if !repo.join(".git").exists() {
        return Err(Fehler::Bedienung(format!(
            "kein Git-Repo: {}",
            repo.display()
        )));
    }
    if check_only {
        let erg = zugriff_pruefen(&repo, &home);
        println!("  {erg}");
        return Ok(i32::from(erg.starts_with("KEIN")));
    }

    let git =
        which_programm("git").ok_or_else(|| Fehler::Bedienung("git nicht im PATH".to_owned()))?;
    let url = remote_url(&git, &repo);
    let host = remote_host(&url);
    let mut schritte = Vec::new();
    if host == "github.com" || host == ALIAS {
        schritte.push(ssh_alias(&home).map_err(Fehler::Bedienung)?);
    }
    schritte.extend(maschinenregeln(&git, &env_dir, &home).map_err(Fehler::Bedienung)?);
    if host == "github.com" {
        if let Some(pfad) = github_pfad(&url) {
            let neu = format!("git@{ALIAS}:{pfad}");
            match run_mit_timeout(
                &git,
                &[
                    "-C",
                    &repo.to_string_lossy(),
                    "remote",
                    "set-url",
                    "origin",
                    &neu,
                ],
                Duration::from_secs(5),
                &[],
            ) {
                Ok((0, _, _)) => schritte.push("GitHub-Remote auf SSH-Alias umgestellt".to_owned()),
                _ => {
                    schritte.push("FEHLER: GitHub-Remote konnte nicht umgestellt werden".to_owned())
                }
            }
        } else {
            schritte
                .push("GitHub-Remote nicht umgestellt (URL-Format nicht unterstuetzt)".to_owned());
        }
    } else if host == ALIAS {
        schritte.push("Remote nutzt den Alias".to_owned());
    } else if !url.is_empty() {
        schritte.push(format!("Remote auf {host} unveraendert"));
    }

    for s in &schritte {
        println!("  {s}");
    }
    if schritte.iter().any(|s| s.starts_with("FEHLER:")) {
        return Ok(1);
    }
    let erg = zugriff_pruefen(&repo, &home);
    println!("  {erg}");
    Ok(i32::from(erg.starts_with("KEIN")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_host_und_github_pfad_parsen_sicher() {
        assert_eq!(
            remote_host("ssh://git@git.example.invalid:2222/a/b.git"),
            "git.example.invalid"
        );
        assert_eq!(
            remote_host("git@github.com:example-user/x.git"),
            "github.com"
        );
        assert_eq!(
            github_pfad("https://github.com/example-user/demo.git").as_deref(),
            Some("example-user/demo.git")
        );
        assert_eq!(github_pfad("https://user:secret@github.com/a/b.git"), None);
        assert_eq!(github_pfad("https://github.com/a/b.git?x=1"), None);
    }

    #[test]
    fn include_if_reihenfolge_setzt_firma_zuletzt() {
        let t = tempfile::tempdir().unwrap();
        fs::write(
            t.path().join("environment.json"),
            r#"{"repo_basis":{"desktop":{"linux":"~/dev","windows":"C:/dev"}}}"#,
        )
        .unwrap();
        let regeln = soll_regeln(t.path());
        let first_idx = regeln
            .iter()
            .position(|(c, _)| c.starts_with("hasconfig:remote.*.url:git@github.com:*"))
            .unwrap();
        let gitea_idx = regeln
            .iter()
            .position(|(c, _)| c.contains("git.example.invalid"))
            .unwrap();
        let firma_idx = regeln
            .iter()
            .position(|(_, f)| f == "~/.gitconfig-work")
            .unwrap();
        assert!(first_idx < gitea_idx && gitea_idx < firma_idx);
    }
}
