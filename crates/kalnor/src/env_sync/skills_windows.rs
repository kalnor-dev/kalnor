//! Verlinkt Skills unter Windows ueber lokal verankerte NTFS-Junctions.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf, Prefix};

use tarseer_nt::Buffer;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

use crate::fehler::Fehler;
use crate::wissen::windows::Wurzel;

const QUELLEN: [&str; 2] = ["skills-extern", "skills"];
const NUR_CLAUDE: &str = "skills-claude";
const ZIELE: [&str; 4] = [
    ".claude/skills",
    ".codex/skills",
    ".kimi-code/skills",
    ".gemini/config/skills",
];

type Skills = BTreeMap<String, (String, PathBuf)>;

fn sammle(dir: &Path, result: &mut Skills) -> io::Result<()> {
    let mut root = match Wurzel::oeffnen(dir) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    super::pruefe_vertrauen(root.ordner_handle())?;
    let mut budget = 4096;
    let entries = root.liste_wurzel(&mut budget, &mut Buffer::default(), false)?;
    let mut neue_skills = Skills::new();
    for entry in entries.into_iter().filter(|entry| entry.ordner) {
        let Some(name) = entry.name.to_str().filter(|name| skill_name(name)) else {
            continue;
        };
        let skill = Wurzel::oeffnen(&root.pfad().join(&entry.name))?;
        let datei = match skill.oeffne_datei(Path::new("SKILL.md")) {
            Ok(datei) => datei,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        super::pruefe_vertrauen(skill.ordner_handle())?;
        super::pruefe_vertrauen(&datei)?;
        if neue_skills
            .insert(
                name.to_ascii_lowercase(),
                (name.to_owned(), skill.pfad().to_path_buf()),
            )
            .is_some()
        {
            return Err(io::Error::other("Windows-Skillnamen sind mehrdeutig"));
        }
    }
    result.extend(neue_skills);
    Ok(())
}

fn skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[derive(Debug, PartialEq, Eq)]
struct Verbindung {
    volume: u64,
    index: u64,
    ziel: PathBuf,
}

enum Bestand {
    Fehlend,
    Fremd,
    Link(Verbindung),
}

fn bestand(pfad: &Path) -> io::Result<Bestand> {
    let datei = match OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(pfad)
    {
        Ok(datei) => datei,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Bestand::Fehlend),
        Err(e) => return Err(e),
    };
    let meta = datei.metadata()?;
    let link_attribute = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
    if meta.file_attributes() & link_attribute != link_attribute {
        return Ok(Bestand::Fremd);
    }
    let ziel = match fs::read_link(pfad) {
        Ok(ziel) => ziel,
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Ok(Bestand::Fremd),
        Err(e) => return Err(e),
    };
    super::pruefe_vertrauen(&datei)?;
    let info = winx::winapi_util::file::information(&datei)?;
    Ok(Bestand::Link(Verbindung {
        volume: info.volume_serial_number(),
        index: info.file_index(),
        ziel,
    }))
}

fn lokaler_vergleichspfad(pfad: &Path) -> Option<String> {
    let mut teile = pfad.components();
    let Component::Prefix(prefix) = teile.next()? else {
        return None;
    };
    let laufwerk = match prefix.kind() {
        Prefix::Disk(laufwerk) | Prefix::VerbatimDisk(laufwerk) => laufwerk,
        _ => return None,
    };
    if teile.next()? != Component::RootDir {
        return None;
    }
    let mut norm = char::from(laufwerk.to_ascii_lowercase()).to_string();
    norm.push(':');
    for teil in teile {
        let Component::Normal(teil) = teil else {
            return None;
        };
        let teil = teil.to_str()?;
        if teil.ends_with(['.', ' ']) || teil.contains(['/', '\\', ':', '\0']) {
            return None;
        }
        norm.push('/');
        norm.push_str(&teil.to_ascii_lowercase());
    }
    Some(norm)
}

fn verwalteter_link(link: &Verbindung, name: &str, wurzeln: &[String]) -> bool {
    let Some(norm) = lokaler_vergleichspfad(&link.ziel) else {
        return false;
    };
    norm.rsplit_once('/').is_some_and(|(ordner, ziel_name)| {
        name.eq_ignore_ascii_case(ziel_name) && wurzeln.iter().any(|root| root == ordner)
    })
}

fn verschiebe(von: &Path, bis: &Path) -> io::Result<()> {
    let unicode = |pfad: &Path| {
        pfad.to_str()
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other("Skillpfad ist kein Unicode"))
    };
    winsafe::MoveFileEx(
        &unicode(von)?,
        Some(&unicode(bis)?),
        winsafe::co::MOVEFILE::WRITE_THROUGH,
    )
    .map_err(|e| io::Error::from_raw_os_error(e.raw() as i32))
}

fn temp_name(ordner: &Path) -> io::Result<PathBuf> {
    let id = kalnor_protokoll::RunId::neu().map_err(io::Error::other)?;
    Ok(ordner.join(format!(".kalnor-skill-{}", id.as_str())))
}

fn link_verschieben(pfad: &Path, erwartet: &Verbindung, zwischen: &Path) -> io::Result<()> {
    // Ein Wechsel zwischen Lesen und Verschieben wird unter dem zufaelligen
    // Namen erneut anhand der Datei-ID erkannt. Ein fremdes Objekt wird
    // zurueckgeschoben oder bei erneuter Kollision unangetastet aufbewahrt.
    verschiebe(pfad, zwischen)?;
    if matches!(bestand(zwischen), Ok(Bestand::Link(link)) if link == *erwartet) {
        return Ok(());
    }
    verschiebe(zwischen, pfad)?;
    Err(io::Error::other("Skill-Link wurde gleichzeitig geaendert"))
}

fn wende_link_an(ordner: &Path, name: &str, quelle: &Path, wurzeln: &[String]) -> io::Result<bool> {
    let pfad = ordner.join(name);
    let vorher = match bestand(&pfad)? {
        Bestand::Fehlend => None,
        Bestand::Fremd => return Ok(false),
        Bestand::Link(link) => {
            if let Some(quelle_norm) = lokaler_vergleichspfad(quelle)
                && lokaler_vergleichspfad(&link.ziel).as_deref() == Some(quelle_norm.as_str())
            {
                return Ok(false);
            }
            if !verwalteter_link(&link, name, wurzeln) {
                return Ok(false);
            }
            Some(link)
        }
    };
    let root = Wurzel::oeffnen(quelle)?;
    let skill = root.oeffne_datei(Path::new("SKILL.md"))?;
    super::pruefe_vertrauen(root.ordner_handle())?;
    super::pruefe_vertrauen(&skill)?;
    let neuer_link = temp_name(ordner)?;
    if let Err(e) = junction::create(root.pfad(), &neuer_link) {
        let _ = fs::remove_dir(&neuer_link);
        return Err(e);
    }
    let ergebnis = (|| {
        if let Some(vorher) = vorher {
            let alt = temp_name(ordner)?;
            link_verschieben(&pfad, &vorher, &alt)?;
            if let Err(e) = verschiebe(&neuer_link, &pfad) {
                verschiebe(&alt, &pfad)?;
                return Err(e);
            }
            fs::remove_dir(&alt)?;
        } else {
            verschiebe(&neuer_link, &pfad)?;
        }
        Ok(true)
    })();
    if ergebnis.is_err() {
        let _ = fs::remove_dir(&neuer_link);
    }
    ergebnis
}

fn skill_quellen(env_dir: &Path) -> io::Result<(Skills, Skills)> {
    let mut shared = Skills::new();
    let mut claude = Skills::new();
    for q in QUELLEN {
        sammle(&env_dir.join(q), &mut shared)?;
    }
    sammle(&env_dir.join(NUR_CLAUDE), &mut claude)?;
    Ok((shared, claude))
}

/// Prueft nur vorhandene Ziel-Junctions, ohne ein Ziel anzulegen oder ihm zu folgen.
pub(super) fn pruefe_links(env_dir: &Path, home: &Path) -> io::Result<(usize, usize)> {
    let (shared, claude) = skill_quellen(env_dir)?;
    let mut erwartet = 0;
    let mut korrekt = 0;
    for (index, rel) in ZIELE.into_iter().enumerate() {
        let pfad = home.join(rel);
        // Kimi ist ein optionaler API-Client. Der lokale Bestand wird nur geprueft,
        // wenn sein Konfigurationsordner vorhanden ist.
        if index == 2
            && let Err(fehler) = Wurzel::oeffnen(&home.join(".kimi-code"))
        {
            if fehler.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(fehler);
        }
        let eintraege = shared.values().chain(
            claude
                .iter()
                .filter(|(name, _)| index == 0 && !shared.contains_key(*name))
                .map(|(_, eintrag)| eintrag),
        );
        let ziel = match Wurzel::oeffnen(&pfad) {
            Ok(ziel) => {
                super::pruefe_vertrauen(ziel.ordner_handle())?;
                Some(ziel)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        for (name, quelle) in eintraege {
            erwartet += 1;
            if let Some(ziel) = &ziel {
                let link_pfad = ziel.pfad().join(name);
                if let Bestand::Link(link) = bestand(&link_pfad)?
                    && junction::exists(&link_pfad)?
                    && lokaler_vergleichspfad(quelle).is_some_and(|pfad| {
                        lokaler_vergleichspfad(&link.ziel).as_deref() == Some(&pfad)
                    })
                {
                    korrekt += 1;
                }
            }
        }
    }
    Ok((korrekt, erwartet))
}

pub(super) fn ausfuehren(env_dir_override: Option<&Path>) -> Result<i32, Fehler> {
    let home = super::home_dir()?;
    let env_dir = super::finde_env_dir(env_dir_override)?;
    let _sperre = super::sync_sperre()?;
    let root = Wurzel::oeffnen(&env_dir)?;
    let env_dir = root.pfad();
    let (shared, claude) = skill_quellen(env_dir)?;
    if shared.is_empty() && claude.is_empty() {
        return Err(Fehler::Bedienung(
            "Keine Skills in der Registry-Umgebung gefunden".to_owned(),
        ));
    }
    let managed = [
        env_dir.to_path_buf(),
        env_dir.parent().unwrap_or(env_dir).join("ai"),
    ]
    .into_iter()
    .flat_map(|umgebung| {
        [QUELLEN[0], QUELLEN[1], NUR_CLAUDE]
            .into_iter()
            .filter_map(move |q| lokaler_vergleichspfad(&umgebung.join(q)))
    })
    .collect::<Vec<_>>();
    let mut angelegt = 0;
    let mut bereinigt = 0;
    for (index, rel) in ZIELE.into_iter().enumerate() {
        let pfad = home.join(rel);
        let eltern = pfad
            .parent()
            .ok_or_else(|| io::Error::other("Skillziel ohne Elternordner"))?;
        match Wurzel::oeffnen(eltern) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
        super::privates_verzeichnis_anlegen(&pfad)?;
        let mut target = Wurzel::schreibend_oeffnen(&pfad)?;
        let mut budget = 4096;
        let entries = target.liste_wurzel(&mut budget, &mut Buffer::default(), true)?;
        for (name, quelle) in shared.values() {
            if wende_link_an(target.pfad(), name, quelle, &managed)? {
                angelegt += 1;
            }
        }
        if index == 0 {
            for (key, (name, quelle)) in &claude {
                if !shared.contains_key(key)
                    && wende_link_an(target.pfad(), name, quelle, &managed)?
                {
                    angelegt += 1;
                }
            }
        }
        for entry in entries
            .into_iter()
            .filter(|entry| entry.ordner && entry.reparse)
        {
            let Some(name) = entry.name.to_str().filter(|name| skill_name(name)) else {
                continue;
            };
            let key = name.to_ascii_lowercase();
            if shared.contains_key(&key) || (index == 0 && claude.contains_key(&key)) {
                continue;
            }
            let pfad = target.pfad().join(name);
            if let Bestand::Link(link) = bestand(&pfad)?
                && verwalteter_link(&link, name, &managed)
            {
                let alt = temp_name(target.pfad())?;
                link_verschieben(&pfad, &link, &alt)?;
                fs::remove_dir(&alt)?;
                bereinigt += 1;
            }
        }
    }
    println!("Skills: {angelegt} verlinkt, {bereinigt} bereinigt");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zwischenzeitlich_ersetzter_link_wird_nicht_geloescht() {
        let t = tempfile::tempdir().unwrap();
        let sid = win_custody::current_user_sid_string().unwrap();
        win_custody::SecurityDescriptor::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
        .unwrap()
        .apply_to_tree(t.path(), true)
        .unwrap();
        let quelle = t.path().join("quelle");
        let link = t.path().join("link");
        let zwischen = t.path().join("zwischen");
        fs::create_dir(&quelle).unwrap();
        junction::create(&quelle, &link).unwrap();
        let Bestand::Link(vorher) = bestand(&link).unwrap() else {
            panic!("Test-Junction fehlt");
        };

        fs::remove_dir(&link).unwrap();
        fs::create_dir(&link).unwrap();
        fs::write(link.join("anderer-bestand"), b"erhalten").unwrap();
        assert!(link_verschieben(&link, &vorher, &zwischen).is_err());
        assert_eq!(fs::read(link.join("anderer-bestand")).unwrap(), b"erhalten");
        assert!(!zwischen.exists());
        assert!(quelle.is_dir());
    }
}
