//! Plattformneutrale Reihenfolge der Git-Identitaetsregeln.

pub(super) const ALIAS: &str = "github.com-personal";
pub(super) const GITEA_HOST: &str = "git.example.invalid";
pub(super) const FIRMEN_ALIAS: &str = "github.com-work";
pub(super) const FIRMEN_OWNER: [&str; 2] = ["work-org", "work-user"];

pub(super) fn ohne_case(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphabetic() {
            out.push('[');
            out.push(ch.to_ascii_lowercase());
            out.push(ch.to_ascii_uppercase());
            out.push(']');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Liefert deterministische `(Bedingung, Identitaetsdatei)`-Paare; die spaetere gewinnt.
#[must_use]
pub(super) fn soll_regeln(b: &[String]) -> Vec<(String, String)> {
    let noreply = "~/.gitconfig-github-noreply".to_owned();
    let privat = "~/.gitconfig-personal".to_owned();
    let firma = "~/.gitconfig-work".to_owned();
    let url = "hasconfig:remote.*.url:";
    let mut regeln = Vec::new();
    for muster in [
        "git@github.com:*/**".to_owned(),
        format!("git@{ALIAS}:*/**"),
        "ssh://git@github.com/**".to_owned(),
        format!("ssh://git@{ALIAS}/**"),
        "https://github.com/**".to_owned(),
        "https://*@github.com/**".to_owned(),
    ] {
        regeln.push((format!("{url}{muster}"), noreply.clone()));
    }
    for basis in b {
        regeln.push((format!("gitdir/i:{basis}/github.com/"), noreply.clone()));
    }
    for muster in [
        format!("ssh://git@{GITEA_HOST}:2222/**"),
        format!("ssh://git@{GITEA_HOST}/**"),
        format!("git@{GITEA_HOST}:*/**"),
        format!("https://{GITEA_HOST}/**"),
    ] {
        regeln.push((format!("{url}{muster}"), privat.clone()));
    }
    for basis in b {
        regeln.push((format!("gitdir/i:{basis}/{GITEA_HOST}/"), privat.clone()));
    }
    for muster in [
        format!("git@{FIRMEN_ALIAS}:*/**"),
        format!("ssh://git@{FIRMEN_ALIAS}/**"),
    ] {
        regeln.push((format!("{url}{muster}"), firma.clone()));
    }
    for owner in FIRMEN_OWNER {
        let glob = ohne_case(owner);
        for muster in [
            format!("git@github.com:{glob}/**"),
            format!("ssh://git@github.com/{glob}/**"),
            format!("https://github.com/{glob}/**"),
            format!("https://*@github.com/{glob}/**"),
        ] {
            regeln.push((format!("{url}{muster}"), firma.clone()));
        }
        for basis in b {
            regeln.push((
                format!("gitdir/i:{basis}/github.com/{owner}/"),
                firma.clone(),
            ));
        }
    }
    regeln
}
