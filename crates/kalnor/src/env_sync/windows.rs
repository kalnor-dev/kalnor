//! Windows NTFS custody and atomic-write helpers used by knowledge indexing.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;

use win_custody::{
    MutexAcquisition, NamedMutex, ObjectSecurityDescriptor, OwnedSid, SecurityDescriptor,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

use crate::wissen::windows::Wurzel;

pub(crate) const MAX_KONFIG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Dateischutz {
    Privat,
}

pub(crate) fn private_datei_lesen(pfad: &Path) -> io::Result<Option<String>> {
    lies_datei(pfad, Dateischutz::Privat)
}

fn lies_datei(pfad: &Path, schutz: Dateischutz) -> io::Result<Option<String>> {
    let ordner = pfad
        .parent()
        .ok_or_else(|| io::Error::other("File has no parent directory"))?;
    let name = pfad
        .file_name()
        .ok_or_else(|| io::Error::other("File has no filename"))?;
    let basis = match Wurzel::oeffnen(ordner) {
        Ok(basis) => basis,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let datei = match basis.oeffne_datei(Path::new(name)) {
        Ok(datei) => datei,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let vertraut = vertraute_konten()?;
    acl_pruefen(basis.ordner_handle(), &vertraut, false)?;
    acl_pruefen(&datei, &vertraut, matches!(schutz, Dateischutz::Privat))?;
    let mut bytes = Vec::new();
    datei.take(MAX_KONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_KONFIG_BYTES {
        return Err(io::Error::other("Konfigurationsdatei ueberschreitet 4 MiB"));
    }
    String::from_utf8(bytes).map(Some).map_err(io::Error::other)
}

pub(crate) fn sync_sperre() -> io::Result<NamedMutex> {
    let sid = win_custody::current_user_sid_string()?;
    let acl =
        SecurityDescriptor::from_sddl(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)"))?;
    let mutex = NamedMutex::create(&format!(r"Global\KalnorEnvSync-{sid}"), &acl)?;
    match mutex.acquire(std::time::Duration::from_secs(30))? {
        MutexAcquisition::Acquired | MutexAcquisition::Abandoned => Ok(mutex),
        MutexAcquisition::TimedOut => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Another sync instance is still active",
        )),
    }
}

pub(crate) fn atomar_schreiben_modus(
    pfad: &Path,
    erwartet: Option<&str>,
    daten: &[u8],
) -> io::Result<()> {
    if daten.len() as u64 > MAX_KONFIG_BYTES {
        return Err(io::Error::other("Configuration too large"));
    }
    let parent = pfad
        .parent()
        .ok_or_else(|| io::Error::other("File has no parent directory"))?;
    let name = pfad
        .file_name()
        .ok_or_else(|| io::Error::other("File has no filename"))?;
    let name = Path::new(name);
    let wurzel = Wurzel::schreibend_oeffnen(parent)?;
    let ziel = wurzel.pfad().join(name);
    let ziel = ziel
        .to_str()
        .ok_or_else(|| io::Error::other("Configuration path is not valid Unicode"))?;
    let vertraut = vertraute_konten()?;
    acl_pruefen(wurzel.ordner_handle(), &vertraut, true)
        .map_err(|err| io::Error::other(format!("Zielordner: {err}")))?;

    let id = kalnor_protocol::RunId::neu().map_err(io::Error::other)?;
    let tmp = wurzel.pfad().join(format!(".kalnor-{}.tmp", id.as_str()));
    let tmp_text = tmp
        .to_str()
        .ok_or_else(|| io::Error::other("Temporary path is not valid Unicode"))?;
    let mut datei = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&tmp)?;
    let ergebnis = (|| {
        // Prueft die tatsaechlich geerbte ACL vor dem ersten Schreiben,
        // ohne den Client-Ordner oder eine Bestandsdatei zu veraendern.
        acl_pruefen(&datei, &vertraut, true)
            .map_err(|err| io::Error::other(format!("Temporaerdatei: {err}")))?;
        datei.write_all(daten)?;
        datei.sync_all()?;
        drop(datei);

        let mut flags = winsafe::co::MOVEFILE::WRITE_THROUGH;
        if let Some(erwartet) = erwartet {
            let alt = wurzel
                .oeffne_datei(name)
                .map_err(|err| io::Error::other(format!("Zieldatei oeffnen: {err}")))?;
            acl_pruefen(&alt, &vertraut, false)
                .map_err(|err| io::Error::other(format!("Bestehende Zieldatei: {err}")))?;
            let mut bestand = Vec::new();
            alt.take(MAX_KONFIG_BYTES + 1).read_to_end(&mut bestand)?;
            if bestand != erwartet.as_bytes() {
                return Err(io::Error::other(
                    "Client configuration was modified concurrently",
                ));
            }
            flags = winsafe::co::MOVEFILE::REPLACE_EXISTING;
        }
        // Die Pfadkette bleibt durch die von Wurzel gehaltenen Handles
        // angeheftet. Fuer eine zuvor fehlende Datei erlaubt kein Flag Ersatz.
        winsafe::MoveFileEx(tmp_text, Some(ziel), flags).map_err(|e| {
            io::Error::other(format!(
                "Publish configuration: {}",
                io::Error::from_raw_os_error(e.raw() as i32)
            ))
        })
    })();
    if ergebnis.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    ergebnis
}

fn vertraute_konten() -> io::Result<[OwnedSid; 3]> {
    Ok([
        OwnedSid::from_string(&win_custody::current_user_sid_string()?)?,
        OwnedSid::from_string("S-1-5-18")?,
        OwnedSid::from_string("S-1-5-32-544")?,
    ])
}

pub(crate) fn pruefe_vertrauen(datei: &File) -> io::Result<()> {
    acl_pruefen(datei, &vertraute_konten()?, false)
}

pub(crate) fn privaten_ordner_pruefen(basis: &Wurzel) -> io::Result<()> {
    acl_pruefen(basis.ordner_handle(), &vertraute_konten()?, true)
}

pub(crate) fn vorfahren_pruefen(ordner: &Wurzel) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY};

    // Jeder Vorfahr enthaelt die naechste geoeffnete Komponente. NTFS erlaubt
    // keine neuen Reparse Points auf nichtleeren Verzeichnissen.
    let gesperrt = SCHREIBRECHTE & !(FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY);
    let [benutzer, system, administratoren] = vertraute_konten()?;
    // Windows Resource Protection kann TrustedInstaller als Laufwerksowner setzen.
    let trusted_installer =
        OwnedSid::from_string("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464")?;
    let vertraut = [benutzer, system, administratoren, trusted_installer];
    for vorfahr in ordner.vorfahren() {
        acl_rechte_pruefen(vorfahr, &vertraut, Some(gesperrt)).map_err(|e| {
            io::Error::new(e.kind(), format!("ACL of a Windows path ancestor: {e}"))
        })?;
    }
    Ok(())
}

const SCHREIBRECHTE: u32 = 0x500d_0156;

fn acl_pruefen(datei: &File, vertraut: &[OwnedSid], privat: bool) -> io::Result<()> {
    // GENERIC_ALL/WRITE, WRITE_OWNER/DAC, DELETE, WRITE_ATTRIBUTES/EA,
    // DELETE_CHILD, APPEND_DATA/ADD_SUBDIRECTORY, WRITE_DATA/ADD_FILE.
    acl_rechte_pruefen(datei, vertraut, (!privat).then_some(SCHREIBRECHTE))
}

fn acl_rechte_pruefen(
    datei: &File,
    vertraut: &[OwnedSid],
    gesperrt: Option<u32>,
) -> io::Result<()> {
    const NUR_VERERBUNG: u8 = 0x08;
    let acl = ObjectSecurityDescriptor::query_kernel_object(datei)?;
    let eigentuemer = acl.owner().map_err(io::Error::other)?;
    let dacl = acl.dacl().map_err(io::Error::other)?;
    if !vertraut.iter().any(|sid| eigentuemer.matches(sid))
        || dacl.allowed_aces().any(|ace| {
            gesperrt
                .is_none_or(|rechte| ace.flags() & NUR_VERERBUNG == 0 && ace.mask() & rechte != 0)
                && !vertraut.iter().any(|sid| ace.trustee_matches(sid))
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "ACL of client configuration cannot be used safely",
        ));
    }
    Ok(())
}
