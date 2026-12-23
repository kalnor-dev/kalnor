//! Rueckgaengig fuer Uebernehmen und Verwerfen.
//!
//! - **Verwerfen** hebt die obere Schicht auf: `oben` wird nach `verworfen/oben`
//!   verschoben (ein Umbenennen im selben Dateisystem, Whiteouts und xattrs
//!   bleiben erhalten) und `oben` neu angelegt. Rueckgaengig schiebt sie zurueck,
//!   solange die neue `oben` leer ist. Erst das naechste Verwerfen loescht die
//!   aufbewahrte Schicht endgueltig.
//! - **Uebernehmen** sichert vor dem ersten Schreiben den Vorzustand der
//!   betroffenen Dateien nach `rueckgaengig/vorher/` und merkt sich nach dem
//!   Schreiben deren Pruefsummen im `journal.json`. Rueckgaengig setzt die
//!   Dateien nur dann zurueck, wenn sie noch genau die uebernommene Fassung
//!   tragen; sonst Fehler [`ArbeitskopieFehler::RueckgaengigKonflikte`] ohne
//!   jede Aenderung. Die uebernommene Fassung kommt dabei zurueck in `oben`.
//!   Nur reine Dateiaenderungen sind rueckgaengig machbar (keine Ordner).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, Timespec, Timestamps, fstat, futimens, mknodat, unlinkat,
};
use serde::{Deserialize, Serialize};

use crate::aenderungen::{AenderungsRoh, Art, Eintrag, Typ, ermittle};
use crate::arbeitskopie::Arbeitskopie;
use crate::fd::{
    Knoten, hash_datei, io_fehler, klassifiziere, kopiere_mit_hash, lies_begrenzt, lstat,
    oeffne_eltern, oeffne_kette, oeffne_ordner, oeffne_regulaer_einzeln, oeffne_wurzel,
    sha256_bytes, weich,
};
use crate::fehler::{ArbeitskopieFehler, io};
use crate::meta::{DateiStempel, jetzt_nanos};
use crate::uebernehmen::{Schreibziel, komponenten, lege_eltern_an, schreibe_quelle};

/// Ordner mit dem Vorzustand der zuletzt uebernommenen Dateien.
const RUECK_ORDNER: &str = "rueckgaengig";
/// Ordner mit der zuletzt verworfenen oberen Schicht.
const VERWORFEN_ORDNER: &str = "verworfen";
/// Mehr gesicherte Dateien als das macht die Uebernahme nicht rueckgaengig machbar.
pub const MAX_RUECK_DATEIEN: usize = 2000;
/// Mehr gesicherte Bytes als das macht die Uebernahme nicht rueckgaengig machbar (64 MiB).
pub const MAX_RUECK_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum JArt {
    Neu,
    Geaendert,
    Geloescht,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Vorher {
    /// Nummer der Sicherungsdatei unter `vorher/`.
    nr: usize,
    sha256: String,
    groesse: u64,
    modus: u32,
    mtime_s: i64,
    mtime_ns: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Nachher {
    sha256: String,
    groesse: u64,
    modus: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JEintrag {
    pfad: String,
    art: JArt,
    vorher: Option<Vorher>,
    nachher: Option<Nachher>,
    /// Ordner, die es vor der Uebernahme nicht gab (Elternkette, von oben nach unten).
    neue_ordner: Vec<String>,
    /// SHA-256 von `oben/<pfad>`, wenn `oben` bei einer Teiluebernahme (Hunk-Apply oder
    /// verbleibender opaker Ordner) unveraendert erhalten blieb.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oben_behalten_sha256: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    version: u32,
    basis: String,
    eintraege: Vec<JEintrag>,
    /// True, wenn nach dieser Uebernahme noch weitere Aenderungen in `oben` verblieben sind.
    #[serde(default)]
    teilweise: bool,
    /// Hash ueber den Stand von `oben` unmittelbar nach der Teiluebernahme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oben_stand: Option<String>,
}

/// Ergebnis der Sicherung vor einer Uebernahme.
pub(crate) enum Sicherung {
    /// Vorzustand gesichert; die Eintraege tragen noch keine Nachher-Daten.
    Moeglich(Vec<JEintragRoh>),
    /// Nicht rueckgaengig machbar, mit Grund.
    Unmoeglich(String),
}

/// Eintrag der Sicherung bis zum Schreiben der Nachher-Daten.
pub(crate) struct JEintragRoh(JEintrag);

impl JEintragRoh {
    pub(crate) fn pfad(&self) -> &str {
        &self.0.pfad
    }

    pub(crate) fn vorher_sha256(&self) -> Option<&str> {
        self.0.vorher.as_ref().map(|v| v.sha256.as_str())
    }
}

/// Deterministischer Hash ueber den Zustand von `oben` (Dateidentitaeten und offene Loeschungen),
/// unabhaengig von Konflikt-Flags unbeteiligter Dateien in `basis`.
pub(crate) fn oben_stand_hash(roh: &AenderungsRoh) -> Result<String, ArbeitskopieFehler> {
    let geloescht: Vec<&str> = roh
        .eintraege
        .iter()
        .filter(|e| !e.ignoriert && !e.gesperrt && e.art == Art::Geloescht)
        .map(|e| e.pfad.as_str())
        .collect();
    let text = serde_json::to_string(&(&roh.identitaeten, &geloescht))?;
    Ok(sha256_bytes(text.as_bytes()))
}

/// Bericht einer Rueckgaengig-Aktion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RueckgaengigBericht {
    /// Entfernte neue Dateien (bzw. zurueckgeholte bei verworfenen Schichten: 0).
    #[serde(rename = "new")]
    pub neu: usize,
    /// Auf den Vorzustand zurueckgesetzte Dateien.
    #[serde(rename = "changed")]
    pub geaendert: usize,
    /// Wiederhergestellte geloeschte Dateien.
    #[serde(rename = "deleted")]
    pub geloescht: usize,
    /// Betroffene Dateien insgesamt (bei verworfenen Schichten: Zahl der Eintraege).
    pub files: usize,
}

fn journal_pfad(wurzel: &Path) -> std::path::PathBuf {
    wurzel.join(RUECK_ORDNER).join("journal.json")
}

/// Loescht einen von uns angelegten Ordner samt Inhalt (Rechte werden gesetzt, damit
/// auch overlayfs-Ordner mit Modus 000 weichen).
fn loesche_ordner(pfad: &Path) -> Result<(), ArbeitskopieFehler> {
    if !pfad.exists() {
        return Ok(());
    }
    let _ = fs::set_permissions(pfad, fs::Permissions::from_mode(0o700));
    {
        let fd = oeffne_wurzel(pfad, true)?;
        crate::fd::leere_ordner(fd.as_fd())?;
    }
    fs::remove_dir(pfad).map_err(io)
}

/// Verwirft die Aufbewahrung der letzten Uebernahme (wird von einer neuen ersetzt).
pub(crate) fn rueck_ordner_loeschen(wurzel: &Path) -> Result<(), ArbeitskopieFehler> {
    loesche_ordner(&wurzel.join(RUECK_ORDNER))
}

/// Fehlende Ordner der Elternkette eines Ziels in der Basis (von oben nach unten).
fn fehlende_eltern(
    basis: BorrowedFd<'_>,
    komp: &[OsString],
) -> Result<Vec<String>, ArbeitskopieFehler> {
    let vorn = &komp[..komp.len().saturating_sub(1)];
    let mut aktuell: Option<std::os::fd::OwnedFd> = None;
    for (index, name) in vorn.iter().enumerate() {
        let fd = aktuell.as_ref().map_or(basis, AsFd::as_fd);
        match lstat(fd, name).map_err(io_fehler)? {
            Some(st) if klassifiziere(&st) == Knoten::Ordner => {
                aktuell = Some(oeffne_ordner(fd, name).map_err(io_fehler)?);
            }
            Some(_) => return Ok(Vec::new()),
            None => {
                return Ok((index..vorn.len())
                    .map(|i| {
                        komp[..=i]
                            .iter()
                            .map(|t| t.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .collect());
            }
        }
    }
    Ok(Vec::new())
}

/// Sichert den Vorzustand aller anzuwendenden Eintraege (vor der ersten Aenderung).
/// Ersetzt die Aufbewahrung der vorigen Uebernahme.
pub(crate) fn sichern(
    wurzel: &Path,
    basis: BorrowedFd<'_>,
    anzuwenden: &[&Eintrag],
) -> Result<Sicherung, ArbeitskopieFehler> {
    rueck_ordner_loeschen(wurzel)?;
    if anzuwenden.is_empty() {
        return Ok(Sicherung::Unmoeglich("nichts übernommen".to_owned()));
    }
    if anzuwenden.len() > MAX_RUECK_DATEIEN {
        return Ok(Sicherung::Unmoeglich(format!(
            "mehr als {MAX_RUECK_DATEIEN} Dateien"
        )));
    }
    if let Some(eintrag) = anzuwenden
        .iter()
        .find(|e| e.typ != Typ::Datei || e.dateien.is_some())
    {
        return Ok(Sicherung::Unmoeglich(format!(
            "{} ist ein Ordner (Ordner werden nicht gesichert)",
            eintrag.pfad
        )));
    }
    let ordner = wurzel.join(RUECK_ORDNER);
    let vorher_ordner = ordner.join("vorher");
    let ergebnis = (|| -> Result<Sicherung, ArbeitskopieFehler> {
        fs::create_dir(&ordner).map_err(io)?;
        fs::set_permissions(&ordner, fs::Permissions::from_mode(0o700)).map_err(io)?;
        fs::create_dir(&vorher_ordner).map_err(io)?;
        let mut summe = 0_u64;
        let mut liste = Vec::new();
        for (nr, eintrag) in anzuwenden.iter().enumerate() {
            let komp = komponenten(&eintrag.pfad)?;
            let mut vorher = None;
            let mut neue_ordner = Vec::new();
            if eintrag.art == Art::Neu {
                neue_ordner = fehlende_eltern(basis, &komp)?;
            } else {
                let fd = oeffne_kette(basis, &komp, OFlags::RDONLY | OFlags::NONBLOCK)
                    .map_err(io_fehler)?;
                let st = fstat(&fd).map_err(io_fehler)?;
                if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                    return Ok(Sicherung::Unmoeglich(format!(
                        "{} ist im echten Ordner keine reguläre Datei",
                        eintrag.pfad
                    )));
                }
                summe += st.st_size as u64;
                if summe > MAX_RUECK_BYTES {
                    return Ok(Sicherung::Unmoeglich(
                        "mehr als 64 MiB zu sichern".to_owned(),
                    ));
                }
                let mut quelle = File::from(fd);
                let mut ziel = File::options()
                    .write(true)
                    .create_new(true)
                    .open(vorher_ordner.join(nr.to_string()))
                    .map_err(io)?;
                let (groesse, sha256) = kopiere_mit_hash(&mut quelle, &mut ziel).map_err(io)?;
                ziel.sync_all().map_err(io)?;
                vorher = Some(Vorher {
                    nr,
                    sha256,
                    groesse,
                    modus: st.st_mode & 0o777,
                    mtime_s: st.st_mtime as i64,
                    mtime_ns: st.st_mtime_nsec as i64,
                });
            }
            liste.push(JEintragRoh(JEintrag {
                pfad: eintrag.pfad.clone(),
                art: match eintrag.art {
                    Art::Neu => JArt::Neu,
                    Art::Geaendert => JArt::Geaendert,
                    Art::Geloescht => JArt::Geloescht,
                },
                vorher,
                nachher: None,
                neue_ordner,
                oben_behalten_sha256: None,
            }));
        }
        Ok(Sicherung::Moeglich(liste))
    })();
    match ergebnis {
        Ok(Sicherung::Moeglich(liste)) => Ok(Sicherung::Moeglich(liste)),
        Ok(unmoeglich) => {
            let _ = loesche_ordner(&ordner);
            Ok(unmoeglich)
        }
        Err(fehler) => {
            let _ = loesche_ordner(&ordner);
            Ok(Sicherung::Unmoeglich(format!(
                "Vorzustand nicht sicherbar: {fehler}"
            )))
        }
    }
}

/// Schreibt das Journal nach erfolgreicher Uebernahme. Fehler hier machen die
/// Uebernahme nicht rueckgaengig, aber nicht ungueltig: die Aufbewahrung wird entfernt.
#[allow(clippy::too_many_arguments)]
pub(crate) fn journal_schreiben(
    wurzel: &Path,
    basis: &Path,
    liste: Vec<JEintragRoh>,
    stempel: &BTreeMap<String, DateiStempel>,
    modi: &BTreeMap<String, u32>,
    teilweise: bool,
    oben_stand: Option<String>,
    oben_behalten: &BTreeMap<String, String>,
) -> bool {
    let eintraege: Vec<JEintrag> = liste
        .into_iter()
        .map(|JEintragRoh(mut e)| {
            if e.art != JArt::Geloescht {
                e.nachher = stempel.get(&e.pfad).map(|s| Nachher {
                    sha256: s.sha256.clone(),
                    groesse: s.groesse,
                    modus: modi.get(&e.pfad).copied().unwrap_or(0o644),
                });
            }
            e.oben_behalten_sha256 = oben_behalten.get(&e.pfad).cloned();
            e
        })
        .collect();
    if eintraege
        .iter()
        .any(|e| e.art != JArt::Geloescht && e.nachher.is_none())
    {
        let _ = rueck_ordner_loeschen(wurzel);
        return false;
    }
    let journal = Journal {
        version: 1,
        basis: basis.to_string_lossy().into_owned(),
        eintraege,
        teilweise,
        oben_stand,
    };
    let ziel = journal_pfad(wurzel);
    let tmp = ziel.with_extension("tmp");
    let ok = (|| -> Result<(), ArbeitskopieFehler> {
        let text = serde_json::to_string(&journal)?;
        let mut datei = File::create(&tmp).map_err(io)?;
        datei.write_all(text.as_bytes()).map_err(io)?;
        datei.sync_all().map_err(io)?;
        fs::rename(&tmp, &ziel).map_err(io)
    })();
    if ok.is_err() {
        let _ = rueck_ordner_loeschen(wurzel);
        return false;
    }
    true
}

/// Ob eine Rueckgaengig-Aufbewahrung der Uebernahme vorliegt.
pub(crate) fn uebernahme_aufbewahrt(wurzel: &Path) -> bool {
    journal_pfad(wurzel).is_file()
}

fn konflikt_pruefen(
    basis: BorrowedFd<'_>,
    oben: BorrowedFd<'_>,
    journal: &Journal,
) -> Result<(), ArbeitskopieFehler> {
    let mut konflikte = Vec::new();
    for e in &journal.eintraege {
        let komp = komponenten(&e.pfad)?;
        if let Some(erwartet_oben) = &e.oben_behalten_sha256 {
            let oben_ok = match oeffne_kette(oben, &komp, OFlags::RDONLY | OFlags::NONBLOCK) {
                Ok(fd) => {
                    let st = fstat(&fd).map_err(io_fehler)?;
                    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                        false
                    } else {
                        let mut datei = File::from(fd);
                        matches!(hash_datei(&mut datei), Ok((_, h)) if h == *erwartet_oben)
                    }
                }
                Err(_) => false,
            };
            if !oben_ok {
                konflikte.push(e.pfad.clone());
                continue;
            }
        } else {
            // `oben` darf an dem Pfad nichts haben (sonst entstand dort Neues).
            let in_oben = match oeffne_eltern(oben, &komp) {
                Ok(eltern) => komp
                    .last()
                    .map(|n| lstat(eltern.as_fd(), n).map_err(io_fehler))
                    .transpose()?
                    .flatten()
                    .is_some(),
                Err(f) if weich(f) => false,
                Err(f) => return Err(io_fehler(f)),
            };
            if in_oben {
                konflikte.push(e.pfad.clone());
                continue;
            }
        }
        let ok = match (
            &e.nachher,
            oeffne_kette(basis, &komp, OFlags::RDONLY | OFlags::NONBLOCK),
        ) {
            (Some(n), Ok(fd)) => {
                let st = fstat(&fd).map_err(io_fehler)?;
                if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
                    || st.st_size as u64 != n.groesse
                {
                    false
                } else {
                    let mut datei = File::from(fd);
                    matches!(hash_datei(&mut datei), Ok((_, h)) if h == n.sha256)
                }
            }
            (Some(_), Err(_)) => false,
            // Geloescht: der Pfad muss weiterhin fehlen.
            (None, Ok(_)) => false,
            (None, Err(f)) if weich(f) => true,
            (None, Err(f)) => return Err(io_fehler(f)),
        };
        if !ok {
            konflikte.push(e.pfad.clone());
        }
    }
    if konflikte.is_empty() {
        Ok(())
    } else {
        Err(ArbeitskopieFehler::RueckgaengigKonflikte(konflikte))
    }
}

/// Entfernt in `oben` angelegte Pfade wieder (Rollback von Phase A).
fn oben_zurueckrollen(oben: BorrowedFd<'_>, angelegt: &[(Vec<OsString>, bool)]) {
    for (komp, _) in angelegt.iter().rev() {
        if let (Ok(eltern), Some(name)) = (oeffne_eltern(oben, komp), komp.last()) {
            let _ = unlinkat(eltern.as_fd(), name, AtFlags::empty());
        }
    }
}

/// Gepruefte Bytes bleiben bis zum Schreiben im Speicher (zusammen max. 64 MiB).
/// Ein spaeterer Austausch der Sicherungsdatei beeinflusst das Undo so nicht.
struct Wiederherstellung<'a> {
    vorher: &'a Vorher,
    inhalt: Vec<u8>,
}

/// Prueft vor der ersten Mutation saemtliche Vorzustaende. Auch die Sicherung
/// der letzten Datei muss lesbar, regulaer und mit dem Journal konsistent sein.
fn vorzustand_laden<'a>(
    wurzel: &Path,
    journal: &'a Journal,
) -> Result<Vec<Option<Wiederherstellung<'a>>>, ArbeitskopieFehler> {
    if journal.eintraege.len() > MAX_RUECK_DATEIEN {
        return Err(ArbeitskopieFehler::KeinRueckgaengig(
            "zu viele Sicherungen".to_owned(),
        ));
    }
    let start = oeffne_wurzel(wurzel, true)?;
    let ordner = oeffne_ordner(start.as_fd(), OsStr::new(RUECK_ORDNER)).map_err(io_fehler)?;
    let vorher = oeffne_ordner(ordner.as_fd(), OsStr::new("vorher")).map_err(io_fehler)?;
    let mut rest = MAX_RUECK_BYTES;
    let mut daten = Vec::with_capacity(journal.eintraege.len());
    for (nr, e) in journal.eintraege.iter().enumerate() {
        let defekt = || {
            ArbeitskopieFehler::KeinRueckgaengig(format!(
                "Sicherung von {} ist beschädigt; sie bleibt aufbewahrt",
                e.pfad
            ))
        };
        if e.vorher.is_none() != (e.art == JArt::Neu) {
            return Err(defekt());
        }
        let Some(v) = &e.vorher else {
            daten.push(None);
            continue;
        };
        if v.nr != nr || v.groesse > rest {
            return Err(defekt());
        }
        let (datei, st) = oeffne_regulaer_einzeln(vorher.as_fd(), OsStr::new(&nr.to_string()))
            .map_err(io_fehler)?
            .ok_or_else(defekt)?;
        if st.st_size as u64 != v.groesse {
            return Err(defekt());
        }
        let (inhalt, zu_gross) = lies_begrenzt(datei, v.groesse).map_err(io)?;
        if zu_gross || inhalt.len() as u64 != v.groesse || sha256_bytes(&inhalt) != v.sha256 {
            return Err(defekt());
        }
        rest -= v.groesse;
        daten.push(Some(Wiederherstellung { vorher: v, inhalt }));
    }
    Ok(daten)
}

fn phase_a_nach_oben(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    journal: &Journal,
) -> Result<(), ArbeitskopieFehler> {
    let mut angelegt: Vec<(Vec<OsString>, bool)> = Vec::new();
    let phase_a = (|| -> Result<(), ArbeitskopieFehler> {
        for e in &journal.eintraege {
            if e.oben_behalten_sha256.is_some() {
                continue;
            }
            let komp = komponenten(&e.pfad)?;
            match (&e.nachher, e.art) {
                (Some(n), _) => {
                    let fd = oeffne_kette(basis, &komp, OFlags::RDONLY | OFlags::NONBLOCK)
                        .map_err(io_fehler)?;
                    let mut quelle = File::from(fd);
                    schreibe_quelle(
                        &mut quelle,
                        n.modus,
                        oben,
                        &komp,
                        &e.pfad,
                        Schreibziel::Rueckgaengig { sha256: &n.sha256 },
                    )?;
                    angelegt.push((komp, false));
                }
                (None, _) => {
                    let eltern = lege_eltern_an(oben, &komp, &e.pfad)?;
                    let Some(name) = komp.last() else { continue };
                    mknodat(
                        eltern.as_fd(),
                        name,
                        FileType::CharacterDevice,
                        Mode::from_raw_mode(0o600),
                        0,
                    )
                    .map_err(io_fehler)?;
                    angelegt.push((komp, true));
                }
            }
        }
        Ok(())
    })();
    if let Err(fehler) = phase_a {
        oben_zurueckrollen(oben, &angelegt);
        return Err(match fehler {
            ArbeitskopieFehler::RueckgaengigKonflikte(p) => {
                ArbeitskopieFehler::RueckgaengigKonflikte(p)
            }
            andere => ArbeitskopieFehler::KeinRueckgaengig(format!(
                "die Änderungen lassen sich nicht in die Arbeitskopie zurücklegen: {andere}"
            )),
        });
    }
    Ok(())
}

fn phase_b_basis_wiederherstellen(
    basis: BorrowedFd<'_>,
    journal: &Journal,
    vorzustaende: Vec<Option<Wiederherstellung>>,
) -> Result<RueckgaengigBericht, ArbeitskopieFehler> {
    let mut bericht = RueckgaengigBericht::default();
    for (e, vorzustand) in journal.eintraege.iter().zip(vorzustaende) {
        let komp = komponenten(&e.pfad)?;
        match vorzustand {
            None => {
                if let (Ok(eltern), Some(name)) = (oeffne_eltern(basis, &komp), komp.last()) {
                    unlinkat(eltern.as_fd(), name, AtFlags::empty()).map_err(io_fehler)?;
                }
                for pfad in e.neue_ordner.iter().rev() {
                    let teile = komponenten(pfad)?;
                    if let (Ok(eltern), Some(name)) = (oeffne_eltern(basis, &teile), teile.last()) {
                        let _ = unlinkat(eltern.as_fd(), name, AtFlags::REMOVEDIR);
                    }
                }
                bericht.neu += 1;
            }
            Some(Wiederherstellung { vorher: v, inhalt }) => {
                schreibe_quelle(
                    &mut inhalt.as_slice(),
                    v.modus,
                    basis,
                    &komp,
                    &e.pfad,
                    Schreibziel::Rueckgaengig { sha256: &v.sha256 },
                )?;
                let fd = oeffne_kette(basis, &komp, OFlags::RDONLY | OFlags::NONBLOCK)
                    .map_err(io_fehler)?;
                let zeit = Timespec {
                    tv_sec: v.mtime_s as _,
                    tv_nsec: v.mtime_ns as _,
                };
                let _ = futimens(
                    &fd,
                    &Timestamps {
                        last_access: zeit,
                        last_modification: zeit,
                    },
                );
                if e.art == JArt::Geaendert {
                    bericht.geaendert += 1;
                } else {
                    bericht.geloescht += 1;
                }
            }
        }
    }
    bericht.files = journal.eintraege.len();
    Ok(bericht)
}

fn rueckgaengig_stempel_pflegen(
    ak: &mut Arbeitskopie,
    journal: &Journal,
) -> Result<(), ArbeitskopieFehler> {
    if journal.teilweise {
        let mut stempel: BTreeMap<String, DateiStempel> = BTreeMap::new();
        let mut entfernt: Vec<String> = Vec::new();
        for e in &journal.eintraege {
            match &e.vorher {
                Some(v) => {
                    stempel.insert(
                        e.pfad.clone(),
                        DateiStempel {
                            groesse: v.groesse,
                            sha256: v.sha256.clone(),
                        },
                    );
                }
                None => entfernt.push(e.pfad.clone()),
            }
        }
        ak.teil_rueckgaengig_vermerken(stempel, &entfernt)
    } else {
        let pfade: Vec<String> = journal.eintraege.iter().map(|e| e.pfad.clone()).collect();
        ak.rueckgaengig_vermerken(jetzt_nanos(), &pfade)
    }
}

pub(crate) fn uebernahme_rueckgaengig(
    ak: &mut Arbeitskopie,
) -> Result<RueckgaengigBericht, ArbeitskopieFehler> {
    let _wache = ak.sperren()?;
    let wurzel = ak.wurzel().to_path_buf();
    let text = fs::read_to_string(journal_pfad(&wurzel)).map_err(|_| {
        ArbeitskopieFehler::KeinRueckgaengig("die Übernahme ist nicht gesichert".to_owned())
    })?;
    let journal: Journal = serde_json::from_str(&text)?;
    if journal.version != 1 || Path::new(&journal.basis) != ak.basis() {
        return Err(ArbeitskopieFehler::KeinRueckgaengig(
            "Aufbewahrung gehört nicht zu diesem Arbeitsordner".to_owned(),
        ));
    }
    let oben = oeffne_wurzel(ak.oben(), true)?;
    let basis = oeffne_wurzel(ak.basis(), false)?;
    // Zuerst pruefen, ob die betroffenen Dateien in `basis` (und ggf. `oben`) unveraendert sind.
    konflikt_pruefen(basis.as_fd(), oben.as_fd(), &journal)?;
    // Keine neuen Aenderungen in der Arbeitskopie seit der Uebernahme.
    let roh = ermittle(oben.as_fd(), basis.as_fd(), ak.basis(), ak.meta())?;
    if journal.teilweise {
        if let Some(erwartet) = &journal.oben_stand
            && oben_stand_hash(&roh)? != *erwartet
        {
            return Err(ArbeitskopieFehler::KeinRueckgaengig(
                "in der Arbeitskopie liegen inzwischen neue Änderungen".to_owned(),
            ));
        }
    } else if roh.eintraege.iter().any(|e| !e.ignoriert && !e.gesperrt) {
        return Err(ArbeitskopieFehler::KeinRueckgaengig(
            "in der Arbeitskopie liegen inzwischen neue Änderungen".to_owned(),
        ));
    }

    let vorzustaende = vorzustand_laden(&wurzel, &journal)?;
    // Phase A: die uebernommene Fassung zurueck nach `oben` (aus dem echten Ordner,
    // dessen Pruefsumme eben bestaetigt wurde). Eintraege, deren `oben`-Datei bei
    // einer Teiluebernahme bewusst erhalten blieb, bleiben unangetastet.
    phase_a_nach_oben(oben.as_fd(), basis.as_fd(), &journal)?;
    // Phase B: den Vorzustand im echten Ordner wiederherstellen.
    let bericht = phase_b_basis_wiederherstellen(basis.as_fd(), &journal, vorzustaende)?;
    rueckgaengig_stempel_pflegen(ak, &journal)?;
    let _ = rueck_ordner_loeschen(&wurzel);
    Ok(bericht)
}

fn papier(wurzel: &Path) -> std::path::PathBuf {
    wurzel.join(VERWORFEN_ORDNER)
}

/// Verwirft die obere Schicht rueckholbar: schiebt `oben` nach `verworfen/oben` und
/// legt `oben` neu an. Die vorige Aufbewahrung wird dabei endgueltig geloescht.
pub(crate) fn oben_beiseite(ak: &Arbeitskopie, anzahl: usize) -> Result<(), ArbeitskopieFehler> {
    let ordner = papier(ak.wurzel());
    loesche_ordner(&ordner)?;
    fs::create_dir(&ordner).map_err(io)?;
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o700)).map_err(io)?;
    let ziel = ordner.join("oben");
    if let Err(fehler) = fs::rename(ak.oben(), &ziel) {
        let _ = fs::remove_dir(&ordner);
        return Err(io(fehler));
    }
    let neu = fs::create_dir(ak.oben())
        .and_then(|()| fs::set_permissions(ak.oben(), fs::Permissions::from_mode(0o700)));
    if let Err(fehler) = neu {
        // Zurueck, damit nichts verloren geht.
        let _ = fs::remove_dir(ak.oben());
        let _ = fs::rename(&ziel, ak.oben());
        let _ = fs::remove_dir(&ordner);
        return Err(io(fehler));
    }
    fs::write(ordner.join("info.json"), format!("{{\"files\":{anzahl}}}")).map_err(io)?;
    Ok(())
}

pub(crate) fn verwerfen_rueckgaengig(ak: &Arbeitskopie) -> Result<usize, ArbeitskopieFehler> {
    let _wache = ak.sperren()?;
    let ordner = papier(ak.wurzel());
    let aufbewahrt = ordner.join("oben");
    if !aufbewahrt.is_dir() {
        return Err(ArbeitskopieFehler::KeinRueckgaengig(
            "es ist nichts Verworfenes aufbewahrt".to_owned(),
        ));
    }
    let leer = fs::read_dir(ak.oben()).map_err(io)?.next().is_none();
    if !leer {
        return Err(ArbeitskopieFehler::KeinRueckgaengig(
            "in der Arbeitskopie liegen inzwischen neue Änderungen; die verworfenen bleiben aufbewahrt"
                .to_owned(),
        ));
    }
    let anzahl = fs::read_to_string(ordner.join("info.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|w| w.get("files").and_then(serde_json::Value::as_u64))
        .unwrap_or(0) as usize;
    fs::remove_dir(ak.oben()).map_err(io)?;
    if let Err(fehler) = fs::rename(&aufbewahrt, ak.oben()) {
        let _ = fs::create_dir(ak.oben());
        let _ = fs::set_permissions(ak.oben(), fs::Permissions::from_mode(0o700));
        return Err(io(fehler));
    }
    let _ = loesche_ordner(&ordner);
    Ok(anzahl)
}

/// Ob verworfene Aenderungen aufbewahrt sind.
pub(crate) fn verworfenes_aufbewahrt(wurzel: &Path) -> bool {
    papier(wurzel).join("oben").is_dir()
}
