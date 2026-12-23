//! Live-Datei eines Laufs (Paket R23): fluechtige Textdeltas der Antwort fuer `chat` und
//! Arbeitsflaeche. Das Ledger bleibt die einzige Wahrheit; die Datei gehoert nicht zum
//! Vertrag und wird am Laufende geloescht.
//!
//! Ort: `<KALNOR_DATA>/live/<run_id>.jsonl` (Ordner 0700, Datei 0600, nie ein Symlink).
//! Format (Version 1), ein JSON-Objekt je Zeile:
//!
//! ```text
//! {"v":1,"t":"kopf","run":"run_..."}
//! {"t":"start","seg":0}
//! {"t":"text","seg":0,"d":"Hal"}
//! {"t":"ende","seg":0,"grund":"fertig|abbruch|fehler"}
//! {"t":"gekappt"}
//! ```
//!
//! Ein Segment ist eine Modellanfrage. Der Text der Datei ist bereits durch den
//! Geheimnisfilter gelaufen und zeigt nie mehr als das Ledger.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kalnor_protocol::RunId;
use serde::{Deserialize, Serialize};

/// Version des Dateiformats.
pub const VERSION: u32 = 1;
/// Obergrenze je Lauf; danach `gekappt`.
pub const GRENZE: u64 = 16 * 1024 * 1024;
/// Hoechste Textlaenge eines `text`-Ereignisses in Bytes.
const STUECK_MAX: usize = 8 * 1024;
/// Schreibtakt: spaetestens nach dieser Zeit oder Menge wird geschrieben.
const FLUSH_NACH: Duration = Duration::from_millis(50);
const FLUSH_BYTES: usize = 256;

/// Ein Ereignis der Datei.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum LiveEreignis {
    /// Kopfeintrag zu Beginn einer Live-Datei.
    Kopf {
        /// Formatversion der Live-Datei.
        v: u32,
        /// Lauf-ID als Text.
        run: String,
    },
    /// Beginn eines Antwortsegments.
    Start {
        /// Fortlaufende Segmentnummer.
        seg: u64,
    },
    /// Textdelta innerhalb eines Segments.
    Text {
        /// Zugehoerige Segmentnummer.
        seg: u64,
        /// Sichtbares Textstueck nach Geheimnisfilterung.
        d: String,
    },
    /// Abschluss eines Antwortsegments.
    Ende {
        /// Zugehoerige Segmentnummer.
        seg: u64,
        /// Abschlussgrund (`fertig`, `abbruch` oder `fehler`).
        grund: String,
    },
    /// Datei hat die Groessengrenze erreicht; weitere Deltas fehlen.
    Gekappt,
}

/// Ordner der Live-Dateien.
#[must_use]
pub fn verzeichnis(wurzel: &Path) -> PathBuf {
    wurzel.join("live")
}

/// Pfad der Live-Datei eines Laufs.
#[must_use]
pub fn pfad(wurzel: &Path, run_id: &RunId) -> PathBuf {
    verzeichnis(wurzel).join(format!("{run_id}.jsonl"))
}

/// Loescht die Live-Datei eines Laufs (fehlende Datei ist kein Fehler).
pub fn loeschen(wurzel: &Path, run_id: &RunId) {
    let _ = std::fs::remove_file(pfad(wurzel, run_id));
}

/// Lauf-IDs aller vorhandenen Live-Dateien (Aufraeumen verwaister Dateien).
#[must_use]
pub fn vorhandene(wurzel: &Path) -> Vec<RunId> {
    let Ok(liste) = std::fs::read_dir(verzeichnis(wurzel)) else {
        return Vec::new();
    };
    liste
        .filter_map(Result::ok)
        .filter_map(|eintrag| {
            let name = eintrag.file_name().into_string().ok()?;
            RunId::parse(name.strip_suffix(".jsonl")?).ok()
        })
        .collect()
}

/// Schreiber der Live-Datei (im Lauf-Prozess, ein Faden).
pub struct LiveDatei {
    datei: File,
    wartend: Vec<u8>,
    geschrieben: u64,
    gekappt: bool,
    letzter_flush: Instant,
}

impl LiveDatei {
    /// Legt Ordner und Datei neu an (`create_new`); ein Fehler heisst: kein Live.
    ///
    /// # Errors
    ///
    /// Liefert `std::io::Error`, wenn das Live-Verzeichnis nicht angelegt oder
    /// die Datei nicht exklusiv erstellt werden kann.
    pub fn oeffnen(wurzel: &Path, run_id: &RunId) -> std::io::Result<LiveDatei> {
        let ordner = verzeichnis(wurzel);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&ordner)?;
        let datei = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(pfad(wurzel, run_id))?;
        let mut live = LiveDatei {
            datei,
            wartend: Vec::new(),
            geschrieben: 0,
            gekappt: false,
            letzter_flush: Instant::now(),
        };
        live.zeile(&LiveEreignis::Kopf {
            v: VERSION,
            run: run_id.to_string(),
        });
        live.leeren();
        Ok(live)
    }

    fn zeile(&mut self, ereignis: &LiveEreignis) {
        if self.gekappt {
            return;
        }
        let Ok(mut text) = serde_json::to_string(ereignis) else {
            return;
        };
        text.push('\n');
        if self.geschrieben + self.wartend.len() as u64 + text.len() as u64 > GRENZE {
            self.gekappt = true;
            if let Ok(mut ende) = serde_json::to_string(&LiveEreignis::Gekappt) {
                ende.push('\n');
                self.wartend.extend_from_slice(ende.as_bytes());
            }
            self.leeren();
            return;
        }
        self.wartend.extend_from_slice(text.as_bytes());
    }

    fn leeren(&mut self) {
        if self.wartend.is_empty() {
            self.letzter_flush = Instant::now();
            return;
        }
        // Ein Schreibfehler schaltet nur das Live ab; der Lauf laeuft weiter.
        if self.datei.write_all(&self.wartend).is_err() {
            self.gekappt = true;
        }
        self.geschrieben += self.wartend.len() as u64;
        self.wartend.clear();
        self.letzter_flush = Instant::now();
    }

    fn faellig(&mut self) {
        if self.wartend.len() >= FLUSH_BYTES || self.letzter_flush.elapsed() >= FLUSH_NACH {
            self.leeren();
        }
    }

    /// Beginn eines Segments (einer Modellanfrage); schreibt sofort.
    pub fn start(&mut self, seg: u64) {
        self.zeile(&LiveEreignis::Start { seg });
        self.leeren();
    }

    /// Sichtbarer Text; lange Texte werden an Zeichengrenzen zerlegt.
    pub fn text(&mut self, seg: u64, d: &str) {
        let mut rest = d;
        while !rest.is_empty() {
            let mut ende = rest.len().min(STUECK_MAX);
            while !rest.is_char_boundary(ende) {
                ende -= 1;
            }
            self.zeile(&LiveEreignis::Text {
                seg,
                d: rest[..ende].to_owned(),
            });
            rest = &rest[ende..];
        }
        self.faellig();
    }

    /// Takt des Aufrufers: schreibt Wartendes, wenn die Frist abgelaufen ist.
    pub fn takt(&mut self) {
        self.faellig();
    }

    /// Ende eines Segments (`fertig`, `abbruch`, `fehler`); schreibt sofort.
    pub fn ende(&mut self, seg: u64, grund: &str) {
        self.zeile(&LiveEreignis::Ende {
            seg,
            grund: grund.to_owned(),
        });
        self.leeren();
    }
}

impl Drop for LiveDatei {
    fn drop(&mut self) {
        self.leeren();
    }
}

/// Ergebnis eines Lesevorgangs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lesung {
    /// Neuer Byte-Offset (nach der letzten vollstaendigen Zeile).
    pub offset: u64,
    /// Gelesene Ereignisse in Dateireihenfolge.
    pub ereignisse: Vec<LiveEreignis>,
    /// Die Datei existiert (noch).
    pub vorhanden: bool,
}

/// Liest ab `offset` hoechstens `max_bytes` bis zur letzten vollstaendigen Zeile. Eine
/// fehlende Datei, ein Symlink oder etwas anderes als eine Datei ergibt `vorhanden: false`.
#[must_use]
pub fn lesen(wurzel: &Path, run_id: &RunId, offset: u64, max_bytes: usize) -> Lesung {
    let leer = |vorhanden| Lesung {
        offset,
        ereignisse: Vec::new(),
        vorhanden,
    };
    let pfad = pfad(wurzel, run_id);
    match std::fs::symlink_metadata(&pfad) {
        Ok(meta) if meta.file_type().is_file() => {}
        _ => return leer(false),
    }
    // O_NOFOLLOW: auch zwischen Pruefung und Oeffnen kein Symlink.
    let Ok(mut datei) = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&pfad)
    else {
        return leer(false);
    };
    let Ok(laenge) = datei.metadata().map(|meta| meta.len()) else {
        return leer(true);
    };
    if offset >= laenge || datei.seek(SeekFrom::Start(offset)).is_err() {
        return leer(true);
    }
    let mut puffer = Vec::new();
    let gelesen = datei
        .take(max_bytes as u64)
        .read_to_end(&mut puffer)
        .unwrap_or(0);
    puffer.truncate(gelesen);
    let Some(ende) = puffer.iter().rposition(|&b| b == b'\n') else {
        return leer(true);
    };
    let ereignisse = puffer[..ende]
        .split(|&b| b == b'\n')
        .filter_map(|zeile| serde_json::from_slice::<LiveEreignis>(zeile).ok())
        .collect();
    Lesung {
        offset: offset + ende as u64 + 1,
        ereignisse,
        vorhanden: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> RunId {
        RunId::parse("run_11111111111111111111111111111111").expect("run")
    }

    #[test]
    fn schreiben_und_lesen_mit_offset_und_rechten() {
        use std::os::unix::fs::PermissionsExt as _;
        let ort = tempfile::tempdir().expect("tmp");
        let mut live = LiveDatei::oeffnen(ort.path(), &run()).expect("offen");
        assert!(
            LiveDatei::oeffnen(ort.path(), &run()).is_err(),
            "create_new"
        );
        live.start(0);
        live.text(0, "Hallo ");
        live.text(0, "Wel\u{fc}t \u{1f44b}");
        live.ende(0, "fertig");
        let ordner = std::fs::metadata(verzeichnis(ort.path())).expect("dir");
        assert_eq!(ordner.permissions().mode() & 0o777, 0o700);
        let datei = std::fs::metadata(pfad(ort.path(), &run())).expect("datei");
        assert_eq!(datei.permissions().mode() & 0o777, 0o600);
        let l = lesen(ort.path(), &run(), 0, 64 * 1024);
        assert!(l.vorhanden);
        assert_eq!(l.ereignisse.len(), 5);
        assert!(matches!(l.ereignisse[0], LiveEreignis::Kopf { v: 1, .. }));
        let text: String = l
            .ereignisse
            .iter()
            .filter_map(|e| match e {
                LiveEreignis::Text { d, .. } => Some(d.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hallo Wel\u{fc}t \u{1f44b}");
        // Weiterlesen ab dem Offset liefert nichts; eine Teilzeile wird nicht gelesen.
        assert!(
            lesen(ort.path(), &run(), l.offset, 1024)
                .ereignisse
                .is_empty()
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(pfad(ort.path(), &run()))
            .and_then(|mut f| f.write_all(b"{\"t\":\"text\",\"seg\":1,\"d\":\"te"))
            .expect("anhaengen");
        assert!(
            lesen(ort.path(), &run(), l.offset, 1024)
                .ereignisse
                .is_empty()
        );
        // Kleine max_bytes: es wird bis zur letzten ganzen Zeile gelesen.
        let klein = lesen(ort.path(), &run(), 0, 40);
        assert!(klein.offset <= 40 && klein.ereignisse.len() < 5);
        loeschen(ort.path(), &run());
        assert!(!lesen(ort.path(), &run(), 0, 1024).vorhanden);
    }

    #[test]
    fn lange_texte_werden_zerlegt_und_die_grenze_kappt() {
        let ort = tempfile::tempdir().expect("tmp");
        let mut live = LiveDatei::oeffnen(ort.path(), &run()).expect("offen");
        let lang = "\u{e4}".repeat(STUECK_MAX);
        live.text(0, &lang);
        live.ende(0, "fertig");
        let l = lesen(ort.path(), &run(), 0, 1024 * 1024);
        let teile: Vec<&String> = l
            .ereignisse
            .iter()
            .filter_map(|e| match e {
                LiveEreignis::Text { d, .. } => Some(d),
                _ => None,
            })
            .collect();
        assert!(teile.len() >= 2 && teile.iter().all(|t| t.len() <= STUECK_MAX));
        assert_eq!(teile.iter().map(|t| t.as_str()).collect::<String>(), lang);
        // Grenze: nach 16 MiB steht `gekappt`, danach wird nichts mehr geschrieben.
        let mut live2 = LiveDatei::oeffnen(
            ort.path(),
            &RunId::parse("run_22222222222222222222222222222222").expect("r"),
        )
        .expect("offen");
        let stueck = "x".repeat(STUECK_MAX);
        for _ in 0..(GRENZE as usize / STUECK_MAX + 8) {
            live2.text(0, &stueck);
        }
        live2.ende(0, "fertig");
        drop(live2);
        let groesse = std::fs::metadata(pfad(
            ort.path(),
            &RunId::parse("run_22222222222222222222222222222222").expect("r"),
        ))
        .expect("meta")
        .len();
        assert!(groesse <= GRENZE + 64, "{groesse}");
    }

    #[test]
    fn symlink_und_fremde_namen_werden_nicht_gelesen() {
        let ort = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(verzeichnis(ort.path())).expect("dir");
        let ziel = ort.path().join("ziel.txt");
        std::fs::write(&ziel, "{\"t\":\"gekappt\"}\n").expect("ziel");
        std::os::unix::fs::symlink(&ziel, pfad(ort.path(), &run())).expect("symlink");
        assert!(!lesen(ort.path(), &run(), 0, 1024).vorhanden);
        std::fs::write(verzeichnis(ort.path()).join("irgendwas.jsonl"), "x").expect("x");
        assert_eq!(vorhandene(ort.path()), vec![run()]);
    }
}
