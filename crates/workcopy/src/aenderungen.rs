//! Aenderungen zwischen `oben` und `basis` ermitteln (Host-Seite, ohne Mount).
//!
//! Beide Baeume werden ausschliesslich ueber Verzeichnis-Deskriptoren
//! durchlaufen (siehe [`crate::fd`]); `oben` gilt als boesartig.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use rustix::fs::{OFlags, Stat, fstat, readlinkat};

pub use crate::aenderungen_modell::{
    Aenderungen, Art, Eintrag, MAX_BESUCHT, MAX_EINTRAEGE, MAX_TIEFE, Rechte, Typ, Zusammenfassung,
    stand_hash,
};
pub(crate) use crate::aenderungen_modell::{Identitaet, stand_hash_mit};
use crate::fd::{
    Grenzen, Knoten, MAX_DATEIGROESSE, dupliziere_ordner, hash_datei, identitaet, inhalt_gleich,
    io_fehler, ist_opaque, juengste_nanos, klassifiziere, lies_namen, lstat, name_text,
    oeffne_kette, oeffne_ordner, oeffne_ordner_erzwungen, oeffne_regulaer, weich,
};
use crate::fehler::ArbeitskopieFehler;
use crate::meta::Meta;

/// Frist fuer die Git-Aufrufe.
const GIT_FRIST: Duration = Duration::from_secs(60);

const GRUND_SYMLINK: &str = "Symlinks werden nicht übernommen";
const GRUND_SYMLINK_WEG: &str = "Im echten Ordner liegt ein Symlink auf dem Weg";
const GRUND_SYMLINK_ZIEL: &str = "Im echten Ordner liegt an dieser Stelle ein Symlink";
const GRUND_GIT: &str = "Pfad enthält einen .git-Bestandteil";
const GRUND_GIT_UNTEN: &str = "Darunter liegt ein .git";
const GRUND_IGNORIERT_UNTEN: &str = "Darunter liegt ein ignorierter Pfad";
const GRUND_GESPERRT_UNTEN: &str = "Darunter liegt ein gesperrter Eintrag";
const GRUND_UTF8: &str = "Name ist kein gültiges UTF-8";
const GRUND_SONDER: &str = "Sonderdatei (FIFO, Socket oder Gerät)";
const GRUND_GROSS: &str = "Datei ist größer als 1 GiB";

/// Opaker Ordner in `oben`.
#[derive(Debug, Clone)]
pub(crate) struct OpakerOrdner {
    pub pfad: String,
    pub komponenten: Vec<OsString>,
}

/// Rohdaten der Ermittlung fuer die interne Weiterverarbeitung.
#[derive(Debug, Clone)]
pub(crate) struct AenderungsRoh {
    /// Ob die Ignorierregeln des Git-Arbeitsbaums gelten.
    pub git: bool,
    /// Alle Eintraege, deterministisch nach Pfad sortiert.
    pub eintraege: Vec<Eintrag>,
    /// Opake Ordner in `oben`.
    pub opaque_ordner: Vec<OpakerOrdner>,
    /// Identitaet (Inode, mtime, ctime) der Dateien in `oben` je Pfad; geht in
    /// den Stand ein, wird aber nie ausgeliefert.
    pub identitaeten: BTreeMap<String, Identitaet>,
}

impl AenderungsRoh {
    /// Freigabe bindet die obere Schicht und die Basis der auswaehlbaren Hunks.
    pub(crate) fn stand(
        &self,
        basis_hashes: &BTreeMap<String, String>,
    ) -> Result<String, ArbeitskopieFehler> {
        stand_hash_mit(&self.eintraege, &self.identitaeten, basis_hashes)
    }
}

enum BasisOrdner {
    /// Entsprechender Ordner der Basis.
    Da(OwnedFd),
    /// Nicht vorhanden.
    Fehlt,
    /// An der Stelle liegt eine Nicht-Ordner-Datei.
    Datei,
    /// An der Stelle (oder darueber) liegt ein Symlink.
    Symlink,
}

enum BasisKind {
    Nichts,
    Weg,
    Da(Stat, Knoten),
}

struct Ort {
    pfad: String,
    utf8: bool,
    git: bool,
}

#[derive(Default)]
struct BaumStats {
    dateien: u64,
    sperrgrund: Option<&'static str>,
    konflikt: bool,
    nachfahren: Vec<String>,
}

struct Lauf<'a> {
    meta: &'a Meta,
    grenzen: Grenzen,
    eintraege: BTreeMap<String, Eintrag>,
    /// Zusammengefasste Ordner haben nur einen Eintrag, aber jeder ihrer
    /// Nachfahren muss vor der rekursiven Entfernung durch die Ignorierpruefung.
    nachfahren: Vec<String>,
    opaque: Vec<OpakerOrdner>,
    identitaeten: BTreeMap<String, Identitaet>,
}

fn ort(komp: &[OsString]) -> Ort {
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
    let git = komp.iter().any(|teil| teil == ".git");
    Ort { pfad, utf8, git }
}

fn neuer_eintrag(pfad: &str, art: Art, typ: Typ, groesse: u64) -> Eintrag {
    Eintrag {
        pfad: pfad.to_owned(),
        art,
        typ,
        groesse,
        rechte: None,
        ignoriert: false,
        gesperrt: false,
        gesperrt_grund: None,
        konflikt: false,
        dateien: None,
    }
}

fn sperre(eintrag: &mut Eintrag, grund: &str) {
    if !eintrag.gesperrt {
        eintrag.gesperrt = true;
        eintrag.gesperrt_grund = Some(grund.to_owned());
    }
}

/// Ermittelt alle Aenderungen ohne Kuerzung.
pub(crate) fn ermittle(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    basis_pfad: &Path,
    meta: &Meta,
) -> Result<AenderungsRoh, ArbeitskopieFehler> {
    let mut lauf = Lauf {
        meta,
        grenzen: Grenzen::neu(MAX_BESUCHT),
        eintraege: BTreeMap::new(),
        nachfahren: Vec::new(),
        opaque: Vec::new(),
        identitaeten: BTreeMap::new(),
    };
    let basis_wurzel = BasisOrdner::Da(dupliziere_ordner(basis)?);
    lauf.ordner(oben, &basis_wurzel, &mut Vec::new(), 0)?;

    let Lauf {
        mut eintraege,
        nachfahren,
        opaque,
        identitaeten,
        ..
    } = lauf;
    let pruefen: Vec<String> = eintraege
        .values()
        .filter(|eintrag| !eintrag.gesperrt)
        .map(|eintrag| eintrag.pfad.clone())
        .chain(nachfahren)
        .collect();
    let git = im_arbeitsbaum(basis_pfad)?;
    let ignoriert = if git {
        git_ignorierte(basis_pfad, pruefen)?
    } else {
        feste_ignorierte(oben, basis, &pruefen, &eintraege)?
    };
    for (pfad, eintrag) in &mut eintraege {
        eintrag.ignoriert = ignoriert.contains(pfad);
        if eintrag.dateien.is_some() && !eintrag.ignoriert {
            let prefix = format!("{pfad}/");
            if ignoriert
                .range(prefix.clone()..)
                .next()
                .is_some_and(|p| p.starts_with(&prefix))
            {
                sperre(eintrag, GRUND_IGNORIERT_UNTEN);
            }
        }
    }
    Ok(AenderungsRoh {
        git,
        eintraege: eintraege.into_values().collect(),
        opaque_ordner: opaque,
        identitaeten,
    })
}

impl Lauf<'_> {
    fn referenz(&self) -> i64 {
        self.meta.letzte_uebernahme.unwrap_or(self.meta.erstellt)
    }

    fn einfuegen(&mut self, mut eintrag: Eintrag, ort: &Ort) {
        if !ort.utf8 {
            sperre(&mut eintrag, GRUND_UTF8);
        }
        if ort.git {
            sperre(&mut eintrag, GRUND_GIT);
        }
        self.eintraege.insert(eintrag.pfad.clone(), eintrag);
    }

    fn ordner(
        &mut self,
        oben: BorrowedFd<'_>,
        basis: &BasisOrdner,
        komp: &mut Vec<OsString>,
        tiefe: usize,
    ) -> Result<(), ArbeitskopieFehler> {
        if tiefe > MAX_TIEFE {
            return Err(ArbeitskopieFehler::Grenze(format!(
                "Verzeichnistiefe über {MAX_TIEFE} Ebenen"
            )));
        }
        let opak = ist_opaque(oben);
        if opak {
            self.opaque.push(OpakerOrdner {
                pfad: ort(komp).pfad,
                komponenten: komp.clone(),
            });
        }
        let namen = lies_namen(oben, &mut self.grenzen)?;
        let sammle = opak && matches!(basis, BasisOrdner::Da(_));
        let mut gesehen: HashSet<OsString> = HashSet::new();
        for name in namen {
            if sammle {
                gesehen.insert(name.clone());
            }
            komp.push(name.clone());
            let ergebnis = self.kind(oben, basis, &name, komp, tiefe);
            komp.pop();
            ergebnis?;
        }
        if sammle && let BasisOrdner::Da(basis_fd) = basis {
            for name in lies_namen(basis_fd.as_fd(), &mut self.grenzen)? {
                if gesehen.contains(&name) {
                    continue;
                }
                komp.push(name.clone());
                let ergebnis = self.basis_loeschung(basis_fd.as_fd(), &name, komp, tiefe);
                komp.pop();
                ergebnis?;
            }
        }
        Ok(())
    }

    fn basis_kind(basis: &BasisOrdner, name: &OsStr) -> Result<BasisKind, ArbeitskopieFehler> {
        match basis {
            BasisOrdner::Da(fd) => match lstat(fd.as_fd(), name).map_err(io_fehler)? {
                None => Ok(BasisKind::Nichts),
                Some(st) => {
                    let knoten = klassifiziere(&st);
                    Ok(BasisKind::Da(st, knoten))
                }
            },
            BasisOrdner::Fehlt | BasisOrdner::Datei => Ok(BasisKind::Nichts),
            BasisOrdner::Symlink => Ok(BasisKind::Weg),
        }
    }

    fn kind(
        &mut self,
        oben: BorrowedFd<'_>,
        basis: &BasisOrdner,
        name: &OsStr,
        komp: &mut Vec<OsString>,
        tiefe: usize,
    ) -> Result<(), ArbeitskopieFehler> {
        let Some(st) = lstat(oben, name).map_err(io_fehler)? else {
            return Ok(());
        };
        let knoten = klassifiziere(&st);
        let ort = ort(komp);
        let basis_kind = Self::basis_kind(basis, name)?;
        let basis_fd = match basis {
            BasisOrdner::Da(fd) => Some(fd.as_fd()),
            _ => None,
        };
        match knoten {
            Knoten::Ordner => self.ordner_kind(oben, basis_fd, basis_kind, name, &ort, komp, tiefe),
            Knoten::Whiteout => {
                match basis_kind {
                    BasisKind::Nichts => {}
                    BasisKind::Weg => {
                        let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geloescht, Typ::Datei, 0);
                        sperre(&mut eintrag, GRUND_SYMLINK_WEG);
                        self.einfuegen(eintrag, &ort);
                    }
                    BasisKind::Da(bst, bknoten) => {
                        let Some(basis_fd) = basis_fd else {
                            return Ok(());
                        };
                        self.loesch_eintrag(basis_fd, name, &bst, bknoten, &ort, komp, tiefe)?;
                    }
                }
                Ok(())
            }
            Knoten::Datei => {
                self.datei_kind(oben, basis_fd, basis_kind, name, &st, &ort, komp, tiefe)
            }
            Knoten::Symlink => {
                let art = match &basis_kind {
                    BasisKind::Da(_, Knoten::Symlink) => {
                        let gleich = match basis_fd {
                            Some(basis_fd) => {
                                let alt = readlinkat(basis_fd, name, Vec::new());
                                let neu = readlinkat(oben, name, Vec::new());
                                matches!((alt, neu), (Ok(a), Ok(n)) if a == n)
                            }
                            None => false,
                        };
                        if gleich {
                            return Ok(());
                        }
                        Art::Geaendert
                    }
                    BasisKind::Da(..) => Art::Geaendert,
                    BasisKind::Nichts | BasisKind::Weg => Art::Neu,
                };
                let mut eintrag = neuer_eintrag(&ort.pfad, art, Typ::Symlink, 0);
                sperre(&mut eintrag, GRUND_SYMLINK);
                self.einfuegen(eintrag, &ort);
                Ok(())
            }
            Knoten::Sonder => {
                let art = match basis_kind {
                    BasisKind::Da(..) => Art::Geaendert,
                    _ => Art::Neu,
                };
                let mut eintrag = neuer_eintrag(&ort.pfad, art, Typ::Sonderdatei, 0);
                sperre(&mut eintrag, GRUND_SONDER);
                self.einfuegen(eintrag, &ort);
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ordner_kind(
        &mut self,
        oben: BorrowedFd<'_>,
        basis_fd: Option<BorrowedFd<'_>>,
        basis_kind: BasisKind,
        name: &OsStr,
        ort: &Ort,
        komp: &mut Vec<OsString>,
        tiefe: usize,
    ) -> Result<(), ArbeitskopieFehler> {
        let naechste = match basis_kind {
            BasisKind::Weg => BasisOrdner::Symlink,
            BasisKind::Nichts => BasisOrdner::Fehlt,
            BasisKind::Da(_, Knoten::Ordner) => match basis_fd {
                Some(basis_fd) => match oeffne_ordner(basis_fd, name) {
                    Ok(fd) => BasisOrdner::Da(fd),
                    Err(fehler) if weich(fehler) => BasisOrdner::Symlink,
                    Err(fehler) => return Err(io_fehler(fehler)),
                },
                None => BasisOrdner::Fehlt,
            },
            BasisKind::Da(_, Knoten::Symlink) => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geaendert, Typ::Ordner, 0);
                sperre(&mut eintrag, GRUND_SYMLINK_ZIEL);
                self.einfuegen(eintrag, ort);
                BasisOrdner::Symlink
            }
            BasisKind::Da(bst, _) => {
                // Datei oder Sonderdatei der Basis wird durch einen Ordner ersetzt.
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geloescht, Typ::Datei, 0);
                if let Some(basis_fd) = basis_fd {
                    eintrag.konflikt = self.konflikt_datei(basis_fd, name, &bst, &ort.pfad);
                }
                self.einfuegen(eintrag, ort);
                BasisOrdner::Datei
            }
        };
        // Ordner ohne Rechte (Modus 000) werden ueber den Deskriptor wieder
        // betretbar gemacht, wie beim Verwerfen; sonst scheiterte das Ermitteln.
        let kind = match oeffne_ordner_erzwungen(oben, name) {
            Ok(fd) => fd,
            Err(fehler) if weich(fehler) => return Ok(()),
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        self.ordner(kind.as_fd(), &naechste, komp, tiefe + 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn datei_kind(
        &mut self,
        oben: BorrowedFd<'_>,
        basis_fd: Option<BorrowedFd<'_>>,
        basis_kind: BasisKind,
        name: &OsStr,
        st: &Stat,
        ort: &Ort,
        komp: &mut Vec<OsString>,
        tiefe: usize,
    ) -> Result<(), ArbeitskopieFehler> {
        let groesse = st.st_size as u64;
        // Identitaet ueber fstat des geoeffneten Deskriptors; nicht oeffenbare
        // Dateien (z. B. Modus 000) fallen auf den lstat-Stand zurueck.
        let ident = match oeffne_regulaer(oben, name) {
            Ok(Some((_, offen))) => identitaet(&offen),
            _ => identitaet(st),
        };
        self.identitaeten.insert(ort.pfad.clone(), ident);
        let alt_rechte = match &basis_kind {
            BasisKind::Da(bst, _) => Some(bst.st_mode & 0o777),
            _ => None,
        };
        let mut eintrag = match basis_kind {
            BasisKind::Nichts => neuer_eintrag(&ort.pfad, Art::Neu, Typ::Datei, groesse),
            BasisKind::Weg => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Neu, Typ::Datei, groesse);
                sperre(&mut eintrag, GRUND_SYMLINK_WEG);
                eintrag
            }
            BasisKind::Da(bst, Knoten::Datei) => {
                let Some(basis_fd) = basis_fd else {
                    return Ok(());
                };
                let rechte_gleich = (bst.st_mode & 0o777) == (st.st_mode & 0o777);
                if rechte_gleich && datei_gleich(oben, basis_fd, name, st, &bst)? {
                    // Reines Copy-up: kein Eintrag.
                    return Ok(());
                }
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geaendert, Typ::Datei, groesse);
                eintrag.konflikt = self.konflikt_datei(basis_fd, name, &bst, &ort.pfad);
                eintrag
            }
            BasisKind::Da(_, Knoten::Symlink) => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geaendert, Typ::Datei, groesse);
                sperre(&mut eintrag, GRUND_SYMLINK_ZIEL);
                eintrag
            }
            BasisKind::Da(_, Knoten::Ordner) => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geaendert, Typ::Datei, groesse);
                if let Some(basis_fd) = basis_fd {
                    match oeffne_ordner(basis_fd, name) {
                        Ok(kind) => {
                            self.erfasse_ordner(kind.as_fd(), komp, tiefe + 1, &mut eintrag)?;
                        }
                        Err(fehler) if weich(fehler) => sperre(&mut eintrag, GRUND_SYMLINK_ZIEL),
                        Err(fehler) => return Err(io_fehler(fehler)),
                    }
                }
                eintrag
            }
            BasisKind::Da(bst, _) => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geaendert, Typ::Datei, groesse);
                if let Some(basis_fd) = basis_fd {
                    eintrag.konflikt = self.konflikt_datei(basis_fd, name, &bst, &ort.pfad);
                }
                eintrag
            }
        };
        let neu_rechte = st.st_mode & 0o777;
        if alt_rechte.is_some_and(|alt| alt != neu_rechte)
            || (alt_rechte.is_none() && neu_rechte & 0o111 != 0)
        {
            eintrag.rechte = Some(Rechte {
                alt: alt_rechte.map(|alt| format!("{alt:o}")),
                neu: format!("{neu_rechte:o}"),
            });
        }
        if groesse > MAX_DATEIGROESSE {
            sperre(&mut eintrag, GRUND_GROSS);
        }
        self.einfuegen(eintrag, ort);
        Ok(())
    }

    /// Eintrag fuer ein in der Basis geloeschtes Objekt (Whiteout oder
    /// fehlendes Kind eines opaken Ordners).
    #[allow(clippy::too_many_arguments)]
    fn loesch_eintrag(
        &mut self,
        basis_fd: BorrowedFd<'_>,
        name: &OsStr,
        bst: &Stat,
        bknoten: Knoten,
        ort: &Ort,
        komp: &mut Vec<OsString>,
        tiefe: usize,
    ) -> Result<(), ArbeitskopieFehler> {
        match bknoten {
            Knoten::Ordner => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geloescht, Typ::Ordner, 0);
                match oeffne_ordner(basis_fd, name) {
                    Ok(kind) => {
                        self.erfasse_ordner(kind.as_fd(), komp, tiefe + 1, &mut eintrag)?;
                    }
                    Err(fehler) if weich(fehler) => sperre(&mut eintrag, GRUND_SYMLINK_ZIEL),
                    Err(fehler) => return Err(io_fehler(fehler)),
                }
                self.einfuegen(eintrag, ort);
            }
            Knoten::Symlink => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geloescht, Typ::Symlink, 0);
                eintrag.konflikt = juengste_nanos(bst) > self.referenz();
                self.einfuegen(eintrag, ort);
            }
            _ => {
                let mut eintrag = neuer_eintrag(&ort.pfad, Art::Geloescht, Typ::Datei, 0);
                eintrag.konflikt = self.konflikt_datei(basis_fd, name, bst, &ort.pfad);
                self.einfuegen(eintrag, ort);
            }
        }
        Ok(())
    }

    fn basis_loeschung(
        &mut self,
        basis_fd: BorrowedFd<'_>,
        name: &OsStr,
        komp: &mut Vec<OsString>,
        tiefe: usize,
    ) -> Result<(), ArbeitskopieFehler> {
        let Some(bst) = lstat(basis_fd, name).map_err(io_fehler)? else {
            return Ok(());
        };
        let ort = ort(komp);
        self.loesch_eintrag(basis_fd, name, &bst, klassifiziere(&bst), &ort, komp, tiefe)
    }

    /// Konflikt einer einzelnen Datei der Basis: bei gespeicherten Stempeln
    /// entscheidet der Inhalts-Hash (damit Teiluebernahmen fremde Konflikte
    /// ueber die Referenzzeit nicht verdecken und selbst nicht als Konflikt
    /// gelten), sonst die mtime/ctime-Regel gegen die Referenzzeit.
    fn konflikt_datei(
        &self,
        basis_fd: BorrowedFd<'_>,
        name: &OsStr,
        bst: &Stat,
        pfad: &str,
    ) -> bool {
        if let Some(stempel) = self.meta.dateien.get(pfad) {
            if klassifiziere(bst) != Knoten::Datei {
                return true;
            }
            return match oeffne_regulaer(basis_fd, name) {
                Ok(Some((mut datei, _))) => match hash_datei(&mut datei) {
                    Ok((groesse, hash)) => groesse != stempel.groesse || hash != stempel.sha256,
                    Err(_) => true,
                },
                _ => true,
            };
        }
        juengste_nanos(bst) > self.referenz()
    }

    /// Ein Whiteout und eine ersetzende Datei entfernen denselben Basisbaum.
    /// Jeder gesperrte Nachfahre sperrt den gesamten Eingriff, auch mit Force.
    fn erfasse_ordner(
        &mut self,
        dir: BorrowedFd<'_>,
        komp: &mut Vec<OsString>,
        tiefe: usize,
        eintrag: &mut Eintrag,
    ) -> Result<(), ArbeitskopieFehler> {
        let mut stats = BaumStats::default();
        self.baum_stats(dir, komp, tiefe, &mut stats)?;
        eintrag.dateien = Some(stats.dateien);
        eintrag.konflikt = stats.konflikt;
        if let Some(grund) = stats.sperrgrund {
            sperre(eintrag, grund);
        } else {
            self.nachfahren.extend(stats.nachfahren);
        }
        Ok(())
    }

    /// Durchlaeuft einen Ordner der Basis vollstaendig (mit Grenzen).
    fn baum_stats(
        &mut self,
        dir: BorrowedFd<'_>,
        komp: &mut Vec<OsString>,
        tiefe: usize,
        stats: &mut BaumStats,
    ) -> Result<(), ArbeitskopieFehler> {
        if tiefe > MAX_TIEFE {
            return Err(ArbeitskopieFehler::Grenze(format!(
                "Verzeichnistiefe über {MAX_TIEFE} Ebenen"
            )));
        }
        let eigener = fstat(dir).map_err(io_fehler)?;
        if juengste_nanos(&eigener) > self.referenz() {
            stats.konflikt = true;
        }
        for name in lies_namen(dir, &mut self.grenzen)? {
            if name == ".git" {
                stats.sperrgrund = Some(GRUND_GIT_UNTEN);
                continue;
            }
            let Some(st) = lstat(dir, &name).map_err(io_fehler)? else {
                continue;
            };
            komp.push(name.clone());
            let ergebnis = self.baum_stats_kind(dir, &name, &st, komp, tiefe, stats);
            komp.pop();
            ergebnis?;
        }
        Ok(())
    }

    fn baum_stats_kind(
        &mut self,
        dir: BorrowedFd<'_>,
        name: &OsStr,
        st: &Stat,
        komp: &mut Vec<OsString>,
        tiefe: usize,
        stats: &mut BaumStats,
    ) -> Result<(), ArbeitskopieFehler> {
        let ort = ort(komp);
        let knoten = klassifiziere(st);
        if !ort.utf8
            || !matches!(knoten, Knoten::Ordner | Knoten::Datei)
            || (knoten == Knoten::Datei && st.st_size as u64 > MAX_DATEIGROESSE)
        {
            stats.sperrgrund.get_or_insert(GRUND_GESPERRT_UNTEN);
        }
        if knoten == Knoten::Ordner {
            match oeffne_ordner(dir, name) {
                Ok(kind) => {
                    self.baum_stats(kind.as_fd(), komp, tiefe + 1, stats)?;
                }
                Err(fehler) if weich(fehler) => {
                    stats.sperrgrund.get_or_insert(GRUND_GESPERRT_UNTEN);
                }
                Err(fehler) => return Err(io_fehler(fehler)),
            }
        } else {
            stats.dateien += 1;
            if self.konflikt_datei(dir, name, st, &ort.pfad) {
                stats.konflikt = true;
            }
        }
        if stats.sperrgrund.is_none() {
            stats.nachfahren.push(ort.pfad);
        }
        Ok(())
    }
}

fn datei_gleich(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    name: &OsStr,
    ost: &Stat,
    bst: &Stat,
) -> Result<bool, ArbeitskopieFehler> {
    if ost.st_size != bst.st_size || ost.st_size as u64 > MAX_DATEIGROESSE {
        return Ok(false);
    }
    let (Some((mut a, _)), Some((mut b, _))) = (
        oeffne_regulaer(oben, name).map_err(io_fehler)?,
        oeffne_regulaer(basis, name).map_err(io_fehler)?,
    ) else {
        return Ok(false);
    };
    inhalt_gleich(&mut a, &mut b).map_err(crate::fehler::io)
}

fn git_befehl(basis: &Path) -> Command {
    let mut befehl = Command::new("git");
    befehl
        .arg("-C")
        .arg(basis.as_os_str())
        .args(["-c", "core.fsmonitor=false"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    befehl
}

/// Liegt `basis` in einem Git-Arbeitsbaum? Ohne Git: nein.
pub(crate) fn im_arbeitsbaum(basis: &Path) -> Result<bool, ArbeitskopieFehler> {
    let ausgabe = git_befehl(basis)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match ausgabe {
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(fehler) => Err(ArbeitskopieFehler::GitPruefung(fehler.to_string())),
        Ok(ausgabe) if ausgabe.status.success() => {
            Ok(String::from_utf8_lossy(&ausgabe.stdout).trim() == "true")
        }
        Ok(ausgabe) => {
            // Git lehnt den Ordner ab (z. B. fremder Besitzer). Liegt ein
            // `.git` im Weg, ist das ein Fehler und kein "nichts ignoriert".
            if basis.ancestors().any(sieht_nach_git_aus) {
                Err(ArbeitskopieFehler::GitPruefung(format!(
                    "git rev-parse endete mit {}",
                    ausgabe.status
                )))
            } else {
                Ok(false)
            }
        }
    }
}

/// Ein `.git`-Datei (Worktree/Submodul) oder ein `.git`-Ordner mit `HEAD`.
fn sieht_nach_git_aus(ordner: &Path) -> bool {
    let git = ordner.join(".git");
    git.is_file() || git.join("HEAD").exists()
}

/// Von Git ignorierte Pfade; der Aufrufer hat zuvor sichergestellt, dass
/// `basis` in einem Git-Arbeitsbaum liegt. Scheitert die Pruefung, ist das
/// ein Fehler (fail-closed).
pub(crate) fn git_ignorierte(
    basis: &Path,
    pfade: Vec<String>,
) -> Result<BTreeSet<String>, ArbeitskopieFehler> {
    if pfade.is_empty() {
        return Ok(BTreeSet::new());
    }
    let fehler = |text: String| ArbeitskopieFehler::GitPruefung(text);
    let mut kind = git_befehl(basis)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| fehler(e.to_string()))?;
    let (Some(mut eingabe), Some(mut ausgabe)) = (kind.stdin.take(), kind.stdout.take()) else {
        let _ = kind.kill();
        let _ = kind.wait();
        return Err(fehler("keine Pipes zu git".to_owned()));
    };
    // Schreiben und Lesen laufen parallel, sonst blockiert git bei grosser Ausgabe.
    let schreiber = std::thread::spawn(move || -> std::io::Result<()> {
        for pfad in &pfade {
            // "./" davor: so kann kein Name als Pathspec-Magie (":(icase)x") gelten.
            // GIT_LITERAL_PATHSPECS lehnt check-ignore ab.
            eingabe.write_all(b"./")?;
            eingabe.write_all(pfad.as_bytes())?;
            eingabe.write_all(&[0])?;
        }
        Ok(())
    });
    let (sender, empfaenger) = mpsc::channel::<std::io::Result<Vec<u8>>>();
    std::thread::spawn(move || {
        let mut puffer = Vec::new();
        let ergebnis = ausgabe.read_to_end(&mut puffer).map(|_| puffer);
        let _ = sender.send(ergebnis);
    });
    let puffer = match empfaenger.recv_timeout(GIT_FRIST) {
        Ok(Ok(puffer)) => puffer,
        Ok(Err(e)) => {
            let _ = kind.kill();
            let _ = kind.wait();
            return Err(fehler(e.to_string()));
        }
        Err(_) => {
            let _ = kind.kill();
            let _ = kind.wait();
            return Err(fehler("Zeitüberschreitung".to_owned()));
        }
    };
    let status = kind.wait().map_err(|e| fehler(e.to_string()))?;
    if !matches!(status.code(), Some(0 | 1)) {
        return Err(fehler(format!("git check-ignore endete mit {status}")));
    }
    match schreiber.join() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(fehler(e.to_string())),
        Err(_) => return Err(fehler("Schreiber-Thread abgestürzt".to_owned())),
    }
    let mut treffer = BTreeSet::new();
    for teil in puffer.split(|byte| *byte == 0) {
        if let Some(pfad) = teil.strip_prefix(b"./") {
            treffer.insert(String::from_utf8_lossy(pfad).into_owned());
        }
    }
    Ok(treffer)
}

/// Feste Liste bekannter Cache-Ordner fuer den Fall, dass `basis` in keinem
/// Git-Arbeitsbaum liegt: Diese Pfade bleiben in der Arbeitskopie und werden
/// nicht uebernommen. `target` zaehlt nur, wenn im selben Ordner eine
/// `Cargo.toml` im Kandidatenstand (`oben` vor `basis`) liegt; bei geloeschten
/// Pfaden (inklusive zusammengefasster Nachfahren ohne eigenen Eintrag)
/// zaehlt allein die `Cargo.toml` der Basis, wie beim
/// Basis-Baum-Hash.
fn feste_ignorierte(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    pfade: &[String],
    eintraege: &BTreeMap<String, Eintrag>,
) -> Result<BTreeSet<String>, ArbeitskopieFehler> {
    let mut treffer = BTreeSet::new();
    let mut cargo_cache: BTreeMap<(String, bool), bool> = BTreeMap::new();
    for pfad in pfade {
        let komponenten: Vec<&str> = pfad.split('/').collect();
        let nur_basis = eintraege
            .get(pfad)
            .is_none_or(|e| e.art == Art::Geloescht || e.dateien.is_some());
        for (index, teil) in komponenten.iter().enumerate() {
            let bekannt = match *teil {
                "node_modules" | "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".venv" => true,
                "target" => {
                    let eltern = &komponenten[..index];
                    let schluessel = (eltern.join("/"), nur_basis);
                    if let Some(gefunden) = cargo_cache.get(&schluessel) {
                        *gefunden
                    } else {
                        let gefunden = hat_cargo_toml(oben, basis, eltern, nur_basis)?;
                        cargo_cache.insert(schluessel, gefunden);
                        gefunden
                    }
                }
                _ => false,
            };
            if bekannt {
                treffer.insert(pfad.clone());
                break;
            }
        }
    }
    Ok(treffer)
}

/// Liegt im Kandidatenstand (`oben` vor `basis`) im Ordner `eltern` eine
/// regulaere `Cargo.toml`? Mit `nur_basis` zaehlt allein die Basis.
fn hat_cargo_toml(
    oben: BorrowedFd<'_>,
    basis: BorrowedFd<'_>,
    eltern: &[&str],
    nur_basis: bool,
) -> Result<bool, ArbeitskopieFehler> {
    if nur_basis {
        return match oeffne_ordner_oder_fehlend(basis, eltern)? {
            Some(ordner) => hat_regulaer(ordner.as_fd(), "Cargo.toml"),
            None => Ok(false),
        };
    }
    if let Some(ordner) = oeffne_ordner_oder_fehlend(oben, eltern)? {
        if hat_regulaer(ordner.as_fd(), "Cargo.toml")? {
            return Ok(true);
        }
        if ist_opaque(ordner.as_fd()) {
            return Ok(false);
        }
    }
    if let Some(ordner) = oeffne_ordner_oder_fehlend(basis, eltern)? {
        return hat_regulaer(ordner.as_fd(), "Cargo.toml");
    }
    Ok(false)
}

fn oeffne_ordner_oder_fehlend(
    wurzel: BorrowedFd<'_>,
    komponenten: &[&str],
) -> Result<Option<OwnedFd>, ArbeitskopieFehler> {
    let komponenten: Vec<OsString> = komponenten.iter().map(OsString::from).collect();
    match oeffne_kette(wurzel, &komponenten, OFlags::RDONLY | OFlags::DIRECTORY) {
        Ok(fd) => Ok(Some(fd)),
        Err(fehler) if weich(fehler) => Ok(None),
        Err(fehler) => Err(io_fehler(fehler)),
    }
}

fn hat_regulaer(ordner: BorrowedFd<'_>, name: &str) -> Result<bool, ArbeitskopieFehler> {
    match oeffne_regulaer(ordner, OsStr::new(name)) {
        Ok(Some(_)) => Ok(true),
        Ok(None) => Ok(false),
        Err(fehler) if weich(fehler) => Ok(false),
        Err(fehler) => Err(io_fehler(fehler)),
    }
}

/// Kuerzt die Liste auf [`MAX_EINTRAEGE`]: nicht ignorierte Eintraege haben
/// Vorrang. Zweiter Wert: true, wenn ein nicht ignorierter Eintrag fehlt.
pub(crate) fn kuerze(mut eintraege: Vec<Eintrag>) -> (Vec<Eintrag>, bool) {
    if eintraege.len() <= MAX_EINTRAEGE {
        return (eintraege, false);
    }
    let nicht_ignoriert = eintraege.iter().filter(|e| !e.ignoriert).count();
    let abgeschnitten = nicht_ignoriert > MAX_EINTRAEGE;
    let mut platz_ignoriert = MAX_EINTRAEGE.saturating_sub(nicht_ignoriert);
    let mut platz_normal = MAX_EINTRAEGE;
    eintraege.retain(|eintrag| {
        if eintrag.ignoriert {
            if platz_ignoriert > 0 {
                platz_ignoriert -= 1;
                true
            } else {
                false
            }
        } else if platz_normal > 0 {
            platz_normal -= 1;
            true
        } else {
            false
        }
    });
    (eintraege, abgeschnitten)
}

/// Erstellt die Zusammenfassung fuer eine Eintragsliste.
pub(crate) fn zusammenfassung(eintraege: &[Eintrag]) -> Zusammenfassung {
    let mut zusammenfassung = Zusammenfassung::default();
    for eintrag in eintraege {
        if eintrag.gesperrt {
            zusammenfassung.gesperrt += 1;
        }
        if eintrag.ignoriert {
            zusammenfassung.ignoriert += 1;
        }
        if eintrag.gesperrt || eintrag.ignoriert {
            continue;
        }
        match eintrag.art {
            Art::Neu => zusammenfassung.neu += 1,
            Art::Geaendert => zusammenfassung.geaendert += 1,
            Art::Geloescht => zusammenfassung.geloescht += 1,
        }
        if eintrag.konflikt {
            zusammenfassung.konflikte += 1;
        }
    }
    zusammenfassung
}
