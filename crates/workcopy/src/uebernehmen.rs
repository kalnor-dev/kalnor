//! Uebernehmen und Verwerfen der Aenderungen.
//!
//! Alle Zugriffe auf `basis` und `oben` laufen ueber Verzeichnis-Deskriptoren
//! (siehe [`crate::fd`]). Uebernehmen prueft zuerst alles und aendert erst
//! danach.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, fchmod, fremovexattr, fstat, mkdirat, renameat, unlinkat,
};
use rustix::io::Errno;
use serde::Serialize;

use crate::aenderungen::{
    AenderungsRoh, Art, Eintrag, MAX_EINTRAEGE, Typ, ermittle, im_arbeitsbaum,
};
use crate::arbeitskopie::{Arbeitskopie, hunk_basis_hashes};
use crate::diff::{
    DIFF_MAX_BYTES, DiffErgebnis, Hunk, anwenden_geprueft, diff, ergebnis_endet_mit_umbruch,
};
use crate::fd::{
    Knoten, MAX_DATEIGROESSE, hash_datei, io_fehler, klassifiziere, kopiere_mit_hash, leere_ordner,
    lies_begrenzt, loesche_eintrag, lstat, oeffne_eltern, oeffne_kette, oeffne_ordner,
    oeffne_unter, oeffne_wurzel, sha256_bytes, weich,
};
use crate::fehler::{ArbeitskopieFehler, io};
use crate::meta::{DateiStempel, jetzt_nanos};
use crate::rueckgaengig::{self, Sicherung, oben_beiseite, oben_stand_hash, rueck_ordner_loeschen};
use crate::stand::pfad_ignoriert;

/// Auswahl fuer selektives Uebernehmen (Partial Apply).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UebernahmeAuswahl {
    /// Vollstaendig zu uebernehmende relative Dateipfade.
    pub dateien: Vec<String>,
    /// Gezielt zu uebernehmende 0-basierte Hunk-Indizes je relativem Dateipfad.
    pub hunks: BTreeMap<String, Vec<usize>>,
}

impl UebernahmeAuswahl {
    /// Ob keine Datei und kein Hunk ausgewaehlt ist.
    #[must_use]
    pub fn ist_leer(&self) -> bool {
        self.dateien.is_empty() && self.hunks.is_empty()
    }
}

/// Bericht einer erfolgreichen Uebernahme.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UebernahmeBericht {
    /// Uebernommene neue Dateien.
    #[serde(rename = "new")]
    pub neu: usize,
    /// Uebernommene geaenderte Dateien.
    #[serde(rename = "changed")]
    pub geaendert: usize,
    /// Uebernommene Loeschungen (Dateien, Symlinks, Ordner je als ein Eintrag).
    #[serde(rename = "deleted")]
    pub geloescht: usize,
    /// Geschriebene Bytes (nur Dateiinhalte).
    pub bytes: u64,
    /// Uebersprungene gesperrte Eintraege.
    #[serde(rename = "blocked_skipped")]
    pub gesperrt_uebersprungen: usize,
    /// Uebersprungene ignorierte Eintraege.
    #[serde(rename = "ignored_skipped")]
    pub ignoriert_uebersprungen: usize,
    /// Ueberschriebene Konflikte.
    #[serde(rename = "conflicts_overridden")]
    pub konflikte_ueberschrieben: usize,
    /// Die uebernommenen Dateien samt Art und Groesse (Pfad-sortiert, Loeschungen zuerst).
    #[serde(rename = "entries")]
    pub eintraege: Vec<UebernahmeDatei>,
    /// Ob die Uebernahme per `rueckgaengig` zurueckgenommen werden kann.
    #[serde(rename = "undo_available")]
    pub rueckgaengig_moeglich: bool,
    /// Grund, warum sie es nicht kann.
    #[serde(rename = "undo_reason")]
    pub rueckgaengig_grund: Option<String>,
    /// Ob nach der Uebernahme noch offene, uebernehmbare Aenderungen verbleiben.
    #[serde(rename = "partial")]
    pub teilweise: bool,
    /// Anzahl der noch offenen, uebernehmbaren Eintraege in der Arbeitskopie.
    #[serde(rename = "remaining")]
    pub verbleibend: usize,
}

/// Eine uebernommene Datei.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UebernahmeDatei {
    /// Relativer Pfad mit `/` als Trenner.
    #[serde(rename = "path")]
    pub pfad: String,
    /// Art der Aenderung.
    #[serde(rename = "kind")]
    pub art: Art,
    /// Groesse in Bytes (0 bei Loeschungen).
    #[serde(rename = "size")]
    pub groesse: u64,
}

pub(crate) fn komponenten(pfad: &str) -> Result<Vec<OsString>, ArbeitskopieFehler> {
    if pfad.bytes().any(|b| b == 0) {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "ungültiger relativer Pfad beim Übernehmen (NUL-Zeichen): {pfad}"
        )));
    }
    let teile: Vec<OsString> = pfad.split('/').map(OsString::from).collect();
    if teile
        .iter()
        .any(|teil| teil.is_empty() || teil == "." || teil == "..")
    {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "ungültiger relativer Pfad beim Übernehmen: {pfad}"
        )));
    }
    Ok(teile)
}

fn validiere_auswahl_pfad(pfad: &str) -> Result<Vec<OsString>, ArbeitskopieFehler> {
    let teile = komponenten(pfad)?;
    if teile.iter().any(|teil| teil == ".git") {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Pfad enthält einen .git-Bestandteil und ist nicht übernehmbar: {pfad}"
        )));
    }
    Ok(teile)
}

/// Vorbereiteter Plan fuer eine Teil-Hunk-Uebernahme einer einzelnen Textdatei.
struct HunkPlan<'a> {
    eintrag: &'a Eintrag,
    patched: String,
    alt_mode: u32,
    alt_sha256: String,
    oben_sha256: String,
    oben_entfernen: bool,
}

fn lies_text_seite(
    wurzel: BorrowedFd<'_>,
    komp: &[OsString],
    pfad: &str,
) -> Result<(Vec<u8>, u32, String), ArbeitskopieFehler> {
    let fd = oeffne_kette(wurzel, komp, OFlags::RDONLY | OFlags::NONBLOCK).map_err(io_fehler)?;
    let st = fstat(&fd).map_err(io_fehler)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Hunk-Auswahl ist nur für reguläre Textdateien möglich: {pfad}"
        )));
    }
    if st.st_size as u64 > DIFF_MAX_BYTES as u64 {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Datei ist zu groß für Hunk-Auswahl: {pfad}"
        )));
    }
    let mode = st.st_mode & 0o777;
    let (bytes, zu_gross) = lies_begrenzt(File::from(fd), DIFF_MAX_BYTES as u64).map_err(io)?;
    if zu_gross {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Datei ist zu groß für Hunk-Auswahl: {pfad}"
        )));
    }
    let hash = sha256_bytes(&bytes);
    Ok((bytes, mode, hash))
}

fn bereite_hunk_plan<'a>(
    arbeitskopie: &Arbeitskopie,
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    eintrag: &'a Eintrag,
    indizes: &[usize],
) -> Result<HunkPlan<'a>, ArbeitskopieFehler> {
    let pfad = &eintrag.pfad;
    let komp = validiere_auswahl_pfad(pfad)?;
    if pfad_ignoriert(
        arbeitskopie.basis(),
        im_arbeitsbaum(arbeitskopie.basis())?,
        basis,
        &komp,
    )? {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "{pfad} ist im Ausgangsstand ignoriert und für Hunk-Auswahl nicht verfügbar"
        )));
    }
    let (alt_bytes, alt_mode, alt_sha256) = lies_text_seite(basis, &komp, pfad)?;
    let (neu_bytes, oben_mode, oben_sha256) = lies_text_seite(oben, &komp, pfad)?;
    let alle_hunks = match diff(&alt_bytes, &neu_bytes) {
        DiffErgebnis::Hunks(hunks) => hunks,
        DiffErgebnis::Binaer => {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Hunk-Auswahl ist für Binärdateien nicht möglich: {pfad}"
            )));
        }
        DiffErgebnis::ZuGross => {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Datei ist zu groß für Hunk-Auswahl: {pfad}"
            )));
        }
    };
    if alle_hunks.is_empty() {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Datei hat keine Text-Hunks (z. B. nur Rechte- oder Zeilenende-Änderung): {pfad}"
        )));
    }
    let mut gewaehlt: Vec<Hunk> = Vec::with_capacity(indizes.len());
    for &idx in indizes {
        let Some(hunk) = alle_hunks.get(idx) else {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "unbekannter Hunk-Index {idx} für {pfad} (vorhanden: 0..{})",
                alle_hunks.len()
            )));
        };
        gewaehlt.push(hunk.clone());
    }
    let alt_text = std::str::from_utf8(&alt_bytes).map_err(|_| {
        ArbeitskopieFehler::Bedienung(format!(
            "Hunk-Auswahl ist für Binärdateien nicht möglich: {pfad}"
        ))
    })?;
    let neu_text = std::str::from_utf8(&neu_bytes).map_err(|_| {
        ArbeitskopieFehler::Bedienung(format!(
            "Hunk-Auswahl ist für Binärdateien nicht möglich: {pfad}"
        ))
    })?;
    let endet_mit_umbruch = ergebnis_endet_mit_umbruch(alt_text, neu_text, &alle_hunks, indizes);
    let patched = anwenden_geprueft(alt_text, &gewaehlt, endet_mit_umbruch).map_err(|grund| {
        ArbeitskopieFehler::Bedienung(format!("Hunk-Anwendung für {pfad} gescheitert: {grund}"))
    })?;
    let oben_entfernen = patched.as_bytes() == neu_bytes.as_slice() && alt_mode == oben_mode;
    Ok(HunkPlan {
        eintrag,
        patched,
        alt_mode,
        alt_sha256,
        oben_sha256,
        oben_entfernen,
    })
}

/// Prueft die Elternkette eines Ziels in der Basis: kein Symlink im Weg. Eine
/// Datei im Weg ist nur erlaubt, wenn ihr Pfad in `geloescht` steht.
fn pruefe_eltern(
    basis: BorrowedFd<'_>,
    komp: &[OsString],
    geloescht: &BTreeSet<&str>,
) -> Result<(), ArbeitskopieFehler> {
    let mut aktuell: Option<std::os::fd::OwnedFd> = None;
    let vorn = &komp[..komp.len().saturating_sub(1)];
    for (index, name) in vorn.iter().enumerate() {
        let fd = aktuell.as_ref().map_or(basis, AsFd::as_fd);
        let Some(st) = lstat(fd, name).map_err(io_fehler)? else {
            return Ok(());
        };
        let teilpfad = || {
            komp[..=index]
                .iter()
                .map(|teil| teil.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        };
        match klassifiziere(&st) {
            Knoten::Ordner => match oeffne_ordner(fd, name) {
                Ok(kind) => aktuell = Some(kind),
                Err(fehler) if weich(fehler) => {
                    return Err(ArbeitskopieFehler::SymlinkImZielpfad(PathBuf::from(
                        teilpfad(),
                    )));
                }
                Err(fehler) => return Err(io_fehler(fehler)),
            },
            Knoten::Symlink => {
                return Err(ArbeitskopieFehler::SymlinkImZielpfad(PathBuf::from(
                    teilpfad(),
                )));
            }
            _ => {
                if geloescht.contains(teilpfad().as_str()) {
                    return Ok(());
                }
                return Err(ArbeitskopieFehler::Bedienung(format!(
                    "Ziel blockiert: {} ist kein Ordner",
                    teilpfad()
                )));
            }
        }
    }
    Ok(())
}

/// Vollstaendige Vorpruefung eines Eintrags, ohne etwas zu aendern.
fn pruefe_eintrag(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    eintrag: &Eintrag,
    geloescht: &BTreeSet<&str>,
) -> Result<(), ArbeitskopieFehler> {
    let komp = komponenten(&eintrag.pfad)?;
    pruefe_eltern(basis, &komp, geloescht)?;
    if eintrag.art == Art::Geloescht {
        return Ok(());
    }
    // Quelle: lesbar, regulaer, nicht zu gross.
    let quelle = oeffne_kette(oben, &komp, OFlags::RDONLY | OFlags::NONBLOCK).map_err(io_fehler)?;
    let st = fstat(&quelle).map_err(io_fehler)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Quelle ist keine reguläre Datei: {}",
            eintrag.pfad
        )));
    }
    if st.st_size as u64 > MAX_DATEIGROESSE {
        return Err(ArbeitskopieFehler::Grenze(format!(
            "Datei größer als 1 GiB: {}",
            eintrag.pfad
        )));
    }
    // Ziel: kein Symlink; ein Ordner nur, wenn er als ersetzt erfasst ist.
    if let Ok(eltern) = oeffne_eltern(basis, &komp)
        && let Some(letzter) = komp.last()
        && let Some(ziel) = lstat(eltern.as_fd(), letzter).map_err(io_fehler)?
    {
        match klassifiziere(&ziel) {
            Knoten::Symlink => {
                return Err(ArbeitskopieFehler::SymlinkImZielpfad(PathBuf::from(
                    &eintrag.pfad,
                )));
            }
            Knoten::Ordner if eintrag.dateien.is_none() => {
                return Err(ArbeitskopieFehler::Bedienung(format!(
                    "Ziel ist ein nicht erfasster Ordner: {}",
                    eintrag.pfad
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

type AuswahlErgebnis<'a> = (Vec<&'a Eintrag>, Vec<(&'a Eintrag, Vec<usize>)>);

fn auswahl_aufloesen<'a>(
    eintraege: &'a [Eintrag],
    auswahl: Option<&UebernahmeAuswahl>,
) -> Result<AuswahlErgebnis<'a>, ArbeitskopieFehler> {
    let Some(auswahl) = auswahl else {
        let voll: Vec<&Eintrag> = eintraege
            .iter()
            .filter(|eintrag| !eintrag.gesperrt && !eintrag.ignoriert)
            .collect();
        return Ok((voll, Vec::new()));
    };
    if auswahl.ist_leer() {
        return Err(ArbeitskopieFehler::Bedienung(
            "leere Auswahl beim selektiven Übernehmen".to_owned(),
        ));
    }
    let nach_pfad: BTreeMap<&str, &Eintrag> =
        eintraege.iter().map(|e| (e.pfad.as_str(), e)).collect();
    let mut datei_menge: BTreeSet<String> = BTreeSet::new();
    for pfad in &auswahl.dateien {
        validiere_auswahl_pfad(pfad)?;
        let eintrag = pruefe_auswahl_eintrag(&nach_pfad, pfad)?;
        let _ = eintrag;
        datei_menge.insert(pfad.clone());
    }
    let mut hunk_liste: Vec<(&Eintrag, Vec<usize>)> = Vec::new();
    for (pfad, indizes) in &auswahl.hunks {
        validiere_auswahl_pfad(pfad)?;
        if datei_menge.contains(pfad) {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Pfad sowohl als Datei als auch mit Hunks angegeben: {pfad}"
            )));
        }
        if indizes.is_empty() {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "keine Hunk-Indizes für {pfad} angegeben"
            )));
        }
        let eintrag = pruefe_auswahl_eintrag(&nach_pfad, pfad)?;
        if eintrag.typ != Typ::Datei || eintrag.dateien.is_some() {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Hunk-Auswahl ist nur für reguläre Textdateien möglich: {pfad}"
            )));
        }
        match eintrag.art {
            Art::Neu => {
                return Err(ArbeitskopieFehler::Bedienung(format!(
                    "Hunk-Auswahl ist für neue Dateien nicht möglich (Datei vollständig übernehmen): {pfad}"
                )));
            }
            Art::Geloescht => {
                return Err(ArbeitskopieFehler::Bedienung(format!(
                    "Hunk-Auswahl ist für gelöschte Dateien nicht möglich (Datei vollständig übernehmen): {pfad}"
                )));
            }
            Art::Geaendert => {}
        }
        let sortiert: BTreeSet<usize> = indizes.iter().copied().collect();
        hunk_liste.push((eintrag, sortiert.into_iter().collect()));
    }
    let voll: Vec<&Eintrag> = datei_menge
        .iter()
        .filter_map(|p| nach_pfad.get(p.as_str()).copied())
        .collect();
    Ok((voll, hunk_liste))
}

fn pruefe_auswahl_eintrag<'a>(
    nach_pfad: &BTreeMap<&str, &'a Eintrag>,
    pfad: &str,
) -> Result<&'a Eintrag, ArbeitskopieFehler> {
    let Some(&eintrag) = nach_pfad.get(pfad) else {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Pfad nicht in den offenen Änderungen: {pfad}"
        )));
    };
    if eintrag.gesperrt {
        let grund = eintrag.gesperrt_grund.as_deref().unwrap_or("gesperrt");
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Pfad ist gesperrt und nicht übernehmbar: {pfad} ({grund})"
        )));
    }
    if eintrag.ignoriert {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Pfad ist ignoriert und nicht übernehmbar: {pfad}"
        )));
    }
    Ok(eintrag)
}

fn pruefe_toctou_hunks(
    wurzel: &Path,
    basis: BorrowedFd<'_>,
    sicherung: &Sicherung,
    hunk_plaene: &[HunkPlan<'_>],
) -> Result<(), ArbeitskopieFehler> {
    if hunk_plaene.is_empty() {
        return Ok(());
    }
    let mut toctou_konflikte = Vec::new();
    match sicherung {
        Sicherung::Moeglich(liste) => {
            let gesichert: BTreeMap<&str, Option<&str>> = liste
                .iter()
                .map(|e| (e.pfad(), e.vorher_sha256()))
                .collect();
            for plan in hunk_plaene {
                if gesichert.get(plan.eintrag.pfad.as_str()).copied().flatten()
                    != Some(plan.alt_sha256.as_str())
                {
                    toctou_konflikte.push(plan.eintrag.pfad.clone());
                }
            }
        }
        Sicherung::Unmoeglich(_) => {
            for plan in hunk_plaene {
                let komp = komponenten(&plan.eintrag.pfad)?;
                let aktuell_ok = match oeffne_kette(basis, &komp, OFlags::RDONLY | OFlags::NONBLOCK)
                {
                    Ok(fd) => {
                        let mut datei = File::from(fd);
                        matches!(hash_datei(&mut datei), Ok((_, h)) if h == plan.alt_sha256)
                    }
                    Err(_) => false,
                };
                if !aktuell_ok {
                    toctou_konflikte.push(plan.eintrag.pfad.clone());
                }
            }
        }
    }
    if !toctou_konflikte.is_empty() {
        let _ = rueck_ordner_loeschen(wurzel);
        return Err(ArbeitskopieFehler::Konflikte(toctou_konflikte));
    }
    Ok(())
}

struct GeschriebeneUebernahme {
    bericht: UebernahmeBericht,
    stempel: BTreeMap<String, DateiStempel>,
    modi: BTreeMap<String, u32>,
    loesch_pfade: Vec<String>,
}

fn loeschungen_anwenden<'a>(
    basis: BorrowedFd<'_>,
    voll_eintraege: &[&'a Eintrag],
) -> Result<Vec<&'a Eintrag>, ArbeitskopieFehler> {
    let mut loeschungen: Vec<&Eintrag> = voll_eintraege
        .iter()
        .copied()
        .filter(|eintrag| eintrag.art == Art::Geloescht)
        .collect();
    loeschungen.sort_by_key(|eintrag| std::cmp::Reverse(eintrag.pfad.split('/').count()));
    for eintrag in &loeschungen {
        let komp = komponenten(&eintrag.pfad)?;
        let Some(letzter) = komp.last() else {
            continue;
        };
        match oeffne_eltern(basis, &komp) {
            Ok(eltern) if eintrag.typ == Typ::Ordner => loesche_eintrag(eltern.as_fd(), letzter)?,
            Ok(eltern) => unlinkat(&eltern, letzter, AtFlags::empty()).map_err(io_fehler)?,
            Err(fehler) if weich(fehler) => {}
            Err(fehler) => return Err(io_fehler(fehler)),
        }
    }
    Ok(loeschungen)
}

fn schreibe_uebernahme(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    roh: &AenderungsRoh,
    voll_eintraege: &[&Eintrag],
    hunk_plaene: &[HunkPlan<'_>],
    konflikte_anzahl: usize,
) -> Result<GeschriebeneUebernahme, ArbeitskopieFehler> {
    let loeschungen = loeschungen_anwenden(basis, voll_eintraege)?;

    let mut schreibende: Vec<&Eintrag> = voll_eintraege
        .iter()
        .copied()
        .filter(|eintrag| eintrag.art != Art::Geloescht)
        .collect();
    schreibende.sort_by(|a, b| a.pfad.cmp(&b.pfad));

    let mut bericht = UebernahmeBericht {
        geloescht: loeschungen.len(),
        gesperrt_uebersprungen: roh.eintraege.iter().filter(|e| e.gesperrt).count(),
        ignoriert_uebersprungen: roh
            .eintraege
            .iter()
            .filter(|e| e.ignoriert && !e.gesperrt)
            .count(),
        konflikte_ueberschrieben: konflikte_anzahl,
        eintraege: loeschungen
            .iter()
            .map(|eintrag| UebernahmeDatei {
                pfad: eintrag.pfad.clone(),
                art: Art::Geloescht,
                groesse: 0,
            })
            .collect(),
        ..UebernahmeBericht::default()
    };
    let mut stempel: BTreeMap<String, DateiStempel> = BTreeMap::new();
    let mut modi: BTreeMap<String, u32> = BTreeMap::new();
    for eintrag in &schreibende {
        let komp = komponenten(&eintrag.pfad)?;
        let (bytes, hash, modus) = schreibe_datei(oben, basis, &komp, eintrag)?;
        modi.insert(eintrag.pfad.clone(), modus);
        bericht.bytes += bytes;
        bericht.eintraege.push(UebernahmeDatei {
            pfad: eintrag.pfad.clone(),
            art: eintrag.art,
            groesse: bytes,
        });
        stempel.insert(
            eintrag.pfad.clone(),
            DateiStempel {
                groesse: bytes,
                sha256: hash,
            },
        );
        if eintrag.art == Art::Neu {
            bericht.neu += 1;
        } else {
            bericht.geaendert += 1;
        }
    }
    for plan in hunk_plaene {
        let komp = komponenten(&plan.eintrag.pfad)?;
        let mut quelle = plan.patched.as_bytes();
        let (bytes, hash) = schreibe_quelle(
            &mut quelle,
            plan.alt_mode,
            basis,
            &komp,
            &plan.eintrag.pfad,
            Schreibziel::Datei,
        )?;
        modi.insert(plan.eintrag.pfad.clone(), plan.alt_mode);
        bericht.bytes += bytes;
        bericht.eintraege.push(UebernahmeDatei {
            pfad: plan.eintrag.pfad.clone(),
            art: Art::Geaendert,
            groesse: bytes,
        });
        stempel.insert(
            plan.eintrag.pfad.clone(),
            DateiStempel {
                groesse: bytes,
                sha256: hash,
            },
        );
        bericht.geaendert += 1;
    }
    let loesch_anzahl = loeschungen.len();
    bericht.eintraege[loesch_anzahl..].sort_by(|a, b| a.pfad.cmp(&b.pfad));
    let loesch_pfade = loeschungen.iter().map(|e| e.pfad.clone()).collect();
    Ok(GeschriebeneUebernahme {
        bericht,
        stempel,
        modi,
        loesch_pfade,
    })
}

fn vorpruefen_und_plaene<'a>(
    arbeitskopie: &Arbeitskopie,
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    voll_eintraege: &[&'a Eintrag],
    hunk_auswahl: &[(&'a Eintrag, Vec<usize>)],
    freigabe: Option<&BTreeMap<String, String>>,
) -> Result<Vec<HunkPlan<'a>>, ArbeitskopieFehler> {
    let geloeschte: BTreeSet<&str> = voll_eintraege
        .iter()
        .filter(|eintrag| eintrag.art == Art::Geloescht)
        .map(|eintrag| eintrag.pfad.as_str())
        .collect();
    for eintrag in voll_eintraege {
        match eintrag.typ {
            Typ::Datei | Typ::Ordner => pruefe_eintrag(oben, basis, eintrag, &geloeschte)?,
            Typ::Symlink | Typ::Sonderdatei => {
                return Err(ArbeitskopieFehler::Bedienung(format!(
                    "Eintrag ist nicht übernehmbar: {}",
                    eintrag.pfad
                )));
            }
        }
    }
    let mut hunk_plaene: Vec<HunkPlan<'a>> = Vec::with_capacity(hunk_auswahl.len());
    for (eintrag, indizes) in hunk_auswahl {
        pruefe_eintrag(oben, basis, eintrag, &geloeschte)?;
        let plan = bereite_hunk_plan(arbeitskopie, oben, basis, eintrag, indizes)?;
        if let Some(hashes) = freigabe
            && hashes.get(&eintrag.pfad) != Some(&plan.alt_sha256)
        {
            return Err(ArbeitskopieFehler::StandAbweichend);
        }
        hunk_plaene.push(plan);
    }
    Ok(hunk_plaene)
}

fn pruefe_konflikte(
    alle_ausgewaehlt: &[&Eintrag],
    trotz_konflikt: bool,
) -> Result<usize, ArbeitskopieFehler> {
    let konflikte: Vec<String> = alle_ausgewaehlt
        .iter()
        .filter(|eintrag| eintrag.konflikt)
        .map(|eintrag| eintrag.pfad.clone())
        .collect();
    if !konflikte.is_empty() && !trotz_konflikt {
        return Err(ArbeitskopieFehler::Konflikte(konflikte));
    }
    Ok(konflikte.len())
}

pub(crate) fn uebernehmen(
    arbeitskopie: &mut Arbeitskopie,
    trotz_konflikt: bool,
    stand: Option<&str>,
    auswahl: Option<&UebernahmeAuswahl>,
) -> Result<UebernahmeBericht, ArbeitskopieFehler> {
    let _wache = arbeitskopie.sperren()?;
    let oben = oeffne_wurzel(arbeitskopie.oben(), true)?;
    let basis = oeffne_wurzel(arbeitskopie.basis(), false)?;
    let roh = ermittle(
        oben.as_fd(),
        basis.as_fd(),
        arbeitskopie.basis(),
        arbeitskopie.meta(),
    )?;

    let freigabe = if let Some(erwartet) = stand {
        let basis_hashes = hunk_basis_hashes(arbeitskopie.basis(), basis.as_fd(), &roh)?;
        if roh.stand(&basis_hashes)? != erwartet {
            return Err(ArbeitskopieFehler::StandAbweichend);
        }
        Some(basis_hashes)
    } else {
        None
    };

    let nicht_ignoriert = roh.eintraege.iter().filter(|e| !e.ignoriert).count();
    if nicht_ignoriert > MAX_EINTRAEGE {
        return Err(ArbeitskopieFehler::Abgeschnitten {
            eintraege: nicht_ignoriert,
        });
    }

    let (voll_eintraege, hunk_auswahl) = auswahl_aufloesen(&roh.eintraege, auswahl)?;
    let mut alle_ausgewaehlt: Vec<&Eintrag> =
        Vec::with_capacity(voll_eintraege.len() + hunk_auswahl.len());
    alle_ausgewaehlt.extend(voll_eintraege.iter().copied());
    alle_ausgewaehlt.extend(hunk_auswahl.iter().map(|(e, _)| *e));

    let konflikt_anzahl = pruefe_konflikte(&alle_ausgewaehlt, trotz_konflikt)?;

    let hunk_plaene = vorpruefen_und_plaene(
        arbeitskopie,
        oben.as_fd(),
        basis.as_fd(),
        &voll_eintraege,
        &hunk_auswahl,
        freigabe.as_ref(),
    )?;

    let sicherung = rueckgaengig::sichern(arbeitskopie.wurzel(), basis.as_fd(), &alle_ausgewaehlt)?;
    pruefe_toctou_hunks(
        arbeitskopie.wurzel(),
        basis.as_fd(),
        &sicherung,
        &hunk_plaene,
    )?;

    let GeschriebeneUebernahme {
        mut bericht,
        stempel,
        modi,
        loesch_pfade: geloescht_pfade,
    } = schreibe_uebernahme(
        oben.as_fd(),
        basis.as_fd(),
        &roh,
        &voll_eintraege,
        &hunk_plaene,
        konflikt_anzahl,
    )?;

    let oben_behalten = aufraeumen(oben.as_fd(), &roh, &voll_eintraege, &hunk_plaene, &stempel)?;
    let nachher_roh = ermittle(
        oben.as_fd(),
        basis.as_fd(),
        arbeitskopie.basis(),
        arbeitskopie.meta(),
    )?;
    let verbleibend = nachher_roh
        .eintraege
        .iter()
        .filter(|e| !e.ignoriert && !e.gesperrt)
        .count();
    let teilweise = verbleibend > 0;
    let oben_stand = if teilweise {
        Some(oben_stand_hash(&nachher_roh)?)
    } else {
        None
    };
    bericht.teilweise = teilweise;
    bericht.verbleibend = verbleibend;

    journal_und_stempel_speichern(
        arbeitskopie,
        sicherung,
        &mut bericht,
        stempel,
        &modi,
        teilweise,
        oben_stand,
        &oben_behalten,
        &geloescht_pfade,
    )?;
    Ok(bericht)
}

#[allow(clippy::too_many_arguments)]
fn journal_und_stempel_speichern(
    arbeitskopie: &mut Arbeitskopie,
    sicherung: Sicherung,
    bericht: &mut UebernahmeBericht,
    stempel: BTreeMap<String, DateiStempel>,
    modi: &BTreeMap<String, u32>,
    teilweise: bool,
    oben_stand: Option<String>,
    oben_behalten: &BTreeMap<String, String>,
    geloescht_pfade: &[String],
) -> Result<(), ArbeitskopieFehler> {
    match sicherung {
        Sicherung::Moeglich(liste) => {
            bericht.rueckgaengig_moeglich = rueckgaengig::journal_schreiben(
                arbeitskopie.wurzel(),
                arbeitskopie.basis(),
                liste,
                &stempel,
                modi,
                teilweise,
                oben_stand,
                oben_behalten,
            );
            if !bericht.rueckgaengig_moeglich {
                bericht.rueckgaengig_grund = Some("Sicherung nicht schreibbar".to_owned());
            }
        }
        Sicherung::Unmoeglich(grund) => bericht.rueckgaengig_grund = Some(grund),
    }
    if teilweise {
        arbeitskopie.teiluebernahme_vermerken(stempel, geloescht_pfade)
    } else {
        arbeitskopie.uebernahme_vermerken(jetzt_nanos(), stempel, geloescht_pfade)
    }
}

/// Legt die Elternordner im Ziel an (je Schritt `mkdirat` und `openat2`).
pub(crate) fn lege_eltern_an(
    basis: BorrowedFd<'_>,
    komp: &[OsString],
    pfad: &str,
) -> Result<std::os::fd::OwnedFd, ArbeitskopieFehler> {
    let vorn = &komp[..komp.len().saturating_sub(1)];
    let mut aktuell = crate::fd::dupliziere_ordner(basis)?;
    for name in vorn {
        let neu_angelegt = match mkdirat(&aktuell, name, Mode::from_raw_mode(0o755)) {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        aktuell = match oeffne_ordner(aktuell.as_fd(), name) {
            Ok(kind) => kind,
            Err(fehler) if weich(fehler) => {
                return Err(ArbeitskopieFehler::SymlinkImZielpfad(PathBuf::from(pfad)));
            }
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        if neu_angelegt {
            // Uebliche Ordnerrechte, unabhaengig von der umask des Prozesses
            // (der Hauptprozess laeuft mit 077 fuer seine eigenen Daten).
            fchmod(&aktuell, Mode::from_raw_mode(0o755)).map_err(io_fehler)?;
        }
    }
    Ok(aktuell)
}

/// Schreibt eine Datei ueber eine temporaere Datei im Zielordner und
/// `renameat`; liefert Groesse, SHA-256 und die rwx-Rechte der Quelle.
fn schreibe_datei(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    komp: &[OsString],
    eintrag: &Eintrag,
) -> Result<(u64, String, u32), ArbeitskopieFehler> {
    let pfad = &eintrag.pfad;
    let quelle_fd =
        oeffne_kette(oben, komp, OFlags::RDONLY | OFlags::NONBLOCK).map_err(io_fehler)?;
    let st = fstat(&quelle_fd).map_err(io_fehler)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "Quelle ist keine reguläre Datei: {pfad}"
        )));
    }
    let mode = st.st_mode & 0o777;
    let mut quelle = File::from(quelle_fd);
    let ziel = if eintrag.dateien.is_some() {
        Schreibziel::GepruefterOrdner
    } else {
        Schreibziel::Datei
    };
    let (bytes, hash) = schreibe_quelle(&mut quelle, mode, basis, komp, pfad, ziel)?;
    Ok((bytes, hash, mode))
}

/// Nur ein zuvor vollstaendig gepruefter Ordner darf rekursiv weichen.
/// Beim Undo muss die temporaere Datei vor dem Austausch zum Journal passen.
pub(crate) enum Schreibziel<'a> {
    Datei,
    GepruefterOrdner,
    Rueckgaengig { sha256: &'a str },
}

/// Schreibt den Inhalt von `quelle` mit den Rechten `mode` nach `komp` unter `basis`
/// (temporaere Datei im Zielordner, dann `renameat`). Liefert Groesse und SHA-256.
pub(crate) fn schreibe_quelle(
    quelle: &mut impl std::io::Read,
    mode: u32,
    basis: BorrowedFd<'_>,
    komp: &[OsString],
    pfad: &str,
    vorgabe: Schreibziel<'_>,
) -> Result<(u64, String), ArbeitskopieFehler> {
    let Some(name) = komp.last() else {
        return Err(ArbeitskopieFehler::Bedienung("leerer Pfad".to_owned()));
    };
    let eltern = lege_eltern_an(basis, komp, pfad)?;
    for lauf in 0..1000_u32 {
        let temporaer = OsString::from(format!(".kalnor-{lauf}.tmp"));
        if &temporaer == name {
            continue;
        }
        let fd = match oeffne_unter(
            eltern.as_fd(),
            &temporaer,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::from_raw_mode(0o600),
        ) {
            Ok(fd) => fd,
            Err(Errno::EXIST) => continue,
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        let mut ziel = File::from(fd);
        let ergebnis = kopiere_mit_hash(quelle, &mut ziel)
            .map_err(io)
            .and_then(|summe| {
                if let Schreibziel::Rueckgaengig { sha256 } = vorgabe
                    && summe.1 != sha256
                {
                    return Err(ArbeitskopieFehler::RueckgaengigKonflikte(vec![
                        pfad.to_owned(),
                    ]));
                }
                fchmod(&ziel, Mode::from_raw_mode(mode)).map_err(io_fehler)?;
                ziel.sync_all().map_err(io)?;
                if matches!(vorgabe, Schreibziel::GepruefterOrdner) {
                    loesche_eintrag(eltern.as_fd(), name)?;
                }
                Ok(summe)
            });
        drop(ziel);
        return match ergebnis {
            Ok(summe) => {
                if let Err(fehler) = renameat(&eltern, &temporaer, &eltern, name) {
                    let _ = unlinkat(&eltern, &temporaer, AtFlags::empty());
                    return Err(io_fehler(fehler));
                }
                Ok(summe)
            }
            Err(fehler) => {
                let _ = unlinkat(&eltern, &temporaer, AtFlags::empty());
                Err(fehler)
            }
        };
    }
    Err(ArbeitskopieFehler::Bedienung(
        "keine temporäre Datei anlegbar".to_owned(),
    ))
}

/// Entfernt vollstaendig uebernommene Eintraege aus `oben` und die opaque-Marken
/// vollstaendig uebernommener Ordner. Liefert fuer alle uebernommenen Pfade, deren
/// Datei in `oben` bewusst stehen blieb (Teil-Hunks oder Datei in einem weiterhin
/// opaken Ordner), den SHA-256 der Datei in `oben`.
fn aufraeumen(
    oben: BorrowedFd<'_>,
    roh: &crate::aenderungen::AenderungsRoh,
    voll_angewendet: &[&Eintrag],
    hunk_plaene: &[HunkPlan<'_>],
    stempel: &BTreeMap<String, DateiStempel>,
) -> Result<BTreeMap<String, String>, ArbeitskopieFehler> {
    let voll_geloescht: BTreeSet<&str> = voll_angewendet
        .iter()
        .filter(|e| e.art == Art::Geloescht)
        .map(|e| e.pfad.as_str())
        .collect();
    let uebersprungene_loeschungen: Vec<&str> = roh
        .eintraege
        .iter()
        .filter(|eintrag| {
            eintrag.art == Art::Geloescht
                && (eintrag.gesperrt
                    || eintrag.ignoriert
                    || !voll_geloescht.contains(eintrag.pfad.as_str()))
        })
        .map(|eintrag| eintrag.pfad.as_str())
        .collect();
    let mut behalten: BTreeSet<&str> = BTreeSet::new();
    for pfad in &uebersprungene_loeschungen {
        if let Some(ordner) = roh
            .opaque_ordner
            .iter()
            .filter(|ordner| ist_unter(pfad, &ordner.pfad))
            .max_by_key(|ordner| ordner.pfad.len())
        {
            behalten.insert(ordner.pfad.as_str());
        }
    }

    let in_behalten_opak = |pfad: &str| behalten.iter().any(|ordner| ist_unter(pfad, ordner));

    let mut oben_behalten: BTreeMap<String, String> = BTreeMap::new();
    for eintrag in voll_angewendet {
        if eintrag.art != Art::Geloescht && in_behalten_opak(&eintrag.pfad) {
            // Bleibt als identisches Copy-up in `oben`, damit der weiterhin opake
            // Elternordner die eben geschriebene Basisdatei nicht als geloescht meldet.
            if let Some(s) = stempel.get(&eintrag.pfad) {
                oben_behalten.insert(eintrag.pfad.clone(), s.sha256.clone());
            }
            continue;
        }
        let komp = komponenten(&eintrag.pfad)?;
        let Some(letzter) = komp.last() else {
            continue;
        };
        let eltern = match oeffne_eltern(oben, &komp) {
            Ok(eltern) => eltern,
            Err(fehler) if weich(fehler) => continue,
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        entferne_nicht_ordner(eltern.as_fd(), letzter)?;
    }

    for plan in hunk_plaene {
        if !plan.oben_entfernen || in_behalten_opak(&plan.eintrag.pfad) {
            oben_behalten.insert(plan.eintrag.pfad.clone(), plan.oben_sha256.clone());
            continue;
        }
        let komp = komponenten(&plan.eintrag.pfad)?;
        let Some(letzter) = komp.last() else {
            continue;
        };
        let eltern = match oeffne_eltern(oben, &komp) {
            Ok(eltern) => eltern,
            Err(fehler) if weich(fehler) => continue,
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        entferne_nicht_ordner(eltern.as_fd(), letzter)?;
    }

    for ordner in &roh.opaque_ordner {
        if behalten.contains(ordner.pfad.as_str()) {
            continue;
        }
        if let Ok(fd) = oeffne_kette(
            oben,
            &ordner.komponenten,
            OFlags::RDONLY | OFlags::DIRECTORY,
        ) {
            let _ = fremovexattr(&fd, "user.overlay.opaque");
        }
    }
    Ok(oben_behalten)
}

fn entferne_nicht_ordner(eltern: BorrowedFd<'_>, name: &OsStr) -> Result<(), ArbeitskopieFehler> {
    match lstat(eltern, name).map_err(io_fehler)? {
        Some(st) if klassifiziere(&st) != Knoten::Ordner => {
            unlinkat(eltern, name, AtFlags::empty()).map_err(io_fehler)
        }
        _ => Ok(()),
    }
}

fn ist_unter(pfad: &str, ordner: &str) -> bool {
    ordner.is_empty() || pfad.starts_with(&format!("{ordner}/"))
}

pub(crate) fn verwerfen(arbeitskopie: &Arbeitskopie) -> Result<usize, ArbeitskopieFehler> {
    let _wache = arbeitskopie.sperren()?;
    // Anzahl fuer die Rueckmeldung; scheitert die Ermittlung (z. B. bei zu
    // tiefen Baeumen), zaehlt stattdessen das Loeschen.
    let vorher = (|| -> Result<usize, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(arbeitskopie.oben(), true)?;
        let basis = oeffne_wurzel(arbeitskopie.basis(), false)?;
        let roh = ermittle(
            oben.as_fd(),
            basis.as_fd(),
            arbeitskopie.basis(),
            arbeitskopie.meta(),
        )?;
        Ok(roh.eintraege.len())
    })();
    // `oben` wird nicht geloescht, sondern beiseite gelegt (rueckholbar).
    oben_beiseite(arbeitskopie, vorher.as_ref().ok().copied().unwrap_or(0))?;
    let _ = fs::set_permissions(
        arbeitskopie.arbeit(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    );
    let fd = oeffne_wurzel(arbeitskopie.arbeit(), true)?;
    let anzahl = leere_ordner(fd.as_fd())?;
    fchmod(&fd, Mode::from_raw_mode(0o700)).map_err(io_fehler)?;
    Ok(vorher.unwrap_or(anzahl as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falscher_hash_verhindert_das_umbenennen_der_temporaeren_datei() {
        let basis = tempfile::tempdir().unwrap();
        let datei = basis.path().join("datei");
        fs::write(&datei, b"intakt").unwrap();
        let fd = oeffne_wurzel(basis.path(), true).unwrap();
        let fehler = schreibe_quelle(
            &mut b"falsch".as_slice(),
            0o600,
            fd.as_fd(),
            &[OsString::from("datei")],
            "datei",
            Schreibziel::Rueckgaengig {
                sha256: &sha256_bytes(b"anders"),
            },
        );
        assert!(matches!(
            fehler,
            Err(ArbeitskopieFehler::RueckgaengigKonflikte(_))
        ));
        assert_eq!(fs::read(datei).unwrap(), b"intakt");
        assert_eq!(fs::read_dir(basis.path()).unwrap().count(), 1);
    }
}
