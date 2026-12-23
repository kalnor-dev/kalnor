//! Der Typ [`Arbeitskopie`] und seine Sperre.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{FileType, FlockOperation, OFlags, Stat, flock, fstat};
use rustix::io::Errno;

use crate::aenderungen::{
    Aenderungen, AenderungsRoh, Art, Eintrag, MAX_EINTRAEGE, Typ, ermittle, git_ignorierte,
    im_arbeitsbaum, kuerze, zusammenfassung,
};
use crate::diff::{DIFF_MAX_BYTES, DateiDiff, DiffErgebnis, diff};
use crate::fd::{
    io_fehler, lies_begrenzt, oeffne_kette, oeffne_wurzel, oeffne_wurzel_sicher, sha256_bytes,
    weich,
};
use crate::fehler::{ArbeitskopieFehler, io};
use crate::lesen::{LeseErgebnis, lies_datei, liste_html, relative_komponenten, relative_pfad};
use crate::meta::{
    DateiStempel, MAX_STEMPEL, META_VERSION, Meta, jetzt_nanos, meta_laden, meta_schreiben,
};
use crate::rueckgaengig::{
    RueckgaengigBericht, uebernahme_aufbewahrt, uebernahme_rueckgaengig, verwerfen_rueckgaengig,
    verworfenes_aufbewahrt,
};
use crate::stand::pfad_ignoriert;
use crate::uebernehmen::{UebernahmeAuswahl, UebernahmeBericht, uebernehmen, verwerfen};

/// Zeilenzaehler und Hunk-Anzahl fuer eine uebernehmbare Textdatei.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffStatistik {
    /// Hinzugefuegte Zeilen (`+`).
    pub plus: u64,
    /// Entfernte Zeilen (`-`).
    pub minus: u64,
    /// Anzahl der Diff-Hunks (0-basierte Indizes `0..hunks`).
    pub hunks: usize,
}

const SESSION_PRAEFIX: &str = "sess_";
const WORKCOPY_PRAEFIX: &str = "wc_";
const HEX_LAENGE: usize = 32;

/// Prueft das Session-ID-Format strikt, bevor es in einen Pfad fliesst:
/// `sess_` plus 32 Hex-Zeichen (Provider-Adapter) oder eine UUID in
/// Kleinbuchstaben (Thread-/Session-ID von claude und codex).
#[must_use]
pub fn session_id_gueltig(wert: &str) -> bool {
    if let Some(hex) = wert.strip_prefix(SESSION_PRAEFIX) {
        return hex.len() == HEX_LAENGE && hex.bytes().all(hex_klein);
    }
    let teile: Vec<&str> = wert.split('-').collect();
    teile.len() == 5
        && teile
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(teil, laenge)| teil.len() == laenge && teil.bytes().all(hex_klein))
}

/// Prueft das Format einer Arbeitskopie-ID einer Kette: `wc_` plus 32 Hex-Zeichen
/// in Kleinbuchstaben. Die ID ist unabhaengig von Backend-Session und Ketten-ID.
#[must_use]
pub fn workcopy_id_gueltig(wert: &str) -> bool {
    wert.strip_prefix(WORKCOPY_PRAEFIX)
        .is_some_and(|hex| hex.len() == HEX_LAENGE && hex.bytes().all(hex_klein))
}

/// Erzeugt eine neue Arbeitskopie-ID (`wc_` plus 32 Hex-Zeichen aus `/dev/urandom`).
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Io`], wenn `/dev/urandom` nicht geoeffnet
/// oder gelesen werden kann.
pub fn workcopy_id_neu() -> Result<String, ArbeitskopieFehler> {
    use std::io::Read as _;
    let mut bytes = [0_u8; HEX_LAENGE / 2];
    File::open("/dev/urandom")
        .and_then(|mut datei| datei.read_exact(&mut bytes))
        .map_err(io)?;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{WORKCOPY_PRAEFIX}{hex}"))
}

/// Gueltiger Schluessel einer Arbeitskopie im Dateisystem: Session-ID
/// ([`session_id_gueltig`]) oder Arbeitskopie-ID einer Kette
/// ([`workcopy_id_gueltig`]). Nur `Arbeitskopie::anlegen`/`oeffnen` und die
/// zentrale Aufloesung nutzen diese weitere Form; `--resume` und Sitzungsdateien
/// kennen weiterhin nur [`session_id_gueltig`], eine `wc_`-ID ist dort nie gueltig.
#[must_use]
pub fn arbeitskopie_id_gueltig(wert: &str) -> bool {
    session_id_gueltig(wert) || workcopy_id_gueltig(wert)
}

fn hex_klein(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

/// Ordner, unter dem alle Arbeitskopien liegen.
#[must_use]
pub fn arbeitskopien_verzeichnis(daten_wurzel: &Path) -> PathBuf {
    daten_wurzel.join("worktrees")
}

/// Eine Arbeitskopie auf der Host-Seite.
///
/// Die Arbeitskopie baut die Overlay-Projektion eines Laufes ab: `oben` ist
/// die obere Schicht, `arbeit` das Overlay-Arbeitsverzeichnis und `basis` der
/// kanonische echte Arbeitsordner.
pub struct Arbeitskopie {
    daten_wurzel: PathBuf,
    wurzel: PathBuf,
    oben: PathBuf,
    arbeit: PathBuf,
    session_id: String,
    meta: Meta,
}

impl Arbeitskopie {
    /// Legt eine neue Arbeitskopie an.
    ///
    /// `basis` wird kanonisiert und in `meta.json` gespeichert; die Ordner
    /// `oben` und `arbeit` werden mit Rechten 0700, `sperre` und `meta.json`
    /// mit Rechten 0600 angelegt.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Bedienung`] bei ungueltiger ID oder
    /// nicht kanonisierbarer Basis, [`ArbeitskopieFehler::ExistiertBereits`]
    /// wenn der Ordner schon existiert, sowie [`ArbeitskopieFehler::Io`] oder
    /// [`ArbeitskopieFehler::Json`] beim Anlegen von Verzeichnissen und
    /// `meta.json`.
    pub fn anlegen(
        daten_wurzel: &Path,
        session_id: &str,
        basis: &Path,
    ) -> Result<Arbeitskopie, ArbeitskopieFehler> {
        if !arbeitskopie_id_gueltig(session_id) {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "ungültige Arbeitskopie-ID: {session_id}"
            )));
        }
        let basis_kanonisch = fs::canonicalize(basis).map_err(|fehler| {
            ArbeitskopieFehler::Bedienung(format!("Basis ist nicht kanonisierbar: {fehler}"))
        })?;
        if !basis_kanonisch.is_dir() {
            return Err(ArbeitskopieFehler::Bedienung(
                "Basis ist kein Verzeichnis".to_owned(),
            ));
        }
        let wurzel = arbeitskopien_verzeichnis(daten_wurzel).join(session_id);
        fs::create_dir_all(arbeitskopien_verzeichnis(daten_wurzel)).map_err(io)?;
        // Atomar: create_dir (ohne _all) scheitert bei parallelem Anlegen.
        match fs::create_dir(&wurzel) {
            Ok(()) => {}
            Err(fehler) if fehler.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(ArbeitskopieFehler::ExistiertBereits(wurzel));
            }
            Err(fehler) => return Err(io(fehler)),
        }
        fs::set_permissions(&wurzel, fs::Permissions::from_mode(0o700)).map_err(io)?;
        let oben = wurzel.join("oben");
        let arbeit = wurzel.join("arbeit");
        fs::create_dir(&oben).map_err(io)?;
        fs::set_permissions(&oben, fs::Permissions::from_mode(0o700)).map_err(io)?;
        fs::create_dir(&arbeit).map_err(io)?;
        fs::set_permissions(&arbeit, fs::Permissions::from_mode(0o700)).map_err(io)?;
        let sperre = wurzel.join("sperre");
        let datei = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&sperre)
            .map_err(io)?;
        datei
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(io)?;
        let meta = Meta {
            version: META_VERSION,
            session_id: session_id.to_owned(),
            basis: basis_kanonisch.to_string_lossy().into_owned(),
            erstellt: jetzt_nanos(),
            letzte_uebernahme: None,
            dateien: BTreeMap::new(),
        };
        meta_schreiben(&wurzel.join("meta.json"), &meta)?;
        Ok(Arbeitskopie {
            daten_wurzel: daten_wurzel.to_path_buf(),
            wurzel,
            oben,
            arbeit,
            session_id: session_id.to_owned(),
            meta,
        })
    }

    /// Oeffnet eine bestehende Arbeitskopie und prueft die Basis.
    ///
    /// Weicht die uebergebene `basis` von der gespeicherten ab, bricht das
    /// Oeffnen mit [`ArbeitskopieFehler::BasisWeichtAb`] ab.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Bedienung`] bei ungueltiger oder
    /// abweichender ID bzw. nicht kanonisierbarer Basis,
    /// [`ArbeitskopieFehler::Fehlt`] wenn `meta.json` fehlt,
    /// [`ArbeitskopieFehler::BasisWeichtAb`] bei anderer Basis sowie
    /// [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Json`] beim Laden.
    pub fn oeffnen(
        daten_wurzel: &Path,
        session_id: &str,
        basis: &Path,
    ) -> Result<Arbeitskopie, ArbeitskopieFehler> {
        if !arbeitskopie_id_gueltig(session_id) {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "ungültige Arbeitskopie-ID: {session_id}"
            )));
        }
        let wurzel = arbeitskopien_verzeichnis(daten_wurzel).join(session_id);
        let meta_pfad = wurzel.join("meta.json");
        if !meta_pfad.exists() {
            return Err(ArbeitskopieFehler::Fehlt(wurzel));
        }
        let meta = meta_laden(&meta_pfad)?;
        if meta.session_id != session_id {
            return Err(ArbeitskopieFehler::Bedienung(
                "meta.json nennt eine andere Session-ID".to_owned(),
            ));
        }
        let basis_kanonisch = fs::canonicalize(basis).map_err(|fehler| {
            ArbeitskopieFehler::Bedienung(format!("Basis ist nicht kanonisierbar: {fehler}"))
        })?;
        let gespeichert = PathBuf::from(&meta.basis);
        if basis_kanonisch != gespeichert {
            return Err(ArbeitskopieFehler::BasisWeichtAb {
                erwartet: gespeichert,
                gefunden: basis_kanonisch,
            });
        }
        Ok(Arbeitskopie {
            daten_wurzel: daten_wurzel.to_path_buf(),
            oben: wurzel.join("oben"),
            arbeit: wurzel.join("arbeit"),
            wurzel,
            session_id: session_id.to_owned(),
            meta,
        })
    }

    /// Benennt die Arbeitskopie auf die endgueltige Session-ID um (claude und
    /// codex kennen ihre ID erst nach dem Start). Nur ausserhalb eines
    /// Mounts aufrufen; die Sperre (offener Deskriptor) bleibt gueltig.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Bedienung`] bei Ketten-IDs oder
    /// ungueltiger Session-ID, [`ArbeitskopieFehler::ExistiertBereits`] wenn
    /// das Ziel schon existiert, sowie [`ArbeitskopieFehler::Io`] oder
    /// [`ArbeitskopieFehler::Json`] beim Umbenennen und Aktualisieren von
    /// `meta.json`.
    pub fn umbenennen(&mut self, neue_session: &str) -> Result<(), ArbeitskopieFehler> {
        // Ketten-Arbeitskopien behalten ihre ID; eine Umbenennung (von oder auf
        // `wc_`) ist immer ein Fehler.
        if workcopy_id_gueltig(&self.session_id) || workcopy_id_gueltig(neue_session) {
            return Err(ArbeitskopieFehler::Bedienung(
                "Ketten-Arbeitskopien werden nie umbenannt".to_owned(),
            ));
        }
        if !session_id_gueltig(neue_session) {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "ungültige Session-ID: {neue_session}"
            )));
        }
        if neue_session == self.session_id {
            return Ok(());
        }
        let neu = arbeitskopien_verzeichnis(&self.daten_wurzel).join(neue_session);
        if neu.exists() {
            return Err(ArbeitskopieFehler::ExistiertBereits(neu));
        }
        fs::rename(&self.wurzel, &neu).map_err(io)?;
        self.oben = neu.join("oben");
        self.arbeit = neu.join("arbeit");
        self.wurzel = neu;
        self.session_id = neue_session.to_owned();
        self.meta.session_id = neue_session.to_owned();
        meta_schreiben(&self.wurzel.join("meta.json"), &self.meta)
    }

    /// Datenwurzel (`KALNOR_DATA`), unter der die Arbeitskopie liegt.
    #[must_use]
    pub fn daten_wurzel(&self) -> &Path {
        &self.daten_wurzel
    }

    /// Wurzelordner der Arbeitskopie.
    #[must_use]
    pub fn wurzel(&self) -> &Path {
        &self.wurzel
    }

    /// Obere Overlay-Schicht fuer den spaeteren Mount.
    #[must_use]
    pub fn oben(&self) -> &Path {
        &self.oben
    }

    /// Overlay-Arbeitsverzeichnis fuer den spaeteren Mount.
    #[must_use]
    pub fn arbeit(&self) -> &Path {
        &self.arbeit
    }

    /// Kanonischer echter Arbeitsordner (Basis).
    #[must_use]
    pub fn basis(&self) -> &Path {
        Path::new(&self.meta.basis)
    }

    /// Session-ID der Unterhaltung.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn meta(&self) -> &Meta {
        &self.meta
    }

    /// Vermerkt eine vollstaendige Uebernahme: Zeitpunkt, Stempel der geschriebenen Dateien
    /// und Entfernen der Stempel geloeschter Pfade (samt Unterpfaden).
    pub(crate) fn uebernahme_vermerken(
        &mut self,
        wert: i64,
        geschrieben: BTreeMap<String, DateiStempel>,
        geloescht: &[String],
    ) -> Result<(), ArbeitskopieFehler> {
        self.meta.letzte_uebernahme = Some(wert);
        self.stempel_aktualisieren(geschrieben, geloescht)
    }

    /// Vermerkt eine Teiluebernahme, nach der noch offene Aenderungen verbleiben:
    /// `letzte_uebernahme` bleibt unveraendert, damit Konflikte unbeteiligter
    /// Dateien nicht verdeckt werden; nur die Stempel der geschriebenen/geloeschten
    /// Dateien werden gepflegt.
    pub(crate) fn teiluebernahme_vermerken(
        &mut self,
        geschrieben: BTreeMap<String, DateiStempel>,
        geloescht: &[String],
    ) -> Result<(), ArbeitskopieFehler> {
        self.stempel_aktualisieren(geschrieben, geloescht)
    }

    fn stempel_aktualisieren(
        &mut self,
        geschrieben: BTreeMap<String, DateiStempel>,
        geloescht: &[String],
    ) -> Result<(), ArbeitskopieFehler> {
        for pfad in geloescht {
            let unter = format!("{pfad}/");
            self.meta
                .dateien
                .retain(|schluessel, _| schluessel != pfad && !schluessel.starts_with(&unter));
        }
        for (pfad, stempel) in geschrieben {
            if self.meta.dateien.len() < MAX_STEMPEL || self.meta.dateien.contains_key(&pfad) {
                self.meta.dateien.insert(pfad, stempel);
            }
        }
        meta_schreiben(&self.wurzel.join("meta.json"), &self.meta)
    }

    /// Nimmt die exklusive, nicht blockierende Sperre der Arbeitskopie (Schreiben,
    /// `apply`, `discard`).
    ///
    /// Die Sperre gilt fuer die Lebensdauer der zurueckgegebenen Wache; laeuft
    /// bereits ein Lauf (Schreiber oder Leser), scheitert der Aufruf mit
    /// [`ArbeitskopieFehler::Gesperrt`].
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Gesperrt`], wenn die Sperre bereits
    /// belegt ist, oder [`ArbeitskopieFehler::Io`] bei Dateisystemfehlern.
    pub fn sperren(&self) -> Result<SperrWache, ArbeitskopieFehler> {
        self.sperre_nehmen(FlockOperation::NonBlockingLockExclusive)
    }

    /// Nimmt die gemeinsame, nicht blockierende Sperre fuer lesende Laeufe
    /// (`read`/`none` mit vorhandener Arbeitskopie). Mehrere Leser sind zugleich
    /// moeglich; ein Schreiber, `apply` oder `discard` (exklusiv) schliesst sie
    /// aus und umgekehrt, damit kein Leser einen halb uebernommenen Stand sieht.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Gesperrt`], wenn bereits eine exklusive
    /// Sperre gehalten wird, oder [`ArbeitskopieFehler::Io`] bei
    /// Dateisystemfehlern.
    pub fn sperren_gemeinsam(&self) -> Result<SperrWache, ArbeitskopieFehler> {
        self.sperre_nehmen(FlockOperation::NonBlockingLockShared)
    }

    fn sperre_nehmen(&self, operation: FlockOperation) -> Result<SperrWache, ArbeitskopieFehler> {
        let pfad = self.wurzel.join("sperre");
        let datei = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&pfad)
            .map_err(io)?;
        match flock(&datei, operation) {
            Ok(()) => Ok(SperrWache { datei }),
            Err(Errno::WOULDBLOCK) => Err(ArbeitskopieFehler::Gesperrt),
            Err(fehler) => Err(ArbeitskopieFehler::Io(fehler.to_string())),
        }
    }

    /// Ermittelt die Aenderungen zwischen `oben` und `basis`.
    ///
    /// Die Zusammenfassung zaehlt alle Eintraege. Sind mehr als
    /// [`crate::aenderungen::MAX_EINTRAEGE`] nicht ignorierte Eintraege
    /// vorhanden, ist die Liste `abgeschnitten` und Uebernehmen verweigert.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`], [`ArbeitskopieFehler::Grenze`]
    /// oder [`ArbeitskopieFehler::Json`] beim Oeffnen, Ermitteln oder Hashen
    /// des Stands.
    pub fn aenderungen(&self) -> Result<Aenderungen, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(&self.oben, true)?;
        let basis = oeffne_wurzel(self.basis(), false)?;
        let roh = ermittle(oben.as_fd(), basis.as_fd(), self.basis(), &self.meta)?;
        let stand = roh.stand(&hunk_basis_hashes(self.basis(), basis.as_fd(), &roh)?)?;
        let gesamt = roh.eintraege.len();
        let zusammenfassung = zusammenfassung(&roh.eintraege);
        let (eintraege, abgeschnitten) = kuerze(roh.eintraege);
        Ok(Aenderungen {
            stand,
            eintraege,
            zusammenfassung,
            abgeschnitten,
            gesamt,
        })
    }

    /// Zaehlt je Textdatei die hinzugekommenen und entfernten Zeilen (`+`, `-`)
    /// sowie die Hunk-Anzahl, mit einer einzigen Ermittlung. Nur uebernehmbare
    /// regulaere Dateien, hoechstens `max` Dateien; Binaer, zu grosse oder nicht
    /// lesbare Dateien fehlen im Ergebnis.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Grenze`]
    /// beim Oeffnen oder Ermitteln der Aenderungen.
    pub fn diff_statistik(
        &self,
        max: usize,
    ) -> Result<BTreeMap<String, DiffStatistik>, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(&self.oben, true)?;
        let basis = oeffne_wurzel(self.basis(), false)?;
        let roh = ermittle(oben.as_fd(), basis.as_fd(), self.basis(), &self.meta)?;
        let mut statistik = BTreeMap::new();
        for eintrag in roh
            .eintraege
            .iter()
            .filter(|e| e.typ == Typ::Datei && !e.ignoriert && !e.gesperrt)
            .take(max)
        {
            let Ok(komp) = relative_komponenten(Path::new(&eintrag.pfad)) else {
                continue;
            };
            if let Ok(d) = self.diff_zum_eintrag(eintrag, &komp, oben.as_fd(), basis.as_fd())
                && !d.binaer
                && !d.zu_gross
            {
                let (mut plus, mut minus) = (0_u64, 0_u64);
                for zeile in d.hunks.iter().flat_map(|h| h.zeilen.iter()) {
                    match zeile.art {
                        crate::diff::ZeilenArt::Hinzugefuegt => plus += 1,
                        crate::diff::ZeilenArt::Entfernt => minus += 1,
                        crate::diff::ZeilenArt::Kontext => {}
                    }
                }
                statistik.insert(
                    eintrag.pfad.clone(),
                    DiffStatistik {
                        plus,
                        minus,
                        hunks: d.hunks.len(),
                    },
                );
            }
        }
        Ok(statistik)
    }

    /// Zaehlt je Textdatei die hinzugekommenen und entfernten Zeilen (`+`, `-`), mit einer
    /// einzigen Ermittlung. Nur uebernehmbare reguelaere Dateien, hoechstens `max`
    /// Dateien; Binaer, zu grosse oder nicht lesbare Dateien fehlen im Ergebnis.
    ///
    /// # Errors
    ///
    /// Liefert die Fehler von [`Arbeitskopie::diff_statistik`].
    pub fn diff_zaehler(
        &self,
        max: usize,
    ) -> Result<BTreeMap<String, (u64, u64)>, ArbeitskopieFehler> {
        Ok(self
            .diff_statistik(max)?
            .into_iter()
            .map(|(pfad, s)| (pfad, (s.plus, s.minus)))
            .collect())
    }

    /// Liefert Art und Hunks fuer einen einzelnen Eintrag.
    ///
    /// Die Basisseite wird nie aus einem Pfad gelesen, den der Basis-Baum-Hash
    /// ausschliesst (auch ueber einen Vorfahren): Fehler `Bedienung`, auch wenn der
    /// Kandidatenstand die Datei nicht ignoriert.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Bedienung`] bei `.git`, fehlendem
    /// Eintrag, Nicht-Dateien oder ignoriertem Basis-Pfad sowie
    /// [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Grenze`] beim
    /// Lesen.
    pub fn datei_diff(&self, relativ: &Path) -> Result<DateiDiff, ArbeitskopieFehler> {
        let relativ_text = relative_pfad(relativ)?;
        let komp = relative_komponenten(relativ)?;
        if komp.iter().any(|teil| teil == ".git") {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Diff für {relativ_text} nicht verfügbar (.git)"
            )));
        }
        let oben = oeffne_wurzel(&self.oben, true)?;
        let basis = oeffne_wurzel(self.basis(), false)?;
        let roh = ermittle(oben.as_fd(), basis.as_fd(), self.basis(), &self.meta)?;
        let eintrag = roh
            .eintraege
            .iter()
            .find(|eintrag| eintrag.pfad == relativ_text)
            .ok_or_else(|| {
                ArbeitskopieFehler::Bedienung(format!("kein Eintrag für {relativ_text}"))
            })?;
        self.diff_zum_eintrag(eintrag, &komp, oben.as_fd(), basis.as_fd())
    }

    /// Diff zu einem bereits ermittelten Eintrag; getrennt von der Ermittlung, damit ein
    /// Test eine Basisdatei kontrolliert dazwischen anlegen kann.
    fn diff_zum_eintrag(
        &self,
        eintrag: &Eintrag,
        komp: &[std::ffi::OsString],
        oben: BorrowedFd<'_>,
        basis: BorrowedFd<'_>,
    ) -> Result<DateiDiff, ArbeitskopieFehler> {
        let relativ_text = &eintrag.pfad;
        if eintrag.typ != Typ::Datei {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Diff für {relativ_text} nicht anwendbar"
            )));
        }
        let ergebnis = |binaer: bool, zu_gross: bool, hunks| DateiDiff {
            pfad: relativ_text.clone(),
            art: eintrag.art,
            rechte: eintrag.rechte.clone(),
            binaer,
            zu_gross,
            hunks,
        };
        // Eine neue Datei hat keine Basisseite: sie wird nie gelesen, auch nicht, wenn die
        // Basis den Pfad nach der Ermittlung doch noch bekommen hat (paralleler Build); der
        // Basis-Hash schliesst ihn womoeglich aus, dann waere der Inhalt nicht an ihn gebunden.
        // Sonst wird die Basisseite nur gelesen, wenn der Basis-Baum-Hash sie nicht ausschliesst
        // (auch nicht ueber einen Vorfahren), unabhaengig vom Ignorierstatus im Kandidatenstand.
        let alt = if eintrag.art == Art::Neu {
            Vec::new()
        } else {
            if pfad_ignoriert(self.basis(), im_arbeitsbaum(self.basis())?, basis, komp)? {
                return Err(ArbeitskopieFehler::Bedienung(format!(
                    "{relativ_text} ist im Ausgangsstand ignoriert, Inhalt nicht verfügbar"
                )));
            }
            let Some(alt) = lies_seite(basis, komp)? else {
                return Ok(ergebnis(false, true, Vec::new()));
            };
            alt
        };
        let Some(neu) = lies_seite(oben, komp)? else {
            return Ok(ergebnis(false, true, Vec::new()));
        };
        Ok(match diff(&alt, &neu) {
            DiffErgebnis::Hunks(hunks) => ergebnis(false, false, hunks),
            DiffErgebnis::Binaer => ergebnis(true, false, Vec::new()),
            DiffErgebnis::ZuGross => ergebnis(false, true, Vec::new()),
        })
    }

    /// Liefert den Diff einer Datei des Ausgangsstands (`basis`) gegen eine leere
    /// Datei, also ihren bisherigen Inhalt als Minuszeilen (Art `deleted`); fuer
    /// Dateien unter einem geloeschten oder ersetzten Ordner, die keinen eigenen
    /// Eintrag der Aenderungsermittlung haben. Gleiche Regeln wie
    /// [`Arbeitskopie::datei_diff`] (derselbe Diff, Grenzen und Binaererkennung);
    /// nur lesend, Symlinks werden nie verfolgt, `.git` und Pfade, die in der Basis
    /// keine regulaere Datei sind, sind ein Fehler.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Bedienung`] bei `.git`, ignoriertem
    /// Basis-Pfad oder fehlender regulaerer Datei sowie
    /// [`ArbeitskopieFehler::Io`] bei Lesefehlern.
    pub fn basis_datei_diff(&self, relativ: &Path) -> Result<DateiDiff, ArbeitskopieFehler> {
        let relativ_text = relative_pfad(relativ)?;
        let komp = relative_komponenten(relativ)?;
        if komp.iter().any(|teil| teil == ".git") {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "Diff für {relativ_text} nicht verfügbar (.git)"
            )));
        }
        let basis = oeffne_wurzel(self.basis(), false)?;
        // Was der Basis-Baum-Hash ausschliesst (auch ueber einen Vorfahren), wird nie gelesen.
        if pfad_ignoriert(
            self.basis(),
            im_arbeitsbaum(self.basis())?,
            basis.as_fd(),
            &komp,
        )? {
            return Err(ArbeitskopieFehler::Bedienung(format!(
                "{relativ_text} ist im Ausgangsstand ignoriert, Inhalt nicht verfügbar"
            )));
        }
        let nicht_da = || {
            ArbeitskopieFehler::Bedienung(format!(
                "{relativ_text} ist im Ausgangsstand keine regulaere Datei"
            ))
        };
        let fd = match oeffne_kette(basis.as_fd(), &komp, OFlags::RDONLY | OFlags::NONBLOCK) {
            Ok(fd) => fd,
            Err(fehler) if weich(fehler) => return Err(nicht_da()),
            Err(fehler) => return Err(io_fehler(fehler)),
        };
        let st = fstat(&fd).map_err(io_fehler)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(nicht_da());
        }
        let ergebnis = |binaer: bool, zu_gross: bool, hunks| DateiDiff {
            pfad: relativ_text.clone(),
            art: Art::Geloescht,
            rechte: None,
            binaer,
            zu_gross,
            hunks,
        };
        let Some(alt) = lies_regulaer(fd, &st)? else {
            return Ok(ergebnis(false, true, Vec::new()));
        };
        Ok(match diff(&alt, &[]) {
            DiffErgebnis::Hunks(hunks) => ergebnis(false, false, hunks),
            DiffErgebnis::Binaer => ergebnis(true, false, Vec::new()),
            DiffErgebnis::ZuGross => ergebnis(false, true, Vec::new()),
        })
    }

    /// Liest eine Datei aus dem Kandidatenstand (`oben` vor `basis`).
    ///
    /// Symlinks werden nie verfolgt; Pfade mit Punkt-Bestandteil (auch `.git`)
    /// gelten als nicht gefunden.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Bedienung`]
    /// beim Oeffnen der Wurzeln oder Lesen der Datei.
    pub fn lies_datei(
        &self,
        relativ: &Path,
        max_bytes: u64,
    ) -> Result<LeseErgebnis, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(&self.oben, true)?;
        let basis = oeffne_wurzel_sicher(self.basis())?;
        lies_datei(oben, basis, relativ, max_bytes)
    }

    /// Groesse einer Datei des Kandidatenstands ohne Inhalt zu lesen.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Bedienung`]
    /// beim Oeffnen der Wurzeln oder Aufloesen des Pfads.
    pub fn datei_groesse(&self, relativ: &Path) -> Result<Option<u64>, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(&self.oben, true)?;
        let basis = oeffne_wurzel_sicher(self.basis())?;
        crate::lesen::datei_groesse(oben, basis, relativ)
    }

    /// Listet relative Pfade der `.html`/`.htm`-Dateien im Kandidatenstand.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Io`] oder [`ArbeitskopieFehler::Grenze`]
    /// beim Oeffnen oder Durchlaufen der Schichten.
    pub fn liste_html(
        &self,
        max_tiefe: usize,
        max_anzahl: usize,
    ) -> Result<Vec<String>, ArbeitskopieFehler> {
        let oben = oeffne_wurzel(&self.oben, true)?;
        let basis = oeffne_wurzel(self.basis(), false)?;
        liste_html(oben, basis, max_tiefe, max_anzahl)
    }

    /// Uebernimmt die Aenderungen in den echten Arbeitsordner.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Gesperrt`],
    /// [`ArbeitskopieFehler::Abgeschnitten`],
    /// [`ArbeitskopieFehler::Konflikte`], [`ArbeitskopieFehler::Bedienung`],
    /// [`ArbeitskopieFehler::Grenze`], [`ArbeitskopieFehler::Io`] oder
    /// [`ArbeitskopieFehler::Json`].
    pub fn uebernehmen(
        &mut self,
        trotz_konflikt: bool,
    ) -> Result<UebernahmeBericht, ArbeitskopieFehler> {
        uebernehmen(self, trotz_konflikt, None, None)
    }

    /// Uebernimmt nur bei unveraenderter Eintragsliste; Pruefung unter Sperre.
    ///
    /// # Errors
    ///
    /// Wie [`Arbeitskopie::uebernehmen`], zusaetzlich
    /// [`ArbeitskopieFehler::StandAbweichend`] bei geaendertem Stand.
    pub fn uebernehmen_mit_stand(
        &mut self,
        trotz_konflikt: bool,
        stand: &str,
    ) -> Result<UebernahmeBericht, ArbeitskopieFehler> {
        uebernehmen(self, trotz_konflikt, Some(stand), None)
    }

    /// Uebernimmt eine explizite Teilmenge (Dateien und/oder einzelne Text-Hunks),
    /// optional gebunden an einen zuvor gelesenen `state_hash`. Auch bei
    /// bestaetigten Konflikten muessen die gebundenen Hunk-Basen uebereinstimmen.
    ///
    /// # Errors
    ///
    /// Wie [`Arbeitskopie::uebernehmen_mit_stand`], zusaetzlich
    /// [`ArbeitskopieFehler::Bedienung`] bei leerer oder unzulaessiger
    /// Auswahl.
    pub fn uebernehmen_auswahl(
        &mut self,
        trotz_konflikt: bool,
        stand: Option<&str>,
        auswahl: &UebernahmeAuswahl,
    ) -> Result<UebernahmeBericht, ArbeitskopieFehler> {
        uebernehmen(self, trotz_konflikt, stand, Some(auswahl))
    }

    /// Verwirft alle Aenderungen: `oben` wird beiseite gelegt (bis zum naechsten
    /// Verwerfen aufbewahrt, siehe [`Arbeitskopie::verwerfen_rueckgaengig`]), `oben` und
    /// `arbeit` sind danach leer.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Gesperrt`],
    /// [`ArbeitskopieFehler::Grenze`] oder [`ArbeitskopieFehler::Io`].
    pub fn verwerfen(&self) -> Result<usize, ArbeitskopieFehler> {
        verwerfen(self)
    }

    /// Holt die zuletzt verworfenen Aenderungen zurueck, solange `oben` leer ist.
    /// Liefert die Zahl der Eintraege beim Verwerfen.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Gesperrt`],
    /// [`ArbeitskopieFehler::KeinRueckgaengig`] oder
    /// [`ArbeitskopieFehler::Io`].
    pub fn verwerfen_rueckgaengig(&self) -> Result<usize, ArbeitskopieFehler> {
        verwerfen_rueckgaengig(self)
    }

    /// Nimmt die letzte Uebernahme zurueck: die uebernommenen Dateien kehren auf den
    /// gesicherten Vorzustand zurueck und die uebernommene Fassung liegt wieder in
    /// `oben`. Nur, wenn die Dateien seitdem unveraendert sind (Pruefsumme) und in
    /// `oben` keine neuen Aenderungen liegen; sonst Fehler ohne jede Aenderung.
    ///
    /// # Errors
    ///
    /// Liefert [`ArbeitskopieFehler::Gesperrt`],
    /// [`ArbeitskopieFehler::KeinRueckgaengig`],
    /// [`ArbeitskopieFehler::RueckgaengigKonflikte`],
    /// [`ArbeitskopieFehler::Json`], [`ArbeitskopieFehler::Grenze`] oder
    /// [`ArbeitskopieFehler::Io`].
    pub fn uebernahme_rueckgaengig(&mut self) -> Result<RueckgaengigBericht, ArbeitskopieFehler> {
        uebernahme_rueckgaengig(self)
    }

    /// Ob die letzte Uebernahme gesichert ist (Rueckgaengig moeglich, vorbehaltlich Pruefung).
    #[must_use]
    pub fn uebernahme_ist_gesichert(&self) -> bool {
        uebernahme_aufbewahrt(&self.wurzel)
    }

    /// Ob verworfene Aenderungen aufbewahrt sind.
    #[must_use]
    pub fn verworfenes_ist_gesichert(&self) -> bool {
        verworfenes_aufbewahrt(&self.wurzel)
    }

    /// Vermerkt ein Rueckgaengig der Uebernahme: Stempel der Pfade entfernen und die
    /// Referenzzeit auf jetzt setzen (die Wiederherstellung ist keine fremde Aenderung).
    pub(crate) fn rueckgaengig_vermerken(
        &mut self,
        wert: i64,
        pfade: &[String],
    ) -> Result<(), ArbeitskopieFehler> {
        self.meta.letzte_uebernahme = Some(wert);
        for pfad in pfade {
            self.meta.dateien.remove(pfad);
        }
        meta_schreiben(&self.wurzel.join("meta.json"), &self.meta)
    }

    /// Vermerkt ein Rueckgaengig einer Teiluebernahme: `letzte_uebernahme` bleibt
    /// unveraendert (fremde Konflikte bleiben sichtbar); wiederhergestellte Dateien
    /// erhalten ihren Vorzustand-Stempel (damit die neue ctime der Wiederherstellung
    /// keinen Fehlkonflikt ausloest) und entfernte neue Dateien werden gestrichen.
    pub(crate) fn teil_rueckgaengig_vermerken(
        &mut self,
        wiederhergestellt: BTreeMap<String, DateiStempel>,
        entfernt: &[String],
    ) -> Result<(), ArbeitskopieFehler> {
        self.stempel_aktualisieren(wiederhergestellt, entfernt)
    }
}

/// Nur geaenderte Dateien innerhalb der Diff-Grenzen erlauben eine Hunk-Auswahl.
/// Der Inhalts-Hash bindet ihre Basis unabhaengig von Zeitstempel und Dateigroesse.
pub(crate) fn hunk_basis_hashes(
    basis_pfad: &Path,
    basis: BorrowedFd<'_>,
    roh: &AenderungsRoh,
) -> Result<BTreeMap<String, String>, ArbeitskopieFehler> {
    let mut hashes = BTreeMap::new();
    let kandidaten = roh
        .eintraege
        .iter()
        .filter(|e| !e.ignoriert)
        .take(MAX_EINTRAEGE)
        .filter(|e| {
            !e.gesperrt
                && e.art == Art::Geaendert
                && e.typ == Typ::Datei
                && e.dateien.is_none()
                && e.groesse <= DIFF_MAX_BYTES as u64
        });
    // Wie beim Diff keinen Inhalt aus einem ignorierten Basisbaum lesen.
    // Die Pfade selbst hat Git bereits beurteilt. Vorfahren gesammelt pruefen,
    // damit auch bei vielen Dateien hoechstens ein weiterer Git-Aufruf anfaellt.
    fn vorfahren(pfad: &str) -> impl Iterator<Item = &str> {
        pfad.match_indices('/').map(move |(i, _)| &pfad[..i])
    }
    let ignoriert = if roh.git {
        let ordner: BTreeSet<_> = kandidaten
            .clone()
            .flat_map(|e| vorfahren(&e.pfad))
            .collect();
        git_ignorierte(basis_pfad, ordner.into_iter().map(str::to_owned).collect())?
    } else {
        BTreeSet::new()
    };
    for e in kandidaten {
        let komp = relative_komponenten(Path::new(&e.pfad))?;
        if vorfahren(&e.pfad).any(|p| ignoriert.contains(p))
            || (!roh.git && pfad_ignoriert(basis_pfad, false, basis, &komp)?)
        {
            continue;
        }
        if let Some(inhalt) = lies_seite(basis, &komp)? {
            hashes.insert(e.pfad.clone(), sha256_bytes(&inhalt));
        }
    }
    Ok(hashes)
}

/// Liest eine Seite des Diffs; fehlt sie oder ist sie keine regulaere Datei,
/// ist sie leer. `None`, wenn sie laut `fstat` groesser als
/// [`DIFF_MAX_BYTES`] ist (dann wird nichts gelesen).
fn lies_seite(
    wurzel: BorrowedFd<'_>,
    komp: &[std::ffi::OsString],
) -> Result<Option<Vec<u8>>, ArbeitskopieFehler> {
    let fd = match oeffne_kette(wurzel, komp, OFlags::RDONLY | OFlags::NONBLOCK) {
        Ok(fd) => fd,
        Err(fehler) if weich(fehler) => return Ok(Some(Vec::new())),
        Err(fehler) => return Err(io_fehler(fehler)),
    };
    let st = fstat(&fd).map_err(io_fehler)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Ok(Some(Vec::new()));
    }
    lies_regulaer(fd, &st)
}

/// Liest eine bereits als regulaer bestaetigte Seite; `None`, wenn sie groesser
/// als [`DIFF_MAX_BYTES`] ist (laut `fstat` ohne zu lesen, sonst beim Lesen).
fn lies_regulaer(fd: OwnedFd, st: &Stat) -> Result<Option<Vec<u8>>, ArbeitskopieFehler> {
    if st.st_size as u64 > DIFF_MAX_BYTES as u64 {
        return Ok(None);
    }
    let (inhalt, zu_gross) = lies_begrenzt(File::from(fd), DIFF_MAX_BYTES as u64).map_err(io)?;
    Ok(if zu_gross { None } else { Some(inhalt) })
}

/// Exklusive, nicht blockierende Sperre einer Arbeitskopie.
///
/// Die Sperre wird beim Herunterfallen der Wache wieder freigegeben.
pub struct SperrWache {
    datei: File,
}

impl Drop for SperrWache {
    fn drop(&mut self) {
        let _ = flock(&self.datei, FlockOperation::Unlock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::ZeilenArt;

    const WC: &str = "wc_0123456789abcdef0123456789abcdef";

    fn schreibe(pfad: &Path, inhalt: &str) {
        fs::create_dir_all(pfad.parent().unwrap()).unwrap();
        fs::write(pfad, inhalt).unwrap();
    }

    /// Eine Datei, die erst nach der Ermittlung als `Neu` in der Basis auftaucht (etwa ein
    /// paralleler Build), wird nie gelesen: die alte Seite bleibt leer, auch unter einem
    /// Teilbaum, den der Basis-Hash ausschliesst (`node_modules`).
    #[test]
    fn neue_datei_liest_keine_nachtraeglich_angelegte_basisdatei() {
        let wurzel = tempfile::tempdir().unwrap();
        let basis_pfad = wurzel.path().join("projekt");
        let daten = wurzel.path().join("daten");
        fs::create_dir_all(&basis_pfad).unwrap();
        fs::create_dir_all(&daten).unwrap();
        schreibe(&basis_pfad.join("a.txt"), "eins\n");
        let ak = Arbeitskopie::anlegen(&daten, WC, &basis_pfad).unwrap();
        for pfad in ["neu.txt", "w/node_modules/pkg/x.js"] {
            schreibe(&ak.oben().join(pfad), "neu\n");
            let oben = oeffne_wurzel(&ak.oben, true).unwrap();
            let basis = oeffne_wurzel(ak.basis(), false).unwrap();
            let roh = ermittle(oben.as_fd(), basis.as_fd(), ak.basis(), &ak.meta).unwrap();
            let eintrag = roh.eintraege.iter().find(|e| e.pfad == pfad).unwrap();
            assert_eq!(eintrag.art, Art::Neu, "{pfad}");
            // Nach der Ermittlung legt die Basis die Datei an.
            schreibe(&basis_pfad.join(pfad), "geheim\n");
            let komp = relative_komponenten(Path::new(pfad)).unwrap();
            let d = ak
                .diff_zum_eintrag(eintrag, &komp, oben.as_fd(), basis.as_fd())
                .unwrap();
            let zeilen: Vec<_> = d.hunks.iter().flat_map(|h| &h.zeilen).collect();
            assert!(!zeilen.is_empty(), "{pfad}");
            assert!(
                zeilen
                    .iter()
                    .all(|z| z.art == ZeilenArt::Hinzugefuegt && !z.text.contains("geheim")),
                "{pfad}: {zeilen:?}"
            );
        }
    }
}
