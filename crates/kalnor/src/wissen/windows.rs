//! Gekapselter Windows-Wissenszugriff ohne eigenes unsafe.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::SystemTime;

use cap_primitives::fs::{OpenOptions as RelativOptionen, OpenOptionsExt as _};
use gix_index::hash::{Kind, hasher};
use tarseer_nt::{Buffer, Directory};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub(crate) struct Wurzel {
    ordner: File,
    vorfahren: Vec<File>,
    leseordner: Directory,
    pfad: PathBuf,
}

pub(crate) struct OrdnerEintrag {
    pub name: OsString,
    pub ordner: bool,
    pub reparse: bool,
}

impl Wurzel {
    pub(crate) fn oeffnen(pfad: &Path) -> io::Result<Self> {
        Self::oeffnen_mit_freigabe(pfad, FILE_SHARE_READ)
    }

    pub(crate) fn schreibend_oeffnen(pfad: &Path) -> io::Result<Self> {
        Self::oeffnen_mit_freigabe(pfad, FILE_SHARE_READ | FILE_SHARE_WRITE)
    }

    fn oeffnen_mit_freigabe(pfad: &Path, letzte_freigabe: u32) -> io::Result<Self> {
        let (volume, erwartete_serie) = lokales_volume(pfad)?;
        let teile = dateipfad_teile(pfad.strip_prefix(volume).map_err(io::Error::other)?)?;
        let mut files = vec![
            OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(volume)?,
        ];
        let volumen_handle = files
            .last()
            .ok_or_else(|| io::Error::other("Laufwerk fehlt"))?;
        typ_pruefen(volumen_handle, true)?;
        let normalisiert = winx::file::get_file_path(volumen_handle)?;
        if normalisiert.components().count() != 2
            || laufwerksbuchstabe(&normalisiert) != laufwerksbuchstabe(volume)
            || winx::winapi_util::file::information(volumen_handle)?.volume_serial_number()
                != erwartete_serie
        {
            return Err(io::Error::other("Laufwerksalias wird nicht unterstuetzt"));
        }
        let mut leseordner = Directory::open(&normalisiert)?;
        let optionen = relativ_optionen();
        let mut letzte_optionen = relativ_optionen();
        letzte_optionen.share_mode(letzte_freigabe);
        let anzahl = teile.len();
        for (index, teil) in teile.into_iter().enumerate() {
            // Die Handles aller Vorfahren bleiben offen, bis sowohl Lese-
            // als auch Auflistungswurzel stehen. FILE_SHARE_READ verwehrt
            // konkurrierendes Umbenennen und Ersetzen.
            let eltern = files
                .last()
                .ok_or_else(|| io::Error::other("Wurzel fehlt"))?;
            let optionen = if index + 1 == anzahl {
                &letzte_optionen
            } else {
                &optionen
            };
            let kind = cap_primitives::fs::open(eltern, Path::new(teil), optionen)?;
            typ_pruefen(&kind, true)?;
            files.push(kind);
            leseordner = listen_ordner(&leseordner, teil)?;
        }
        let ordner = files
            .pop()
            .ok_or_else(|| io::Error::other("Wurzel fehlt"))?;
        let pfad = winx::file::get_file_path(&ordner)?;
        Ok(Self {
            ordner,
            vorfahren: files,
            leseordner,
            pfad,
        })
    }

    /// Jede Komponente wird einzeln relativ zum geoeffneten Eltern-Handle
    /// geoeffnet. Namen werden nie nach einer Pfadpruefung erneut aufgeloest.
    fn relativ_oeffnen(&self, pfad: &Path, ordner: bool) -> io::Result<File> {
        self.relativ_oeffnen_mit_link_pruefung(pfad, ordner, true)
    }

    fn relativ_oeffnen_mit_link_pruefung(
        &self,
        pfad: &Path,
        ordner: bool,
        einzelner_hardlink: bool,
    ) -> io::Result<File> {
        let teile = dateipfad_teile(pfad)?;
        let mut aktuell = self.ordner.try_clone()?;
        let mut erwartet = self.pfad.clone();
        let optionen = relativ_optionen();
        for (i, teil) in teile.iter().enumerate() {
            let ist_ordner = i + 1 != teile.len() || ordner;
            let kind = cap_primitives::fs::open(&aktuell, Path::new(teil), &optionen)?;
            typ_pruefen_mit_link(&kind, ist_ordner, einzelner_hardlink)?;
            erwartet.push(teil);
            if winx::file::get_file_path(&kind)? != erwartet {
                return Err(io::Error::other("Wissenspfad enthaelt einen Alias"));
            }
            aktuell = kind;
        }
        Ok(aktuell)
    }

    pub(crate) fn pfad(&self) -> &Path {
        &self.pfad
    }

    pub(crate) fn ordner_handle(&self) -> &File {
        &self.ordner
    }

    pub(crate) fn vorfahren(&self) -> &[File] {
        &self.vorfahren
    }

    pub(crate) fn oeffne_datei(&self, pfad: &Path) -> io::Result<File> {
        self.relativ_oeffnen(pfad, false)
    }

    pub(super) fn oeffne_ordner(&self, pfad: &Path) -> io::Result<File> {
        self.relativ_oeffnen(pfad, true)
    }

    pub(crate) fn oeffne_systemdatei(&self, pfad: &Path) -> io::Result<File> {
        self.relativ_oeffnen_mit_link_pruefung(pfad, false, false)
    }

    pub(crate) fn lies(&self, pfad: &Path, grenze: u64) -> io::Result<Option<Vec<u8>>> {
        let datei = self.oeffne_datei(pfad)?;
        if datei.metadata()?.len() > grenze {
            return Ok(None);
        }
        let mut puffer = Vec::new();
        datei.take(grenze + 1).read_to_end(&mut puffer)?;
        Ok((puffer.len() as u64 <= grenze).then_some(puffer))
    }

    pub(super) fn liste(
        &self,
        pfad: &Path,
        budget: &mut usize,
        puffer: &mut Buffer,
    ) -> io::Result<Vec<OrdnerEintrag>> {
        // Haelt das ueberpruefte Verzeichnis offen, solange das zweite
        // Handle zur Auflistung eingerichtet ist und benutzt wird.
        let _wache = self.oeffne_ordner(pfad)?;
        let teile = dateipfad_teile(pfad)?;
        let (erster, weitere) = teile
            .split_first()
            .ok_or_else(|| io::Error::other("leerer relativer Wissenspfad"))?;
        let mut ordner = listen_ordner(&self.leseordner, erster)?;
        for teil in weitere {
            ordner = listen_ordner(&ordner, teil)?;
        }
        Self::ordner_eintraege(&mut ordner, budget, puffer, false)
    }

    pub(crate) fn liste_wurzel(
        &mut self,
        budget: &mut usize,
        puffer: &mut Buffer,
        include_reparse: bool,
    ) -> io::Result<Vec<OrdnerEintrag>> {
        Self::ordner_eintraege(&mut self.leseordner, budget, puffer, include_reparse)
    }

    fn ordner_eintraege(
        ordner: &mut Directory,
        budget: &mut usize,
        puffer: &mut Buffer,
        include_reparse: bool,
    ) -> io::Result<Vec<OrdnerEintrag>> {
        let mut eintraege = Vec::new();
        let mut abgeschnitten = false;
        ordner.list(puffer, |eintrag| {
            if *budget == 0 {
                abgeschnitten = true;
                return false;
            }
            *budget -= 1;
            let attribute = eintrag.metadata.attributes;
            let reparse = attribute & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            if !reparse || include_reparse {
                eintraege.push(OrdnerEintrag {
                    name: OsString::from_wide(&eintrag.name().collect::<Vec<_>>()),
                    ordner: attribute & FILE_ATTRIBUTE_DIRECTORY != 0,
                    reparse,
                });
            }
            true
        })?;
        if abgeschnitten {
            return Err(io::Error::other("zu viele Wissensdateien und Ordner"));
        }
        Ok(eintraege)
    }

    pub(super) fn git_index(&self) -> Result<gix_index::State, String> {
        const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;
        let _git = self
            .relativ_oeffnen(Path::new(".git"), true)
            .map_err(|e| format!("Git-Verzeichnis nicht sicher lesbar: {e}"))?;
        let index = self
            .lies(Path::new(".git/index"), MAX_INDEX_BYTES)
            .map_err(|e| format!("Git-Index nicht sicher lesbar: {e}"))?
            .ok_or("Git-Index ueberschreitet 8 MiB")?;
        parse_index(&index)
    }
}

fn parse_index(bytes: &[u8]) -> Result<gix_index::State, String> {
    const MAX_DATEIEN: u32 = 50_000;
    let [b'D', b'I', b'R', b'C', v0, v1, v2, v3, n0, n1, n2, n3, ..] = bytes else {
        return Err("Git-Index: ungueltiger Header".to_owned());
    };
    let version = u32::from_be_bytes([*v0, *v1, *v2, *v3]);
    if !matches!(version, 2..=4) {
        return Err(format!(
            "Git-Index: Version {version} wird derzeit nicht geprueft"
        ));
    }
    let anzahl = u32::from_be_bytes([*n0, *n1, *n2, *n3]);
    if anzahl > MAX_DATEIEN {
        return Err("Git-Index: zu viele Eintraege".to_owned());
    }
    let mut index = None;
    let mut v4_fehler = None;
    for art in [Kind::Sha1, Kind::Sha256] {
        let Some(ende) = bytes.len().checked_sub(art.len_in_bytes()) else {
            continue;
        };
        let (daten, checksum) = bytes.split_at(ende);
        let mut pruefsumme = hasher(art);
        pruefsumme.update(daten);
        if !checksum.iter().all(|&b| b == 0)
            && !pruefsumme
                .try_finalize()
                .is_ok_and(|id| id.as_slice() == checksum)
        {
            continue;
        }
        if version == 4
            && let Err(e) = pruefe_v4_pfadgroessen(
                daten.get(12..).unwrap_or_default(),
                anzahl,
                art.len_in_bytes(),
                8 * 1024 * 1024,
            )
        {
            v4_fehler = Some(e);
            continue;
        }
        let optionen = gix_index::decode::Options {
            thread_limit: Some(1),
            alloc_limit_bytes: Some(8 * 1024 * 1024),
            ..Default::default()
        };
        let Ok((zustand, _)) =
            gix_index::State::from_bytes(bytes, SystemTime::UNIX_EPOCH.into(), art, optionen)
        else {
            continue;
        };
        if index.is_some() {
            return Err("Git-Index: mehrdeutiges Objektformat".to_owned());
        }
        index = Some(zustand);
    }
    let index =
        index.ok_or_else(|| v4_fehler.unwrap_or("Git-Index: Format oder Pruefsumme ungueltig"))?;
    if index.link().is_some() || index.is_sparse() {
        return Err(
            "Git-Index: Split- und Sparse-Indizes werden derzeit nicht geprueft".to_owned(),
        );
    }
    Ok(index)
}

/// Prueft nur Laengen und Offsets vor dem eigentlichen Git-Index-Decoder.
fn pruefe_v4_pfadgroessen(
    mut daten: &[u8],
    anzahl: u32,
    hash_bytes: usize,
    budget: usize,
) -> Result<(), &'static str> {
    const FORMATFEHLER: &str = "Git-Index v4: ungueltige Pfadkodierung";
    const MAX_PFAD_BYTES: usize = 32 * 1024;
    let flag_offset = 40 + hash_bytes;
    let mut vorher = 0_usize;
    let mut gesamt = 0_usize;
    for _ in 0..anzahl {
        let erweitert = daten.get(flag_offset).ok_or(FORMATFEHLER)? & 0x40 != 0;
        daten = daten
            .get(flag_offset + 2 + usize::from(erweitert) * 2..)
            .ok_or(FORMATFEHLER)?;
        let (entfernt, rest) = v4_entfernte_bytes(daten).ok_or(FORMATFEHLER)?;
        let praefix = vorher.checked_sub(entfernt).ok_or(FORMATFEHLER)?;
        let suffix = rest.iter().position(|&b| b == 0).ok_or(FORMATFEHLER)?;
        vorher = praefix.checked_add(suffix).ok_or(FORMATFEHLER)?;
        gesamt = gesamt.checked_add(vorher).ok_or(FORMATFEHLER)?;
        if vorher > MAX_PFAD_BYTES || gesamt > budget {
            return Err("Git-Index v4: expandierte Pfade ueberschreiten die Groessengrenze");
        }
        daten = &rest[suffix + 1..];
    }
    Ok(())
}

fn v4_entfernte_bytes(mut daten: &[u8]) -> Option<(usize, &[u8])> {
    let (erstes, rest) = daten.split_first()?;
    daten = rest;
    let mut byte = *erstes;
    let mut wert = usize::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        let (naechstes, rest) = daten.split_first()?;
        byte = *naechstes;
        daten = rest;
        wert = wert
            .checked_add(1)?
            .checked_mul(128)?
            .checked_add(usize::from(byte & 0x7f))?;
    }
    Some((wert, daten))
}

fn laufwerksbuchstabe(pfad: &Path) -> Option<u8> {
    let Component::Prefix(prefix) = pfad.components().next()? else {
        return None;
    };
    match prefix.kind() {
        Prefix::Disk(buchstabe) | Prefix::VerbatimDisk(buchstabe) => {
            Some(buchstabe.to_ascii_uppercase())
        }
        _ => None,
    }
}

fn lokales_volume(pfad: &Path) -> io::Result<(&Path, u64)> {
    if !pfad.is_absolute() || laufwerksbuchstabe(pfad).is_none() {
        return Err(io::Error::other(
            "Wissenswurzel braucht einen Laufwerksbuchstaben",
        ));
    }
    let volume = pfad
        .ancestors()
        .last()
        .ok_or_else(|| io::Error::other("Laufwerk fehlt"))?;
    let name = volume
        .to_str()
        .ok_or_else(|| io::Error::other("Laufwerk fehlt"))?;
    if winsafe::GetDriveType(Some(name)) != winsafe::co::DRIVE::FIXED {
        return Err(io::Error::other(
            "Wissenswurzel braucht ein festes lokales Laufwerk",
        ));
    }
    let mut dateisystem = String::new();
    let mut serie = 0;
    winsafe::GetVolumeInformation(
        Some(name),
        None,
        Some(&mut serie),
        None,
        None,
        Some(&mut dateisystem),
    )
    .map_err(|e| io::Error::from_raw_os_error(e.raw() as i32))?;
    if dateisystem != "NTFS" {
        return Err(io::Error::other("Wissenswurzel braucht ein NTFS-Laufwerk"));
    }
    Ok((volume, u64::from(serie)))
}

fn relativ_optionen() -> RelativOptionen {
    let mut optionen = RelativOptionen::new();
    optionen
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    optionen
}

fn listen_ordner(eltern: &Directory, teil: &OsStr) -> io::Result<Directory> {
    // tarseer-nt 0.0.1 oeffnet ein einzelnes Kind relativ zum Eltern-Handle
    // mit FILE_OPEN_REPARSE_POINT. Das Flag verhindert das Folgen, bevor
    // wir das Reparse-Attribut des geoeffneten Objekts abfragen.
    let ordner = eltern.open_dir(&teil.encode_wide().collect::<Vec<_>>())?;
    if ordner.metadata()?.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("Reparse Point im Wissenspfad"));
    }
    Ok(ordner)
}

fn dateipfad_teile(pfad: &Path) -> io::Result<Vec<&OsStr>> {
    let teile: Vec<_> = pfad
        .components()
        .map(|teil| match teil {
            Component::Normal(name) => Ok(name),
            _ => Err(io::Error::other("ungueltiger relativer Wissenspfad")),
        })
        .collect::<io::Result<_>>()?;
    if teile.is_empty() {
        return Err(io::Error::other("leerer relativer Wissenspfad"));
    }
    Ok(teile)
}

pub(super) fn git_teil_zulaessig(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.eq_ignore_ascii_case(".git")
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

fn typ_pruefen(datei: &File, ordner: bool) -> io::Result<()> {
    typ_pruefen_mit_link(datei, ordner, true)
}

fn typ_pruefen_mit_link(datei: &File, ordner: bool, einzelner_hardlink: bool) -> io::Result<()> {
    let info = winx::winapi_util::file::information(datei)?;
    let meta = datei.metadata()?;
    if info.file_attributes() & u64::from(FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (ordner && !meta.is_dir())
        || (!ordner && (!meta.is_file() || (einzelner_hardlink && info.number_of_links() != 1)))
    {
        return Err(io::Error::other(
            "Ungueltiger Dateityp oder mehrfach verlinkte Wissensdatei",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offene_wurzel_kann_nicht_ersetzt_werden() {
        let t = tempfile::tempdir().unwrap();
        let pfad = t.path().join("quelle");
        let umbenannt = t.path().join("aussen");
        std::fs::create_dir_all(pfad.join("public")).unwrap();
        std::fs::write(pfad.join("public/ertestet.md"), b"Quelle").unwrap();
        let basis = Wurzel::oeffnen(&pfad).unwrap();

        let rename = std::thread::spawn(move || {
            let wurzel = std::fs::rename(&pfad, umbenannt);
            let scope = std::fs::rename(pfad.join("public"), pfad.join("neuer-name"));
            (wurzel, scope)
        });
        let (wurzel, scope) = rename.join().unwrap();
        assert!(wurzel.is_err());
        assert!(scope.is_err());
        assert_eq!(
            basis.lies(Path::new("public/ertestet.md"), 32).unwrap(),
            Some(b"Quelle".to_vec()),
        );
        let mut puffer = Buffer::default();
        let mut budget = 2;
        let eintraege = basis
            .liste(Path::new("public"), &mut budget, &mut puffer)
            .unwrap();
        assert_eq!(eintraege.len(), 1);
        assert_eq!(eintraege[0].name, "ertestet.md");
        assert_eq!(budget, 1);
    }

    #[test]
    fn auflistung_oeffnet_eine_junction_ohne_ihr_zu_folgen() {
        let t = tempfile::tempdir().unwrap();
        let pfad = t.path().join("quelle");
        let scope = pfad.join("public");
        let aussen = t.path().join("aussen");
        std::fs::create_dir_all(&pfad).unwrap();
        std::fs::create_dir_all(&aussen).unwrap();
        std::fs::write(aussen.join("fremd.md"), "synthetische Fremddatei").unwrap();

        let status = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$ErrorActionPreference = 'Stop'; New-Item -ItemType Junction -Path $env:KALNOR_TEST_LINK -Target $env:KALNOR_TEST_AUSSEN | Out-Null",
            ])
            .env("KALNOR_TEST_LINK", scope)
            .env("KALNOR_TEST_AUSSEN", &aussen)
            .status()
            .unwrap();
        assert!(status.success());
        let basis = Wurzel::oeffnen(&pfad).unwrap();

        assert!(listen_ordner(&basis.leseordner, OsStr::new("public")).is_err());
        assert!(basis.lies(Path::new("public/fremd.md"), 50).is_err());
        assert_eq!(
            std::fs::read_to_string(aussen.join("fremd.md")).unwrap(),
            "synthetische Fremddatei",
        );
    }

    #[test]
    fn pfad_und_indexgrenzen() {
        assert!(lokales_volume(Path::new(r"\\localhost\c$\wissen")).is_err());
        assert!(lokales_volume(Path::new(r"C:wissen")).is_err());
        assert!(lokales_volume(Path::new("wissen")).is_err());
        for version in [2_u32, 3, 4, 5] {
            let mut bytes = b"DIRC".to_vec();
            bytes.extend_from_slice(&version.to_be_bytes());
            bytes.extend_from_slice(&[0; 24]);
            assert_eq!(parse_index(&bytes).is_ok(), version < 5);
        }
        let mut bytes = b"DIRC".to_vec();
        bytes.extend_from_slice(&2_u32.to_be_bytes());
        bytes.extend_from_slice(&50_001_u32.to_be_bytes());
        bytes.extend_from_slice(&[0; 20]);
        assert!(parse_index(&bytes).is_err());
    }

    #[test]
    fn lesezugriff_bei_konkurrierendem_schreiber_scheitert() {
        let t = tempfile::tempdir().unwrap();
        let pfad = t.path().join("quelle");
        let datei = pfad.join("public/notiz.md");
        std::fs::create_dir_all(pfad.join("public")).unwrap();
        std::fs::write(&datei, b"Urspruenglicher Testinhalt").unwrap();
        let schreiber = OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ)
            .open(&datei)
            .unwrap();
        let basis = Wurzel::oeffnen(&pfad).unwrap();
        assert!(basis.lies(Path::new("public/notiz.md"), 64).is_err());
        drop(schreiber);
        assert_eq!(
            basis.lies(Path::new("public/notiz.md"), 64).unwrap(),
            Some(b"Urspruenglicher Testinhalt".to_vec()),
        );
    }

    #[test]
    fn v4_prueft_expandierte_pfade_vor_dem_decoder() {
        let mut daten = Vec::new();
        for suffix in [b"ordner/a".as_slice(), b"b", b"c"] {
            daten.extend_from_slice(&[0; 62]);
            daten.push(u8::from(suffix.len() == 1));
            daten.extend_from_slice(suffix);
            daten.push(0);
        }
        assert_eq!(pruefe_v4_pfadgroessen(&daten, 3, 20, 24), Ok(()));
        assert!(pruefe_v4_pfadgroessen(&daten, 3, 20, 23).is_err());
        assert!(pruefe_v4_pfadgroessen(&daten[..daten.len() - 1], 3, 20, 24).is_err());
        assert_eq!(
            v4_entfernte_bytes(&[0x80, 0x00, 42]),
            Some((128, &[42][..]))
        );
        assert!(v4_entfernte_bytes(&[0xff; 20]).is_none());
    }
}
