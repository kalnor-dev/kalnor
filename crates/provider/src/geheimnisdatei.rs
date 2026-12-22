//! Erkennung typischer Geheimnisdateien im Projekt.
//!
//! Die Lesewerkzeuge der eigenen Schleife (`read_file`, `search`,
//! `list_directory`) liefern solche Dateien standardmaessig nicht, sondern
//! [`GESPERRT_TEXT`]. Freigabe pro Lauf mit `kalnor run --allow-secret-files`.
//! Nicht betroffen: `execute_command` (liest weiter alles im Projekt; der
//! Persistenzfilter aus `kalnor-geheimnis` schuetzt dann das Ledger).

use std::path::Path;

/// Ergebnistext fuer eine gesperrte Datei.
pub const GESPERRT_TEXT: &str = "gesperrt (Geheimnisdatei), Freigabe mit --allow-secret-files";

const SCHLUESSEL_ENDUNGEN: [&str; 9] = [
    "pem", "key", "p12", "pfx", "jks", "keystore", "tfvars", "tfstate", "env",
];
const BEISPIEL_ENDUNGEN: [&str; 4] = ["example", "sample", "template", "dist"];
const SSH_PRAEFIXE: [&str; 4] = ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"];
const FESTE_NAMEN: [&str; 7] = [
    ".npmrc",
    ".pypirc",
    ".netrc",
    "_netrc",
    ".envrc",
    ".git-credentials",
    "credentials.json",
];
/// Ordner, in denen `credentials*.json` und `credentials` als Zugangsdaten gelten.
const ZUGANG_ORDNER: [&str; 4] = [".aws", "gcloud", ".gcloud", ".config"];

/// Ist `pfad` (relativ zum Projekt oder absolut) eine typische Geheimnisdatei?
#[must_use]
pub fn ist_geheimnisdatei(pfad: &Path) -> bool {
    let Some(name) = pfad.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if name == ".env"
        || name.starts_with(".env.")
        || name.starts_with(".env-")
        || name.starts_with(".env_")
    {
        // `.env.example`, `.env-sample` und aehnliche Vorlagen bleiben lesbar.
        let beispiel = name
            .rsplit(['.', '-', '_'])
            .next()
            .is_some_and(|e| BEISPIEL_ENDUNGEN.contains(&e));
        return !beispiel;
    }
    if FESTE_NAMEN.contains(&name.as_str()) {
        return true;
    }
    if SSH_PRAEFIXE.iter().any(|p| name.starts_with(p)) {
        return !name.ends_with(".pub");
    }
    if let Some((_, endung)) = name.rsplit_once('.')
        && SCHLUESSEL_ENDUNGEN.contains(&endung)
    {
        return true;
    }
    if name == "config.json"
        && pfad
            .components()
            .any(|k| k.as_os_str().to_str().is_some_and(|k| k == ".docker"))
    {
        return true;
    }
    let in_zugangsordner = pfad.components().any(|k| {
        k.as_os_str()
            .to_str()
            .is_some_and(|k| ZUGANG_ORDNER.contains(&k.to_ascii_lowercase().as_str()))
    });
    if in_zugangsordner
        && (name == "credentials" || (name.contains("credentials") && name.ends_with(".json")))
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gesperrte_namen() {
        for p in [
            ".env",
            "app/.env",
            ".env.local",
            ".env.production",
            "cert/server.pem",
            "a/KEY.PEM",
            "tls/private.key",
            "id_rsa",
            ".ssh/id_rsa_work",
            "id_ed25519",
            ".npmrc",
            "x/.pypirc",
            ".netrc",
            ".aws/credentials",
            ".aws/credentials.json",
            "home/.config/gcloud/application_default_credentials.json",
            "store.p12",
            "prod.env",
            ".env-prod",
            ".env_local",
            ".envrc",
            "credentials.json",
            "sub/credentials.json",
            ".git-credentials",
            ".docker/config.json",
            "infra/prod.tfvars",
            "terraform.tfstate",
            "app.jks",
            "release.keystore",
        ] {
            assert!(ist_geheimnisdatei(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn freigegebene_namen() {
        for p in [
            ".env.example",
            ".env.sample",
            ".env-example",
            ".env.template",
            "src/environment.rs",
            "env.md",
            "keyboard.json",
            "key.rs",
            "monkey",
            "id_rsa.pub",
            "docs/credentials-howto.md",
            "README.md",
            "config.json",
            "pem.txt",
            "variables.tf",
        ] {
            assert!(!ist_geheimnisdatei(Path::new(p)), "{p}");
        }
    }
}
