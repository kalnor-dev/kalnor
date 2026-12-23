//! Sicherer Windows-Bootstrap: neue Regeldateien publizieren, Bestand erhalten.

use std::io;
use std::path::Path;

use crate::fehler::Fehler;
use crate::wissen::windows::Wurzel;

use super::{
    acl_pruefen, atomar_schreiben_modus, finde_env_dir, home_dir, privates_verzeichnis_anlegen,
    registry_lesen, sync_sperre, vertraute_konten,
};

const ZIELE: [&str; 4] = [
    ".claude/CLAUDE.md",
    ".codex/AGENTS.md",
    ".kimi-code/AGENTS.md",
    ".gemini/AGENTS.md",
];

pub(super) fn ausfuehren(bootstrap: bool, env_dir: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir)?;
    let quelle = registry_lesen(&env_dir.join("AGENTS.md"))?
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| Fehler::Bedienung("Kanonische AGENTS.md fehlt oder ist leer".to_owned()))?;
    let _sperre = sync_sperre()?;
    // Das Benutzerprofil bleibt verankert. Alle Ziele werden vor dem Anlegen
    // geprueft. Ein Konflikt in einem anderen Client blockiert den Bootstrap.
    let wurzel = Wurzel::schreibend_oeffnen(&home)?;
    let vertraut = vertraute_konten()?;
    acl_pruefen(wurzel.ordner_handle(), &vertraut, true)?;
    let mut neu = Vec::new();
    let mut gleich = 0;
    for relativ in ZIELE {
        let ziel = wurzel.pfad().join(relativ);
        let Some(parent) = ziel.parent() else {
            return Err(Fehler::Bedienung("Ungueltiger Zielpfad".to_owned()));
        };
        match Wurzel::schreibend_oeffnen(parent) {
            Ok(ordner) => acl_pruefen(ordner.ordner_handle(), &vertraut, true)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if bootstrap {
                    neu.push(ziel);
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        match registry_lesen(&ziel)? {
            Some(alt) if alt == quelle => gleich += 1,
            Some(_) => {
                return Err(Fehler::Bedienung(format!(
                    "{relativ} weicht ab. Windows ersetzt oder migriert vorhandene Regeldateien nicht."
                )));
            }
            None => neu.push(ziel),
        }
    }

    for ziel in &neu {
        let Some(parent) = ziel.parent() else {
            return Err(Fehler::Bedienung("Ungueltiger Zielpfad".to_owned()));
        };
        privates_verzeichnis_anlegen(parent)?;
        // Kein REPLACE_EXISTING. Ein konkurrierend angelegtes Ziel bleibt erhalten.
        atomar_schreiben_modus(ziel, None, quelle.as_bytes())?;
    }
    println!("Regeln: {} angelegt, {gleich} bereits aktuell", neu.len());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publikation_ersetzt_keinen_inzwischen_angelegten_bestand() {
        let test = tempfile::tempdir().unwrap();
        let sid = win_custody::current_user_sid_string().unwrap();
        let acl = win_custody::SecurityDescriptor::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
        .unwrap();
        acl.apply_to_tree(test.path(), true).unwrap();

        let ziel = test.path().join("AGENTS.md");
        std::fs::write(&ziel, b"konkurrierender Bestand").unwrap();
        assert!(atomar_schreiben_modus(&ziel, None, b"kanonisch").is_err());
        assert_eq!(std::fs::read(ziel).unwrap(), b"konkurrierender Bestand");
        assert_eq!(std::fs::read_dir(test.path()).unwrap().count(), 1);
    }
}
