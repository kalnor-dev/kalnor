//! Kandidatenstand und einfache Ordner lesen: `oben` vor `basis`, mit
//! Whiteouts und opaken Ordnern. Eine einzige Schicht (`Schicht`) bedient
//! die Arbeitskopie und echte Ordner ohne Arbeitskopie.
//!
//! Alles laeuft ueber Verzeichnis-Deskriptoren und `openat2`; Symlinks
//! werden nie verfolgt, Bestandteile mit fuehrendem Punkt (also auch `.git`)
//! gibt es im Kandidatenstand nicht.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use crate::fd::{
    Grenzen, Knoten, io_fehler, ist_opaque, klassifiziere, lies_begrenzt, lies_namen, lstat,
    oeffne_ordner, oeffne_regulaer_einzeln, oeffne_wurzel_sicher, weich,
};
use crate::fehler::{ArbeitskopieFehler, io};

/// Hoechstzahl besuchter Eintraege von `liste_html`.
const MAX_LISTE_BESUCHT: usize = 20_000;

/// Ergebnis von [`super::Arbeitskopie::lies_datei`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeseErgebnis {
    /// Datei gefunden und vollstaendig gelesen.
    Gefunden(Vec<u8>),
    /// Pfad im Kandidatenstand nicht vorhanden.
    NichtGefunden,
    /// Datei groesser als die uebergebene Grenze.
    ZuGross,
}

/// Sicht auf einen Ordner: obere Schicht (optional) ueber der Basis (optional).
pub(crate) struct Schicht {
    pub oben: Option<OwnedFd>,
    pub basis: Option<OwnedFd>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quelle {
    Oben,
    Basis,
}

enum Aufgeloest {
    Datei(Quelle),
    Ordner(Schicht),
    Fehlt,
}

/// Zerlegt einen relativen Pfad strikt in Komponenten.
pub(crate) fn relative_komponenten(relativ: &Path) -> Result<Vec<OsString>, ArbeitskopieFehler> {
    if relativ.as_os_str().is_empty() {
        return Err(ArbeitskopieFehler::Bedienung(
            "leerer relativer Pfad".to_owned(),
        ));
    }
    if relativ.is_absolute() {
        return Err(ArbeitskopieFehler::Bedienung(
            "Pfad darf nicht absolut sein".to_owned(),
        ));
    }
    if relativ.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ArbeitskopieFehler::Bedienung(
            "Pfad enthält ein NUL-Zeichen".to_owned(),
        ));
    }
    let mut teile = Vec::new();
    for komponente in relativ.components() {
        match komponente {
            std::path::Component::Normal(name) => teile.push(name.to_os_string()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err(ArbeitskopieFehler::Bedienung(
                    "Pfad darf kein .. enthalten".to_owned(),
                ));
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(ArbeitskopieFehler::Bedienung(
                    "Pfad darf nicht absolut sein".to_owned(),
                ));
            }
        }
    }
    if teile.is_empty() {
        return Err(ArbeitskopieFehler::Bedienung(
            "leerer relativer Pfad".to_owned(),
        ));
    }
    Ok(teile)
}

/// Liefert den relativen Pfad als normalisierten `/`-String.
pub(crate) fn relative_pfad(relativ: &Path) -> Result<String, ArbeitskopieFehler> {
    let teile = relative_komponenten(relativ)?;
    let mut text = String::new();
    for (index, teil) in teile.iter().enumerate() {
        if index > 0 {
            text.push('/');
        }
        match teil.to_str() {
            Some(teil) => text.push_str(teil),
            None => {
                return Err(ArbeitskopieFehler::Bedienung(
                    "Pfad ist kein gültiges UTF-8".to_owned(),
                ));
            }
        }
    }
    Ok(text)
}

fn versteckt(name: &OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

fn abgetan<T>(ergebnis: Result<T, rustix::io::Errno>) -> Result<Option<T>, ArbeitskopieFehler> {
    match ergebnis {
        Ok(wert) => Ok(Some(wert)),
        Err(fehler) if weich(fehler) => Ok(None),
        Err(fehler) => Err(io_fehler(fehler)),
    }
}

/// Loest einen einzelnen Namen in der Schicht auf.
fn loese(schicht: &Schicht, name: &OsStr) -> Result<Aufgeloest, ArbeitskopieFehler> {
    if let Some(oben) = &schicht.oben
        && let Some(st) = lstat(oben.as_fd(), name).map_err(io_fehler)?
    {
        return match klassifiziere(&st) {
            Knoten::Datei => Ok(Aufgeloest::Datei(Quelle::Oben)),
            Knoten::Ordner => {
                let Some(kind) = abgetan(oeffne_ordner(oben.as_fd(), name))? else {
                    return Ok(Aufgeloest::Fehlt);
                };
                let basis = if ist_opaque(kind.as_fd()) {
                    None
                } else {
                    basis_ordner(schicht, name)?
                };
                Ok(Aufgeloest::Ordner(Schicht {
                    oben: Some(kind),
                    basis,
                }))
            }
            // Whiteout, Symlink und Sonderdateien: es gibt nichts zu sehen.
            Knoten::Whiteout | Knoten::Symlink | Knoten::Sonder => Ok(Aufgeloest::Fehlt),
        };
    }
    if let Some(basis) = &schicht.basis
        && let Some(st) = lstat(basis.as_fd(), name).map_err(io_fehler)?
    {
        return match klassifiziere(&st) {
            Knoten::Datei => Ok(Aufgeloest::Datei(Quelle::Basis)),
            Knoten::Ordner => match basis_ordner(schicht, name)? {
                Some(kind) => Ok(Aufgeloest::Ordner(Schicht {
                    oben: None,
                    basis: Some(kind),
                })),
                None => Ok(Aufgeloest::Fehlt),
            },
            _ => Ok(Aufgeloest::Fehlt),
        };
    }
    Ok(Aufgeloest::Fehlt)
}

fn basis_ordner(schicht: &Schicht, name: &OsStr) -> Result<Option<OwnedFd>, ArbeitskopieFehler> {
    let Some(basis) = &schicht.basis else {
        return Ok(None);
    };
    let Some(st) = lstat(basis.as_fd(), name).map_err(io_fehler)? else {
        return Ok(None);
    };
    if klassifiziere(&st) != Knoten::Ordner {
        return Ok(None);
    }
    abgetan(oeffne_ordner(basis.as_fd(), name))
}

/// Oeffnet die regulaere Datei am Ende des relativen Pfads (Symlinks und
/// Punkt-Bestandteile gibt es nicht); `None`, wenn es sie nicht gibt.
fn finde_datei(
    schicht: Schicht,
    relativ: &Path,
) -> Result<Option<(std::fs::File, rustix::fs::Stat)>, ArbeitskopieFehler> {
    let komponenten = relative_komponenten(relativ)?;
    if komponenten.iter().any(|teil| versteckt(teil)) {
        return Ok(None);
    }
    let mut schicht = schicht;
    let letzter = komponenten.len() - 1;
    for (index, name) in komponenten.iter().enumerate() {
        match loese(&schicht, name)? {
            Aufgeloest::Fehlt => return Ok(None),
            Aufgeloest::Datei(quelle) => {
                if index != letzter {
                    return Ok(None);
                }
                let fd = match quelle {
                    Quelle::Oben => schicht.oben.as_ref(),
                    Quelle::Basis => schicht.basis.as_ref(),
                };
                let Some(fd) = fd else {
                    return Ok(None);
                };
                return Ok(abgetan(oeffne_regulaer_einzeln(fd.as_fd(), name))?.flatten());
            }
            Aufgeloest::Ordner(naechste) => {
                if index == letzter {
                    return Ok(None);
                }
                schicht = naechste;
            }
        }
    }
    Ok(None)
}

fn lies_aus_schicht(
    schicht: Schicht,
    relativ: &Path,
    max_bytes: u64,
) -> Result<LeseErgebnis, ArbeitskopieFehler> {
    let Some((datei, st)) = finde_datei(schicht, relativ)? else {
        return Ok(LeseErgebnis::NichtGefunden);
    };
    if st.st_size as u64 > max_bytes {
        return Ok(LeseErgebnis::ZuGross);
    }
    let (puffer, zu_gross) = lies_begrenzt(datei, max_bytes).map_err(io)?;
    Ok(if zu_gross {
        LeseErgebnis::ZuGross
    } else {
        LeseErgebnis::Gefunden(puffer)
    })
}

fn liste_aus_schicht(
    schicht: &Schicht,
    max_tiefe: usize,
    max_anzahl: usize,
) -> Result<Vec<String>, ArbeitskopieFehler> {
    let mut treffer = Vec::new();
    let mut grenzen = Grenzen::neu(MAX_LISTE_BESUCHT);
    match sammle_html(schicht, "", 0, max_tiefe, &mut grenzen, &mut treffer) {
        // Besuchsgrenze: Teilergebnis liefern statt endlos weiterzulaufen.
        Ok(()) | Err(ArbeitskopieFehler::Grenze(_)) => {}
        Err(fehler) => return Err(fehler),
    }
    treffer.sort();
    treffer.sort_by_key(|pfad| std::cmp::Reverse(ist_index(pfad)));
    treffer.truncate(max_anzahl);
    Ok(treffer)
}

fn sammle_html(
    schicht: &Schicht,
    relativ: &str,
    tiefe: usize,
    max_tiefe: usize,
    grenzen: &mut Grenzen,
    treffer: &mut Vec<String>,
) -> Result<(), ArbeitskopieFehler> {
    let mut namen: BTreeSet<OsString> = BTreeSet::new();
    for fd in [&schicht.oben, &schicht.basis].into_iter().flatten() {
        namen.extend(lies_namen(fd.as_fd(), grenzen)?);
    }
    for name in namen {
        if versteckt(&name) {
            continue;
        }
        let Some(text) = name.to_str() else {
            continue;
        };
        let relativ_kind = if relativ.is_empty() {
            text.to_owned()
        } else {
            format!("{relativ}/{text}")
        };
        match loese(schicht, &name)? {
            Aufgeloest::Datei(_) => {
                if ist_html(&relativ_kind) {
                    treffer.push(relativ_kind);
                }
            }
            Aufgeloest::Ordner(naechste) => {
                if tiefe < max_tiefe && !uebersprungener_html_ordner(text) {
                    sammle_html(
                        &naechste,
                        &relativ_kind,
                        tiefe + 1,
                        max_tiefe,
                        grenzen,
                        treffer,
                    )?;
                }
            }
            Aufgeloest::Fehlt => {}
        }
    }
    Ok(())
}

fn ist_html(pfad: &str) -> bool {
    pfad.ends_with(".html") || pfad.ends_with(".htm")
}

fn uebersprungener_html_ordner(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | "target" | "vendor" | "__pycache__" | "tests" | "testdaten"
    )
}

fn ist_index(pfad: &str) -> bool {
    pfad == "index.html" || pfad.ends_with("/index.html")
}

/// Liest eine Datei aus dem Kandidatenstand (`oben` vor `basis`).
pub(crate) fn lies_datei(
    oben: OwnedFd,
    basis: OwnedFd,
    relativ: &Path,
    max_bytes: u64,
) -> Result<LeseErgebnis, ArbeitskopieFehler> {
    lies_aus_schicht(
        Schicht {
            oben: Some(oben),
            basis: Some(basis),
        },
        relativ,
        max_bytes,
    )
}

/// Listet HTML-Dateien des Kandidatenstands.
pub(crate) fn liste_html(
    oben: OwnedFd,
    basis: OwnedFd,
    max_tiefe: usize,
    max_anzahl: usize,
) -> Result<Vec<String>, ArbeitskopieFehler> {
    liste_aus_schicht(
        &Schicht {
            oben: Some(oben),
            basis: Some(basis),
        },
        max_tiefe,
        max_anzahl,
    )
}

/// Groesse einer Datei des Kandidatenstands (`oben` vor `basis`), ohne sie zu
/// lesen; gleiche Sicherheitsregeln wie [`lies_datei`].
pub(crate) fn datei_groesse(
    oben: OwnedFd,
    basis: OwnedFd,
    relativ: &Path,
) -> Result<Option<u64>, ArbeitskopieFehler> {
    let schicht = Schicht {
        oben: Some(oben),
        basis: Some(basis),
    };
    Ok(finde_datei(schicht, relativ)?.map(|(_, st)| st.st_size as u64))
}

/// Groesse einer Datei eines einfachen echten Ordners (`None`: es gibt sie
/// nicht); ohne Symlinks, Sonderdateien und Punkt-Bestandteile,
/// deskriptorbasiert.
///
/// # Errors
///
/// Liefert Fehler von [`oeffne_wurzel_sicher`] oder bei ungueltigem relativem
/// Pfad bzw. I/O-Fehlern waehrend des Aufloesens.
pub fn ordner_datei_groesse(
    wurzel: &Path,
    relativ: &Path,
) -> Result<Option<u64>, ArbeitskopieFehler> {
    let schicht = Schicht {
        oben: None,
        basis: Some(oeffne_wurzel_sicher(wurzel)?),
    };
    Ok(finde_datei(schicht, relativ)?.map(|(_, st)| st.st_size as u64))
}

/// Liest eine Datei aus einem einfachen echten Ordner (Lauf ohne
/// Arbeitskopie) mit denselben Sicherheitsregeln wie der Kandidatenstand:
/// deskriptorbasiert, keine Symlinks, nur regulaere Dateien, kein Bestandteil
/// mit fuehrendem Punkt (also auch kein `.git`), Groessenlimit.
///
/// # Errors
///
/// Liefert Fehler von [`oeffne_wurzel_sicher`], bei unzulaessigem Pfad oder
/// bei I/O-Fehlern waehrend des Lesens.
pub fn ordner_lies_datei(
    wurzel: &Path,
    relativ: &Path,
    max_bytes: u64,
) -> Result<LeseErgebnis, ArbeitskopieFehler> {
    let fd = oeffne_wurzel_sicher(wurzel)?;
    lies_aus_schicht(
        Schicht {
            oben: None,
            basis: Some(fd),
        },
        relativ,
        max_bytes,
    )
}

/// Listet `.html`/`.htm`-Dateien eines einfachen echten Ordners (Tiefe bis
/// `max_tiefe`, hoechstens `max_anzahl`, `index.html` zuerst). Folgt keinen
/// Symlinks, ueberspringt Punkt-Eintraege und bricht nach einer festen Zahl
/// besuchter Eintraege ab (Teilergebnis).
///
/// # Errors
///
/// Liefert Fehler von [`oeffne_wurzel_sicher`] oder bei I/O-Fehlern waehrend
/// des Durchlaufs.
pub fn ordner_liste_html(
    wurzel: &Path,
    max_tiefe: usize,
    max_anzahl: usize,
) -> Result<Vec<String>, ArbeitskopieFehler> {
    let fd = oeffne_wurzel_sicher(wurzel)?;
    liste_aus_schicht(
        &Schicht {
            oben: None,
            basis: Some(fd),
        },
        max_tiefe,
        max_anzahl,
    )
}
