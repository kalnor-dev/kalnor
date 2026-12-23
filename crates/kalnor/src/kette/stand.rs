//! Stand-Identitaet (Spec "Stand-Identitaet") aus Sicht der Kette: Basis-Baum-Hash,
//! Kandidaten-Hash, Entfernen ignorierter Eintraege und die Pfadpruefung eines
//! Schritts. Die Hash-Bildung selbst liegt in `kalnor-workcopy`.

use std::path::Path;

use kalnor_workcopy::{
    Arbeitskopie, BasisBaum, KandidatStand, SperrWache, basis_baum, basis_baum_sha256,
};

use super::pfadregel::{Pfadverstoss, unterschied_pruefen};

/// Fehler der Standpruefung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StandFehler {
    /// Der echte Arbeitsordner hat sich seit dem Kettenstart veraendert
    /// (Ende `error`, Grund `base_changed`).
    BasisGeaendert {
        /// Hash beim Kettenstart.
        erwartet: String,
        /// Aktueller Hash.
        ist: String,
    },
    /// Der Kandidat ist ein anderer als der geprueften und reviewten.
    KandidatAbweichend {
        /// Erwarteter Kandidaten-Hash.
        erwartet: String,
        /// Aktueller Kandidaten-Hash.
        ist: String,
    },
    /// Der Hash liess sich nicht bilden (etwa Grenze 2 GiB / 200.000 Dateien).
    Ermittlung(String),
}

impl std::fmt::Display for StandFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BasisGeaendert { .. } => write!(
                f,
                "Der Arbeitsordner hat sich seit dem Start der Kette geändert (base_changed)"
            ),
            Self::KandidatAbweichend { .. } => write!(
                f,
                "Der Kandidat weicht vom geprüften Stand ab (Prüfung, Review und Ready \
                 brauchen denselben Kandidaten-Hash)"
            ),
            Self::Ermittlung(text) => write!(f, "Stand nicht ermittelbar: {text}"),
        }
    }
}

impl std::error::Error for StandFehler {}

/// Basis-Baum des echten Arbeitsordners beim Kettenstart: Hash und Zaehler desselben
/// Laufs (die Zaehler sind die Ordnermerkmale des Routers, ohne Mehrkosten). Der
/// Hash ist byte-gleich zu [`basis_hash`].
///
/// # Errors
///
/// Gibt [`StandFehler::Ermittlung`] zurueck, wenn der Basis-Baum nicht ermittelt werden kann.
pub fn basis_baum_start(ordner: &Path) -> Result<BasisBaum, StandFehler> {
    basis_baum(ordner).map_err(|fehler| StandFehler::Ermittlung(fehler.to_string()))
}

/// Basis-Baum-Hash des echten Arbeitsordners (Startfehler ueber der Grenze).
///
/// # Errors
///
/// Gibt [`StandFehler::Ermittlung`] zurueck, wenn der Hash nicht berechnet werden kann.
pub fn basis_hash(ordner: &Path) -> Result<String, StandFehler> {
    basis_baum_sha256(ordner).map_err(|fehler| StandFehler::Ermittlung(fehler.to_string()))
}

/// Prueft, dass der Arbeitsordner noch den erwarteten Basis-Baum-Hash hat.
///
/// # Errors
///
/// Gibt [`StandFehler::BasisGeaendert`] bei abweichendem Hash oder [`StandFehler::Ermittlung`] bei Lesefehlern zurueck.
pub fn basis_pruefen(ordner: &Path, erwartet: &str) -> Result<(), StandFehler> {
    let ist = basis_hash(ordner)?;
    if ist == erwartet {
        Ok(())
    } else {
        Err(StandFehler::BasisGeaendert {
            erwartet: erwartet.to_owned(),
            ist,
        })
    }
}

/// Kandidatenstand samt Kandidaten-Hash (`candidate_sha256`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Momentaufnahme {
    /// Stand der Aenderungsliste.
    pub stand: KandidatStand,
    /// `candidate_sha256`: Basis-Baum-Hash plus Hash der Aenderungsliste.
    pub candidate_sha256: String,
}

/// Nimmt den Kandidatenstand der Arbeitskopie auf.
///
/// # Errors
///
/// Gibt [`StandFehler::Ermittlung`] zurueck, wenn der Kandidatenstand nicht lesbar ist.
pub fn momentaufnahme(ak: &Arbeitskopie, basis_hash: &str) -> Result<Momentaufnahme, StandFehler> {
    let stand = ak
        .kandidat_stand()
        .map_err(|fehler| StandFehler::Ermittlung(fehler.to_string()))?;
    let candidate_sha256 = stand.sha256(basis_hash);
    Ok(Momentaufnahme {
        stand,
        candidate_sha256,
    })
}

/// Prueft, dass der Kandidat noch derselbe ist (Pruefung, Review und Ready).
///
/// # Errors
///
/// Gibt [`StandFehler::KandidatAbweichend`] bei abweichendem Hash oder [`StandFehler::Ermittlung`] bei Lesefehlern zurueck.
pub fn kandidat_pruefen(
    ak: &Arbeitskopie,
    basis_hash: &str,
    erwartet: &str,
) -> Result<(), StandFehler> {
    let jetzt = momentaufnahme(ak, basis_hash)?;
    if jetzt.candidate_sha256 == erwartet {
        Ok(())
    } else {
        Err(StandFehler::KandidatAbweichend {
            erwartet: erwartet.to_owned(),
            ist: jetzt.candidate_sha256,
        })
    }
}

/// Entfernt vor dem Pruefen alle ignorierten Eintraege aus der Arbeitskopie und
/// liefert deren Pfade fuer das Ereignis (der Aufrufer haelt die Sperre).
///
/// # Errors
///
/// Gibt [`StandFehler::Ermittlung`] zurueck, wenn das Bereinigen fehlschlaegt.
pub fn ignorierte_entfernen(
    ak: &Arbeitskopie,
    sperre: &SperrWache,
) -> Result<Vec<String>, StandFehler> {
    ak.ignorierte_entfernen(sperre)
        .map_err(|fehler| StandFehler::Ermittlung(fehler.to_string()))
}

/// Fehler der Pfadpruefung eines Schritts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchrittPfadFehler {
    /// Ein Pfad liegt ausserhalb der erlaubten Menge (Ende `error`,
    /// Ergebnis `path_violation`; der Kandidat wird nicht geprueft und nicht reviewt).
    Verstoss(Pfadverstoss),
    /// Der Unterschied liess sich nicht vollstaendig ermitteln: Abbruch.
    Ermittlung(String),
}

impl std::fmt::Display for SchrittPfadFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Verstoss(verstoss) => write!(f, "{verstoss}"),
            Self::Ermittlung(text) => {
                write!(
                    f,
                    "Unterschied zum Stand vor dem Schritt nicht ermittelbar: {text}"
                )
            }
        }
    }
}

impl std::error::Error for SchrittPfadFehler {}

/// Prueft nach einem Schrittlauf den Unterschied gegenueber dem Stand vor dem
/// Schritt gegen die erlaubten Praefixe (inklusive Loeschungen mit Nachfahren).
///
/// # Errors
///
/// Gibt [`SchrittPfadFehler::Verstoss`] bei unerlaubten/blockierten Pfaden oder [`SchrittPfadFehler::Ermittlung`] bei Lesefehlern zurueck.
pub fn schritt_pfade_pruefen(
    ak: &Arbeitskopie,
    vorher: &KandidatStand,
    erlaubt: &[String],
) -> Result<(), SchrittPfadFehler> {
    let nachher = ak
        .kandidat_stand()
        .map_err(|fehler| SchrittPfadFehler::Ermittlung(fehler.to_string()))?;
    // Jeder blockierte Eintrag (Symlink, Sonderdatei, .git, ...) ist sofort ein
    // Verstoss, unabhaengig vom Praefix und davon, ob er im Unterschied liegt: die
    // Arbeitskopie uebernimmt ihn nie.
    let mut blockiert: Vec<String> = nachher
        .entries
        .iter()
        .filter(|e| e.blocked)
        .map(|e| format!("{} (nicht übernehmbar)", e.path))
        .collect();
    if !blockiert.is_empty() {
        let gesamt = blockiert.len();
        blockiert.truncate(20);
        return Err(SchrittPfadFehler::Verstoss(Pfadverstoss {
            pfade: blockiert,
            gesamt,
        }));
    }
    let betroffen = ak
        .unterschied_pfade(vorher)
        .map_err(|fehler| SchrittPfadFehler::Ermittlung(fehler.to_string()))?;
    unterschied_pruefen(erlaubt, &betroffen).map_err(SchrittPfadFehler::Verstoss)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const WC: &str = "wc_0123456789abcdef0123456789abcdef";

    struct Umgebung {
        _wurzel: tempfile::TempDir,
        basis: std::path::PathBuf,
        ak: Arbeitskopie,
    }

    fn umgebung() -> Umgebung {
        let wurzel = tempfile::tempdir().unwrap();
        let basis = wurzel.path().join("projekt");
        let daten = wurzel.path().join("daten");
        fs::create_dir_all(basis.join("src")).unwrap();
        fs::create_dir_all(basis.join(".kalnor")).unwrap();
        fs::create_dir_all(&daten).unwrap();
        fs::write(basis.join("src/a.rs"), "a").unwrap();
        fs::write(basis.join("README.md"), "r").unwrap();
        fs::write(
            basis.join(".kalnor/checks.json"),
            r#"{"version":1,"checks":[]}"#,
        )
        .unwrap();
        let ak = Arbeitskopie::anlegen(&daten, WC, &basis).unwrap();
        Umgebung {
            _wurzel: wurzel,
            basis,
            ak,
        }
    }

    fn schreibe(u: &Umgebung, pfad: &str, inhalt: &str) {
        let ziel = u.ak.oben().join(pfad);
        fs::create_dir_all(ziel.parent().unwrap()).unwrap();
        fs::write(ziel, inhalt).unwrap();
    }

    #[test]
    fn basisaenderung_an_nicht_geaenderter_datei_wird_erkannt() {
        let u = umgebung();
        let hash = basis_hash(&u.basis).unwrap();
        basis_pruefen(&u.basis, &hash).unwrap();
        // Die Arbeitskopie fasst README.md nie an; trotzdem aendert sich die Basis.
        fs::write(u.basis.join("README.md"), "geaendert").unwrap();
        assert!(matches!(
            basis_pruefen(&u.basis, &hash),
            Err(StandFehler::BasisGeaendert { .. })
        ));
    }

    #[test]
    fn kandidat_aenderung_zwischen_pruefen_und_ready_wird_erkannt() {
        let u = umgebung();
        let hash = basis_hash(&u.basis).unwrap();
        schreibe(&u, "src/neu.rs", "n");
        let m = momentaufnahme(&u.ak, &hash).unwrap();
        kandidat_pruefen(&u.ak, &hash, &m.candidate_sha256).unwrap();
        schreibe(&u, "src/neu.rs", "anders");
        assert!(matches!(
            kandidat_pruefen(&u.ak, &hash, &m.candidate_sha256),
            Err(StandFehler::KandidatAbweichend { .. })
        ));
    }

    #[test]
    fn manipulierte_pruefdefinition_ist_ein_pfadverstoss() {
        let u = umgebung();
        let erlaubt = vec!["src".to_owned()];
        let vorher = u.ak.kandidat_stand().unwrap();
        schreibe(&u, "src/ok.rs", "ok");
        schritt_pfade_pruefen(&u.ak, &vorher, &erlaubt).unwrap();
        let vorher = u.ak.kandidat_stand().unwrap();
        schreibe(
            &u,
            ".kalnor/checks.json",
            r#"{"version":1,"checks":[{"label":"x","argv":["true"]}]}"#,
        );
        match schritt_pfade_pruefen(&u.ak, &vorher, &["src".into(), ".kalnor".into()]) {
            Err(SchrittPfadFehler::Verstoss(v)) => assert_eq!(v.pfade, [".kalnor/checks.json"]),
            anderes => panic!("{anderes:?}"),
        }
    }

    #[test]
    fn schritt_prueft_nur_den_unterschied_zum_stand_vor_dem_schritt() {
        let u = umgebung();
        // Vorheriger Schritt hat ausserhalb geschrieben (wurde dort schon gemeldet).
        schreibe(&u, "README.md", "r2");
        let vorher = u.ak.kandidat_stand().unwrap();
        schreibe(&u, "src/neu.rs", "n");
        schritt_pfade_pruefen(&u.ak, &vorher, &["src".to_owned()]).unwrap();
        // Dieselbe Aenderung gegen einen Stand davor waere ein Verstoss.
        let leer = Arbeitskopie::anlegen(
            u.ak.daten_wurzel(),
            "wc_ffffffffffffffffffffffffffffffff",
            &u.basis,
        )
        .unwrap()
        .kandidat_stand()
        .unwrap();
        assert!(schritt_pfade_pruefen(&u.ak, &leer, &["src".to_owned()]).is_err());
    }

    #[test]
    fn blockierte_eintraege_sind_immer_ein_verstoss_auch_im_erlaubten_praefix() {
        let u = umgebung();
        let vorher = u.ak.kandidat_stand().unwrap();
        // Symlink innerhalb des erlaubten Praefixes.
        std::fs::create_dir_all(u.ak.oben().join("src")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", u.ak.oben().join("src/link")).unwrap();
        match schritt_pfade_pruefen(&u.ak, &vorher, &["src".to_owned()]) {
            Err(SchrittPfadFehler::Verstoss(v)) => {
                assert_eq!(v.pfade, ["src/link (nicht übernehmbar)"]);
            }
            anderes => panic!("{anderes:?}"),
        }
        // Auch wenn der Symlink schon im Stand vor dem Schritt lag: er bleibt blockiert.
        let mit_link = u.ak.kandidat_stand().unwrap();
        assert!(schritt_pfade_pruefen(&u.ak, &mit_link, &["src".to_owned()]).is_err());
        // Sonderdatei (FIFO).
        std::fs::remove_file(u.ak.oben().join("src/link")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            u.ak.oben().join("src/fifo"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let leer = Arbeitskopie::anlegen(
            u.ak.daten_wurzel(),
            "wc_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            &u.basis,
        )
        .unwrap()
        .kandidat_stand()
        .unwrap();
        assert!(matches!(
            schritt_pfade_pruefen(&u.ak, &leer, &["src".to_owned()]),
            Err(SchrittPfadFehler::Verstoss(_))
        ));
    }

    #[test]
    fn ordnerloeschung_mit_nachfahren_ausserhalb_ist_ein_verstoss() {
        let u = umgebung();
        // src/ wird geloescht (Whiteout), erlaubt ist nur src/a.rs: src/x.rs ginge mit.
        fs::write(u.basis.join("src/x.rs"), "x").unwrap();
        let vorher = u.ak.kandidat_stand().unwrap();
        use rustix::fs::{CWD, FileType, Mode, mknodat};
        mknodat(
            CWD,
            u.ak.oben().join("src"),
            FileType::CharacterDevice,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        match schritt_pfade_pruefen(&u.ak, &vorher, &["src/a.rs".to_owned()]) {
            Err(SchrittPfadFehler::Verstoss(v)) => {
                assert_eq!(v.pfade, ["src", "src/x.rs"]);
            }
            anderes => panic!("{anderes:?}"),
        }
        // Ist der ganze Ordner erlaubt, ist die Loeschung in Ordnung.
        schritt_pfade_pruefen(&u.ak, &vorher, &["src".to_owned()]).unwrap();
    }

    #[test]
    fn ignorierte_dateien_verfaelschen_den_kandidaten_nicht() {
        let u = umgebung();
        let hash = basis_hash(&u.basis).unwrap();
        let sauber = momentaufnahme(&u.ak, &hash).unwrap();
        // Ohne Git-Arbeitsbaum gilt die feste Liste: node_modules ist ignoriert.
        schreibe(&u, "node_modules/x/index.js", "x");
        let wache = u.ak.sperren().unwrap();
        let mit = momentaufnahme(&u.ak, &hash).unwrap();
        assert_eq!(mit.candidate_sha256, sauber.candidate_sha256);
        assert_eq!(mit.stand.ignored, ["node_modules/x/index.js"]);
        let entfernt = ignorierte_entfernen(&u.ak, &wache).unwrap();
        assert_eq!(entfernt, ["node_modules/x/index.js"]);
        assert!(!u.ak.oben().join("node_modules/x/index.js").exists());
    }
}
