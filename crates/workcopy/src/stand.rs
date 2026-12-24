//! Stand-Identitaet fuer Auftragsketten: Hash des gesamten Arbeitsordners
//! (`base_tree_sha256`), Hash des Kandidaten (Basis plus Aenderungsliste),
//! Entfernen ignorierter Eintraege und die Menge der gegenueber einem frueheren
//! Stand betroffenen Pfade.
//!
//! Alle Zugriffe laufen wie in [`crate::aenderungen`] ueber Verzeichnis-Deskriptoren;
//! `oben` gilt als boesartig.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use rustix::fs::{OFlags, Stat, readlinkat};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::aenderungen::{Art, MAX_BESUCHT, Typ, ermittle, git_ignorierte, im_arbeitsbaum};
use crate::arbeitskopie::{Arbeitskopie, SperrWache};
use crate::fd::{
    Grenzen, Knoten, MAX_DATEIGROESSE, hash_datei, io_fehler, klassifiziere, lies_namen,
    loesche_eintrag, lstat, name_text, oeffne_eltern, oeffne_kette, oeffne_regulaer, oeffne_wurzel,
    weich,
};
use crate::fehler::{ArbeitskopieFehler, io};
use crate::lesen::relative_komponenten;

/// Obergrenze der Gesamtgroesse beim Basis-Baum-Hash (2 GiB, ohne Ignoriertes).
pub const MAX_BASIS_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Obergrenze der Dateizahl beim Basis-Baum-Hash (ohne Ignoriertes).
pub const MAX_BASIS_DATEIEN: usize = 200_000;

/// Hoechste Verzeichnistiefe beim Basis-Baum-Hash.
const MAX_TIEFE: usize = 64;

/// Hoechstzahl Nachfahren, die fuer eine Ordnerloeschung aufgezaehlt werden.
const MAX_NACHFAHREN: usize = 50_000;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn grenze(text: String) -> ArbeitskopieFehler {
    ArbeitskopieFehler::Grenze(text)
}

/// Ein Eintrag des Basis-Baums (Zwischenform vor dem Hash).
struct BaumEintrag {
    /// Rohe Namensbytes, Segmente mit `/` verbunden (nie verlustbehaftet).
    pfad: Vec<u8>,
    typ: &'static str,
    rechte: u32,
    sha256: String,
}

/// Roher Fund eines Ordners einer Ebene.
struct Fund {
    komp: Vec<OsString>,
    roh: Vec<u8>,
    pfad: String,
    utf8: bool,
    st: Stat,
    knoten: Knoten,
}

/// Zaehler eines Basis-Baum-Laufs (ohne Ignoriertes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BasisZahlen {
    /// Zahl der Eintraege, die keine Ordner sind: Dateien, Symlinks und
    /// Sondereintraege.
    pub dateien: u64,
    /// Summe der Groessen der regulaeren Dateien.
    pub bytes: u64,
}

/// Ergebnis von [`basis_baum`]: Hash und Zaehler desselben Laufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasisBaum {
    /// Hash wie [`basis_baum_sha256`].
    pub sha256: String,
    /// Zahl der Dateien, Symlinks und Sondereintraege.
    pub dateien: u64,
    /// Summe der Groessen der regulaeren Dateien.
    pub bytes: u64,
}

/// Hash ueber den gesamten Arbeitsordner: je Eintrag Pfad, Typ, Rechte und
/// Inhalts-Hash, nach Pfad sortiert; ohne `.git` (auf jeder Ebene) und ohne
/// die Pfade, die die Arbeitskopie als ignoriert fuehrt (Git-Ignorierregeln im
/// Arbeitsbaum, sonst die feste Liste bekannter Cache-Ordner).
///
/// Ordner mit mehr als [`MAX_BASIS_BYTES`] oder [`MAX_BASIS_DATEIEN`] (ohne
/// Ignoriertes) sind ein Fehler ([`ArbeitskopieFehler::Grenze`]).
///
/// # Errors
///
/// Liefert Fehler von [`basis_baum`].
pub fn basis_baum_sha256(ordner: &Path) -> Result<String, ArbeitskopieFehler> {
    basis_baum(ordner).map(|baum| baum.sha256)
}

/// Wie [`basis_baum_sha256`], dazu die Zaehler desselben Laufs (ohne Mehrkosten).
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Grenze`] bei Ueberschreitung der Datei-,
/// Byte-, Besuchs- oder Tiefengrenze sowie [`ArbeitskopieFehler::Io`] bei
/// Dateisystemfehlern.
pub fn basis_baum(ordner: &Path) -> Result<BasisBaum, ArbeitskopieFehler> {
    let (zahlen, eintraege) = basis_lauf(ordner, true)?;
    Ok(BasisBaum {
        sha256: baum_hash(eintraege),
        dateien: zahlen.dateien,
        bytes: zahlen.bytes,
    })
}

/// Reiner Zaehllauf: dieselben Ignorierregeln und Grenzen wie [`basis_baum`], aber
/// ohne Inhalts-Hash; Dateiinhalte und Link-Ziele werden nicht gelesen.
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Grenze`] bei Ueberschreitung der Datei-,
/// Byte-, Besuchs- oder Tiefengrenze sowie [`ArbeitskopieFehler::Io`] bei
/// Dateisystemfehlern.
pub fn basis_zaehlen(ordner: &Path) -> Result<BasisZahlen, ArbeitskopieFehler> {
    basis_lauf(ordner, false).map(|(zahlen, _)| zahlen)
}

/// Gemeinsamer Lauf. Mit `mit_inhalt` entstehen die Baumeintraege samt
/// Inhalts-Hash, sonst nur die Zaehler (die Eintragsliste bleibt leer).
fn basis_lauf(
    ordner: &Path,
    mit_inhalt: bool,
) -> Result<(BasisZahlen, Vec<BaumEintrag>), ArbeitskopieFehler> {
    let wurzel = oeffne_wurzel(ordner, false)?;
    let git = im_arbeitsbaum(ordner)?;
    let mut eintraege: Vec<BaumEintrag> = Vec::new();
    let mut dateien = 0_usize;
    let mut bytes = 0_u64;
    let mut grenzen = Grenzen::neu(MAX_BASIS_DATEIEN * 4);
    let mut ebene: Vec<Vec<OsString>> = vec![Vec::new()];
    let mut tiefe = 0;
    while !ebene.is_empty() {
        if tiefe > MAX_TIEFE {
            return Err(grenze(format!(
                "Directory depth exceeds {MAX_TIEFE} levels"
            )));
        }
        let mut funde: Vec<Fund> = Vec::new();
        for komp in &ebene {
            let ordner_fd = oeffne_kette(wurzel.as_fd(), komp, OFlags::RDONLY | OFlags::DIRECTORY)
                .map_err(io_fehler)?;
            lies_funde(ordner_fd.as_fd(), komp, &mut grenzen, &mut funde)?;
        }
        let ignoriert = ignorierte_der_ebene(ordner, git, wurzel.as_fd(), &funde)?;
        ebene = Vec::new();
        for fund in funde {
            if ignoriert.contains(&fund.pfad) {
                continue;
            }
            let rechte = fund.st.st_mode & 0o7777;
            match fund.knoten {
                Knoten::Ordner => {
                    if mit_inhalt {
                        eintraege.push(BaumEintrag {
                            pfad: fund.roh.clone(),
                            typ: "directory",
                            rechte,
                            sha256: "-".to_owned(),
                        });
                    }
                    ebene.push(fund.komp);
                }
                Knoten::Datei => {
                    dateien += 1;
                    bytes = bytes.saturating_add(fund.st.st_size as u64);
                    pruefe_grenzen(dateien, bytes)?;
                    if mit_inhalt {
                        let sha256 = datei_hash(wurzel.as_fd(), &fund.komp)?;
                        eintraege.push(BaumEintrag {
                            pfad: fund.roh.clone(),
                            typ: "file",
                            rechte,
                            sha256,
                        });
                    } else if fund.st.st_size as u64 > MAX_DATEIGROESSE {
                        // Gleiche Grenze wie beim Hash, ohne die Datei zu lesen.
                        return Err(grenze("File is larger than 1 GiB".to_owned()));
                    }
                }
                Knoten::Symlink => {
                    dateien += 1;
                    pruefe_grenzen(dateien, bytes)?;
                    if mit_inhalt {
                        let sha256 = link_hash(wurzel.as_fd(), &fund.komp)?;
                        eintraege.push(BaumEintrag {
                            pfad: fund.roh.clone(),
                            typ: "symlink",
                            rechte,
                            sha256,
                        });
                    }
                }
                Knoten::Whiteout | Knoten::Sonder => {
                    dateien += 1;
                    pruefe_grenzen(dateien, bytes)?;
                    if mit_inhalt {
                        eintraege.push(BaumEintrag {
                            pfad: fund.roh.clone(),
                            typ: "special",
                            rechte,
                            sha256: "-".to_owned(),
                        });
                    }
                }
            }
        }
        tiefe += 1;
    }
    let zahlen = BasisZahlen {
        dateien: dateien as u64,
        bytes,
    };
    Ok((zahlen, eintraege))
}

/// Hash ueber die Baumeintraege, nach Pfad sortiert.
fn baum_hash(mut eintraege: Vec<BaumEintrag>) -> String {
    eintraege.sort_by(|a, b| a.pfad.cmp(&b.pfad));
    let mut hasher = Sha256::new();
    for eintrag in &eintraege {
        // Laenge plus rohe Bytes: kollisionsfrei, auch bei Namen ohne gueltiges UTF-8.
        hasher.update((eintrag.pfad.len() as u64).to_le_bytes());
        hasher.update(&eintrag.pfad);
        hasher.update(
            format!(
                "\0{}\0{:o}\0{}\n",
                eintrag.typ, eintrag.rechte, eintrag.sha256
            )
            .as_bytes(),
        );
    }
    hex(hasher.finalize().as_ref())
}

fn pruefe_grenzen(dateien: usize, bytes: u64) -> Result<(), ArbeitskopieFehler> {
    if dateien > MAX_BASIS_DATEIEN {
        return Err(grenze(format!(
            "Working directory has more than {MAX_BASIS_DATEIEN} files (excluding ignored)"
        )));
    }
    if bytes > MAX_BASIS_BYTES {
        return Err(grenze(
            "Working directory is larger than 2 GiB (excluding ignored)".to_owned(),
        ));
    }
    Ok(())
}

/// Liest die Eintraege des geoeffneten Ordners `komp` (ohne `.git`, ohne Symlinks
/// zu folgen) als Funde dieser Ebene. Gemeinsam fuer den Basis-Baum-Hash und die
/// Dateiaufzaehlung, damit beide dieselben Eintraege sehen.
fn lies_funde(
    ordner_fd: BorrowedFd<'_>,
    komp: &[OsString],
    grenzen: &mut Grenzen,
    funde: &mut Vec<Fund>,
) -> Result<(), ArbeitskopieFehler> {
    for name in lies_namen(ordner_fd, grenzen)? {
        if name == ".git" {
            continue;
        }
        let Some(st) = lstat(ordner_fd, &name).map_err(io_fehler)? else {
            continue;
        };
        let mut kind = komp.to_vec();
        kind.push(name);
        let (pfad, utf8) = pfad_text(&kind);
        funde.push(Fund {
            roh: roh_pfad(&kind),
            knoten: klassifiziere(&st),
            komp: kind,
            pfad,
            utf8,
            st,
        });
    }
    Ok(())
}

/// Rohe Bytes eines Pfads (Segmente mit `/`).
fn roh_pfad(komp: &[OsString]) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut bytes = Vec::new();
    for (index, teil) in komp.iter().enumerate() {
        if index > 0 {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(teil.as_bytes());
    }
    bytes
}

fn pfad_text(komp: &[OsString]) -> (String, bool) {
    let mut pfad = String::new();
    let mut utf8 = true;
    for (index, teil) in komp.iter().enumerate() {
        if index > 0 {
            pfad.push('/');
        }
        let (text, gueltig) = name_text(teil);
        utf8 &= gueltig;
        pfad.push_str(&text);
    }
    (pfad, utf8)
}

/// Ignorierte Funde einer Ebene: ein Git-Aufruf je Ebene im Arbeitsbaum, sonst
/// die feste Liste (`node_modules`, `__pycache__`, `.pytest_cache`,
/// `.mypy_cache`, `.venv`, `target` neben einer `Cargo.toml`).
fn ignorierte_der_ebene(
    ordner: &Path,
    git: bool,
    wurzel: BorrowedFd<'_>,
    funde: &[Fund],
) -> Result<BTreeSet<String>, ArbeitskopieFehler> {
    if git {
        let pfade: Vec<String> = funde
            .iter()
            .filter(|fund| fund.utf8)
            .map(|fund| fund.pfad.clone())
            .collect();
        return git_ignorierte(ordner, pfade);
    }
    let mut treffer = BTreeSet::new();
    let mut cargo: BTreeMap<Vec<OsString>, bool> = BTreeMap::new();
    for fund in funde {
        let Some(name) = fund.komp.last().and_then(|n| n.to_str()) else {
            continue;
        };
        let bekannt = match name {
            "node_modules" | "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".venv" => true,
            "target" => {
                let eltern = fund.komp[..fund.komp.len() - 1].to_vec();
                if let Some(wert) = cargo.get(&eltern) {
                    *wert
                } else {
                    let wert = hat_cargo_toml(wurzel, &eltern)?;
                    cargo.insert(eltern, wert);
                    wert
                }
            }
            _ => false,
        };
        if bekannt {
            treffer.insert(fund.pfad.clone());
        }
    }
    Ok(treffer)
}

fn hat_cargo_toml(wurzel: BorrowedFd<'_>, eltern: &[OsString]) -> Result<bool, ArbeitskopieFehler> {
    let ordner = match oeffne_kette(wurzel, eltern, OFlags::RDONLY | OFlags::DIRECTORY) {
        Ok(fd) => fd,
        Err(fehler) if weich(fehler) => return Ok(false),
        Err(fehler) => return Err(io_fehler(fehler)),
    };
    match oeffne_regulaer(ordner.as_fd(), OsStr::new("Cargo.toml")) {
        Ok(Some(_)) => Ok(true),
        Ok(None) => Ok(false),
        Err(fehler) if weich(fehler) => Ok(false),
        Err(fehler) => Err(io_fehler(fehler)),
    }
}

/// SHA-256 einer regulaeren Datei (Inhalt), ueber Deskriptoren geoeffnet.
fn datei_hash(wurzel: BorrowedFd<'_>, komp: &[OsString]) -> Result<String, ArbeitskopieFehler> {
    let fd = oeffne_kette(wurzel, komp, OFlags::RDONLY | OFlags::NONBLOCK).map_err(io_fehler)?;
    let mut datei = std::fs::File::from(fd);
    let (groesse, hash) = hash_datei(&mut datei).map_err(io)?;
    if groesse > MAX_DATEIGROESSE {
        return Err(grenze("File is larger than 1 GiB".to_owned()));
    }
    Ok(hash)
}

/// SHA-256 des Link-Ziels eines Symlinks.
fn link_hash(wurzel: BorrowedFd<'_>, komp: &[OsString]) -> Result<String, ArbeitskopieFehler> {
    let eltern = oeffne_eltern(wurzel, komp).map_err(io_fehler)?;
    let name = komp
        .last()
        .ok_or_else(|| ArbeitskopieFehler::Bedienung("Empty path".to_owned()))?;
    let ziel = readlinkat(eltern.as_fd(), name, Vec::new()).map_err(io_fehler)?;
    Ok(hex(Sha256::digest(ziel.to_bytes()).as_ref()))
}

/// Ein Eintrag des Kandidatenstands (Aenderungsliste der Arbeitskopie).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KandidatEintrag {
    /// Relativer Pfad mit `/` als Trenner.
    pub path: String,
    /// `new`, `changed` oder `deleted`.
    pub kind: String,
    /// `file`, `symlink`, `directory` oder `special`.
    #[serde(rename = "type")]
    pub typ: String,
    /// Geaenderte rwx-Rechte als `alt>neu` (`-` ohne Aenderung).
    pub permissions: String,
    /// SHA-256 des Inhalts (Datei) bzw. des Link-Ziels; `None` bei Loeschungen
    /// und Sonderdateien.
    pub sha256: Option<String>,
    /// Die Arbeitskopie uebernimmt den Eintrag nie (Symlink, Sonderdatei, `.git`, ...).
    pub blocked: bool,
    /// Bei geloeschten oder durch eine Datei ersetzten Ordnern der Basis die
    /// Zahl der darin liegenden Dateien.
    pub files: Option<u64>,
}

/// Kandidatenstand: die nicht ignorierten Eintraege der Aenderungsliste samt
/// Inhalts-Hash, nach Pfad sortiert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KandidatStand {
    /// Sortierte Eintraege.
    pub entries: Vec<KandidatEintrag>,
    /// Pfade ignorierter Eintraege (nicht im Hash).
    pub ignored: Vec<String>,
}

impl KandidatStand {
    /// Kandidaten-Hash: `base_tree_sha256` plus Hash der Aenderungsliste.
    #[must_use]
    pub fn sha256(&self, basis_baum_sha256: &str) -> String {
        let mut hasher = Sha256::new();
        for eintrag in &self.entries {
            hasher.update(
                format!(
                    "{}\0{}\0{}\0{}\0{}\0{}\0{}\n",
                    eintrag.path,
                    eintrag.kind,
                    eintrag.typ,
                    eintrag.permissions,
                    eintrag.sha256.as_deref().unwrap_or("-"),
                    eintrag.blocked,
                    eintrag.files.map_or(String::new(), |n| n.to_string()),
                )
                .as_bytes(),
            );
        }
        let liste = hex(hasher.finalize().as_ref());
        hex(Sha256::digest(format!("{basis_baum_sha256}\n{liste}").as_bytes()).as_ref())
    }
}

fn art_text(art: Art) -> &'static str {
    match art {
        Art::Neu => "new",
        Art::Geaendert => "changed",
        Art::Geloescht => "deleted",
    }
}

fn typ_text(typ: Typ) -> &'static str {
    match typ {
        Typ::Datei => "file",
        Typ::Symlink => "symlink",
        Typ::Ordner => "directory",
        Typ::Sonderdatei => "special",
    }
}

fn komponenten(pfad: &str) -> Vec<OsString> {
    pfad.split('/').map(OsString::from).collect()
}

impl Arbeitskopie {
    /// Kandidatenstand: Aenderungsliste ohne Kuerzung, je Datei mit Inhalts-Hash.
    /// Ignorierte Eintraege stehen nur in `ignored`.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Grenze`]
    /// beim Oeffnen, Ermitteln der Aenderungen oder Berechnen der
    /// Inhaltshashes.
    pub fn kandidat_stand(&self) -> Result<KandidatStand, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(self.oben(), true)?;
        let basis = oeffne_wurzel(self.basis(), false)?;
        let roh = ermittle(oben.as_fd(), basis.as_fd(), self.basis(), self.meta())?;
        let mut eintraege = Vec::new();
        let mut ignoriert = Vec::new();
        for eintrag in roh.eintraege {
            if eintrag.ignoriert {
                ignoriert.push(eintrag.pfad);
                continue;
            }
            let komp = komponenten(&eintrag.pfad);
            // Ein Lesefehler beim Inhaltshash bricht die Ermittlung ab: ein fehlender Hash
            // bei einer nicht geloeschten, nicht blockierten Datei waere ein blinder Fleck.
            let sha256 = match (eintrag.art, eintrag.typ, eintrag.gesperrt) {
                (Art::Geloescht, _, _) | (_, Typ::Ordner | Typ::Sonderdatei, _) => None,
                (_, Typ::Datei, false) => Some(datei_hash(oben.as_fd(), &komp)?),
                (_, Typ::Symlink, _) => Some(link_hash(oben.as_fd(), &komp)?),
                (_, Typ::Datei, true) => None,
            };
            let rechte = match &eintrag.rechte {
                Some(rechte) => format!("{}>{}", rechte.alt.as_deref().unwrap_or("-"), rechte.neu),
                None => "-".to_owned(),
            };
            eintraege.push(KandidatEintrag {
                path: eintrag.pfad,
                kind: art_text(eintrag.art).to_owned(),
                typ: typ_text(eintrag.typ).to_owned(),
                permissions: rechte,
                sha256,
                blocked: eintrag.gesperrt,
                files: eintrag.dateien,
            });
        }
        eintraege.sort_by(|a, b| a.path.cmp(&b.path));
        ignoriert.sort();
        Ok(KandidatStand {
            entries: eintraege,
            ignored: ignoriert,
        })
    }

    /// Entfernt alle ignorierten Eintraege aus der oberen Schicht und liefert
    /// deren Pfade (sortiert). Der Aufrufer haelt die exklusive Sperre
    /// ([`Arbeitskopie::sperren`]) und es ist kein Mount aktiv; so kann kein
    /// Pruefergebnis auf Dateien beruhen, die beim Uebernehmen fehlen wuerden.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Grenze`]
    /// beim Ermitteln oder Entfernen ignorierter Eintraege.
    pub fn ignorierte_entfernen(
        &self,
        _sperre: &SperrWache,
    ) -> Result<Vec<String>, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(self.oben(), true)?;
        let basis = oeffne_wurzel(self.basis(), false)?;
        let roh = ermittle(oben.as_fd(), basis.as_fd(), self.basis(), self.meta())?;
        let mut entfernt = Vec::new();
        for eintrag in roh.eintraege.iter().filter(|e| e.ignoriert) {
            let komp = komponenten(&eintrag.pfad);
            let Some(name) = komp.last() else { continue };
            let eltern = match oeffne_eltern(oben.as_fd(), &komp) {
                Ok(fd) => fd,
                Err(fehler) if weich(fehler) => continue,
                Err(fehler) => return Err(io_fehler(fehler)),
            };
            loesche_eintrag(eltern.as_fd(), name)?;
            entfernt.push(eintrag.pfad.clone());
        }
        entfernt.sort();
        Ok(entfernt)
    }

    /// Pfade, die sich gegenueber `vorher` geaendert haben: neue, geaenderte und
    /// zurueckgenommene Eintraege samt allen Nachfahren geloeschter oder durch
    /// eine Datei ersetzter Ordner der Basis. Eine nicht vollstaendig
    /// ermittelbare Menge (Grenzen) ist ein Fehler.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Grenze`]
    /// beim Ermitteln des aktuellen Kandidatenstands oder der Nachfahren.
    pub fn unterschied_pfade(
        &self,
        vorher: &KandidatStand,
    ) -> Result<Vec<String>, ArbeitskopieFehler> {
        let nachher = self.kandidat_stand()?;
        let alt: BTreeMap<&str, &KandidatEintrag> = vorher
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();
        let neu: BTreeMap<&str, &KandidatEintrag> = nachher
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();
        let mut betroffen: BTreeSet<String> = BTreeSet::new();
        let basis = oeffne_wurzel(self.basis(), false)?;
        let mut nehmen = |eintrag: &KandidatEintrag| -> Result<(), ArbeitskopieFehler> {
            betroffen.insert(eintrag.path.clone());
            if eintrag.files.is_some() {
                nachfahren(basis.as_fd(), &eintrag.path, &mut betroffen)?;
            }
            Ok(())
        };
        for (pfad, eintrag) in &neu {
            if alt.get(pfad).is_none_or(|vorher| vorher != eintrag) {
                nehmen(eintrag)?;
            }
        }
        for (pfad, eintrag) in &alt {
            if !neu.contains_key(pfad) {
                nehmen(eintrag)?;
            }
        }
        Ok(betroffen.into_iter().collect())
    }

    /// Die Dateien des Ausgangsstands (`basis`) unter einem Ordner, nur lesend:
    /// alle Nicht-Ordner (Dateien, Symlinks, Sonderdateien) ohne `.git`, ohne
    /// Symlinks zu folgen, nach Pfad sortiert (Ordnerreihenfolge, Ordner und Dateien
    /// in der Reihenfolge ihrer Namen), hoechstens `max`.
    ///
    /// Es gelten dieselben Ignorierregeln wie beim Basis-Baum-Hash
    /// ([`basis_baum_sha256`]: Git-Ignorierregeln im Arbeitsbaum, sonst die feste
    /// Cache-Liste), auch fuer `relativ` selbst und alle Vorfahren: ignorierte Pfade
    /// werden weder aufgelistet noch betreten, ihre Dateien nur gezaehlt ([`BasisDateien::ignoriert`]). Ihr Inhalt ist nicht an den
    /// Kandidaten-Hash gebunden und darf nie in einen Diff gelangen. Die Summe aus
    /// `dateien`, `weitere` und `ignoriert` ist die Dateizahl (`files`) des Ordners
    /// im Kandidatenstand. Fehlt der Ordner, ist die Liste leer; die Besuchs- und
    /// Tiefengrenzen der Aenderungsermittlung gelten
    /// ([`ArbeitskopieFehler::Grenze`]).
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Bedienung`] bei ungueltigem Pfad oder
    /// `.git`, [`ArbeitskopieFehler::Grenze`] bei Ueberschreitung der
    /// Durchlaufgrenzen sowie [`ArbeitskopieFehler::Io`] bei
    /// Dateisystemfehlern.
    pub fn basis_dateien(
        &self,
        relativ: &Path,
        max: usize,
    ) -> Result<BasisDateien, ArbeitskopieFehler> {
        let komp = relative_komponenten(relativ)?;
        if komp.iter().any(|teil| teil == ".git") {
            return Err(ArbeitskopieFehler::Bedienung(
                "File list not available for a path containing .git".to_owned(),
            ));
        }
        let basis = oeffne_wurzel(self.basis(), false)?;
        let git = im_arbeitsbaum(self.basis())?;
        // Start und Vorfahren zuerst: ist einer ignoriert, wird nichts aufgezaehlt,
        // der Teilbaum nur gezaehlt.
        if pfad_ignoriert(self.basis(), git, basis.as_fd(), &komp)? {
            let mut grenzen = Grenzen::neu(MAX_BESUCHT);
            return Ok(BasisDateien {
                dateien: Vec::new(),
                weitere: 0,
                ignoriert: zaehle_dateien(basis.as_fd(), &komp, &mut grenzen)?,
            });
        }
        let mut gefunden =
            sammle_basis(basis.as_fd(), &komp, MAX_BESUCHT, Some((self.basis(), git)))?;
        // Ordnerreihenfolge: nach Namensfolge, nicht nach dem Pfadtext.
        gefunden.dateien.sort_by(|a, b| a.0.cmp(&b.0));
        let weitere = gefunden.dateien.len().saturating_sub(max);
        gefunden.dateien.truncate(max);
        Ok(BasisDateien {
            dateien: gefunden
                .dateien
                .into_iter()
                .map(|(_, datei)| datei)
                .collect(),
            weitere,
            ignoriert: gefunden.ignoriert,
        })
    }
}

/// Ist der Pfad `komp` der Basis oder einer seiner Vorfahren nach den Regeln des
/// Basis-Baum-Hashs ignoriert (Git-Ignorierregeln im Arbeitsbaum, sonst die feste
/// Liste)? Dann gelangt nichts darunter in den Hash und darf nie gelesen werden.
/// Ein fehlender oder nicht betretbarer Teil beendet die Pruefung: dahinter gibt es
/// nichts zu lesen.
pub(crate) fn pfad_ignoriert(
    ordner: &Path,
    git: bool,
    wurzel: BorrowedFd<'_>,
    komp: &[OsString],
) -> Result<bool, ArbeitskopieFehler> {
    let mut funde: Vec<Fund> = Vec::new();
    for laenge in 1..=komp.len() {
        let teil = &komp[..laenge];
        let eltern = match oeffne_eltern(wurzel, teil) {
            Ok(fd) => fd,
            Err(fehler) if weich(fehler) => break,
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        let Some(st) = lstat(eltern.as_fd(), &komp[laenge - 1]).map_err(io_fehler)? else {
            break;
        };
        let (pfad, utf8) = pfad_text(teil);
        funde.push(Fund {
            roh: roh_pfad(teil),
            knoten: klassifiziere(&st),
            komp: teil.to_vec(),
            pfad,
            utf8,
            st,
        });
    }
    Ok(!ignorierte_der_ebene(ordner, git, wurzel, &funde)?.is_empty())
}

/// Zaehlt alle Nicht-Ordner unter `pfad` in der Basis auf (ohne `.git`, ohne
/// Ignorierregeln: auch Ignoriertes ist eine betroffene Datei).
fn nachfahren(
    basis: BorrowedFd<'_>,
    pfad: &str,
    ziel: &mut BTreeSet<String>,
) -> Result<(), ArbeitskopieFehler> {
    let aus = sammle_basis(basis, &komponenten(pfad), MAX_NACHFAHREN, None)?;
    ziel.extend(aus.dateien.into_iter().map(|(_, datei)| datei.pfad));
    Ok(())
}

/// Eine Datei (Nicht-Ordner) der Basis unter einem Ordner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasisDatei {
    /// Relativer Pfad mit `/` als Trenner. Ist ein Name kein gueltiges UTF-8
    /// (`utf8` false), ist der Text verlustbehaftet und oeffnet die Datei nicht.
    pub pfad: String,
    /// Typ laut `lstat` (Symlinks und Sonderdateien sind nie Dateien im Sinn von
    /// [`Typ::Datei`]).
    pub typ: Typ,
    /// Alle Namen des Pfads sind gueltiges UTF-8.
    pub utf8: bool,
}

/// Die Dateien der Basis unter einem Ordner (siehe [`Arbeitskopie::basis_dateien`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasisDateien {
    /// Hoechstens so viele nicht ignorierte Dateien wie angefordert, nach Pfad in
    /// Ordnerreihenfolge.
    pub dateien: Vec<BasisDatei>,
    /// Nicht ignorierte Dateien ueber der Obergrenze, die nicht in `dateien` stehen.
    pub weitere: usize,
    /// Dateien in ignorierten Pfaden (nicht aufgelistet, nie gelesen).
    pub ignoriert: usize,
}

/// Ergebnis des Laufs: Dateien mit ihren Namensfolgen (zum Sortieren) und die Zahl
/// der Dateien in ignorierten Pfaden.
struct Baumfund {
    dateien: Vec<(Vec<OsString>, BasisDatei)>,
    ignoriert: usize,
}

/// Durchlaeuft den Ordner `start` der Basis ebenenweise (ohne `.git`, ohne
/// Symlinks zu folgen) und sammelt die Nicht-Ordner. Mit `ignorieren` (Ordner der
/// Basis, Lage im Git-Arbeitsbaum) gelten die Ignorierregeln des Basis-Baum-Hashs:
/// je Ebene eine Pruefung, ignorierte Ordner werden nicht betreten, ihre Dateien nur
/// gezaehlt. Fehlt der Ordner oder ist er keiner, ist das Ergebnis leer.
fn sammle_basis(
    basis: BorrowedFd<'_>,
    start: &[OsString],
    besuchs_grenze: usize,
    ignorieren: Option<(&Path, bool)>,
) -> Result<Baumfund, ArbeitskopieFehler> {
    let mut aus = Baumfund {
        dateien: Vec::new(),
        ignoriert: 0,
    };
    let mut grenzen = Grenzen::neu(besuchs_grenze);
    let mut ebene: Vec<Vec<OsString>> = vec![start.to_vec()];
    while !ebene.is_empty() {
        let mut funde: Vec<Fund> = Vec::new();
        for komp in &ebene {
            if komp.len() > MAX_TIEFE {
                return Err(grenze(format!(
                    "Directory depth exceeds {MAX_TIEFE} levels"
                )));
            }
            let ordner = match oeffne_kette(basis, komp, OFlags::RDONLY | OFlags::DIRECTORY) {
                Ok(fd) => fd,
                Err(fehler) if weich(fehler) => continue,
                Err(fehler) => return Err(io_fehler(fehler)),
            };
            lies_funde(ordner.as_fd(), komp, &mut grenzen, &mut funde)?;
        }
        let ignoriert = match ignorieren {
            Some((ordner, git)) => ignorierte_der_ebene(ordner, git, basis, &funde)?,
            None => BTreeSet::new(),
        };
        ebene = Vec::new();
        for fund in funde {
            if ignoriert.contains(&fund.pfad) {
                aus.ignoriert += if fund.knoten == Knoten::Ordner {
                    zaehle_dateien(basis, &fund.komp, &mut grenzen)?
                } else {
                    1
                };
                continue;
            }
            let typ = match fund.knoten {
                Knoten::Ordner => {
                    ebene.push(fund.komp);
                    continue;
                }
                Knoten::Datei => Typ::Datei,
                Knoten::Symlink => Typ::Symlink,
                Knoten::Whiteout | Knoten::Sonder => Typ::Sonderdatei,
            };
            aus.dateien.push((
                fund.komp,
                BasisDatei {
                    pfad: fund.pfad,
                    typ,
                    utf8: fund.utf8,
                },
            ));
        }
    }
    Ok(aus)
}

/// Zaehlt die Nicht-Ordner unter dem Ordner `start` der Basis (ohne `.git`, ohne
/// Symlinks zu folgen); fehlende oder nicht betretbare Ordner zaehlen nichts.
fn zaehle_dateien(
    basis: BorrowedFd<'_>,
    start: &[OsString],
    grenzen: &mut Grenzen,
) -> Result<usize, ArbeitskopieFehler> {
    let mut anzahl = 0;
    let mut stapel: Vec<Vec<OsString>> = vec![start.to_vec()];
    while let Some(komp) = stapel.pop() {
        if komp.len() > MAX_TIEFE {
            return Err(grenze(format!(
                "Directory depth exceeds {MAX_TIEFE} levels"
            )));
        }
        let ordner = match oeffne_kette(basis, &komp, OFlags::RDONLY | OFlags::DIRECTORY) {
            Ok(fd) => fd,
            Err(fehler) if weich(fehler) => continue,
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        for name in lies_namen(ordner.as_fd(), grenzen)? {
            if name == ".git" {
                continue;
            }
            let Some(st) = lstat(ordner.as_fd(), &name).map_err(io_fehler)? else {
                continue;
            };
            if klassifiziere(&st) == Knoten::Ordner {
                let mut kind = komp.clone();
                kind.push(name);
                stapel.push(kind);
            } else {
                anzahl += 1;
            }
        }
    }
    Ok(anzahl)
}
