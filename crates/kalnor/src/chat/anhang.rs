//! `@pfad` in Eingaben von `kalnor chat`: haengt Datei- oder Ordnerinhalt an
//! den Auftrag. Alles bleibt im Arbeitsordner; Pfadangriffe lehnen die ganze
//! Eingabe ab, ein unbekannter Pfad bleibt Text.

use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

/// Obergrenze je Datei.
pub const DATEI_MAX: u64 = 256 * 1024;
/// Obergrenze aller Anhaenge einer Eingabe.
pub const GESAMT_MAX: u64 = 1024 * 1024;
/// Obergrenze der Eintraege einer Ordnerliste.
pub const ORDNER_MAX: usize = 200;

/// Ergebnis der Aufloesung.
#[derive(Debug, PartialEq, Eq)]
pub struct Aufloesung {
    /// Auftrag samt angehaengtem Inhalt.
    pub auftrag: String,
    /// Relative Pfade der angehaengten Dateien und Ordner.
    pub angehaengt: Vec<String>,
    /// Bilddateien für den Auftrag.
    pub bilder: Vec<PathBuf>,
    /// Pfade, die es nicht gibt (bleiben Text).
    pub unbekannt: Vec<String>,
}

/// Findet `@pfad`-Marken: `@` am Zeilenanfang oder nach Leerraum, danach ein
/// Pfad ohne Leerraum oder in Anfuehrungszeichen (`@"mit Leerzeichen"`).
fn marken(text: &str) -> Vec<String> {
    let zeichen: Vec<char> = text.chars().collect();
    let mut treffer = Vec::new();
    let mut i = 0;
    while i < zeichen.len() {
        let am_anfang = i == 0 || zeichen[i - 1].is_whitespace();
        if zeichen[i] == '@' && am_anfang && i + 1 < zeichen.len() {
            let mut j = i + 1;
            let pfad: String = if zeichen[j] == '"' {
                j += 1;
                let start = j;
                while j < zeichen.len() && zeichen[j] != '"' {
                    j += 1;
                }
                let pfad = zeichen[start..j].iter().collect();
                j = (j + 1).min(zeichen.len());
                pfad
            } else {
                let start = j;
                while j < zeichen.len() && !zeichen[j].is_whitespace() {
                    j += 1;
                }
                zeichen[start..j].iter().collect()
            };
            if !pfad.is_empty() {
                treffer.push(pfad);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    treffer
}

/// Zerlegt einen Pfad lexikalisch und lehnt `..` ab.
fn relativ_im_arbeitsordner(roh: &str, wurzel: &Path) -> Result<PathBuf, String> {
    if roh.contains('\0') {
        return Err(format!("@{roh}: ungültiges Zeichen im Pfad"));
    }
    let pfad = Path::new(roh);
    if pfad.components().any(|teil| teil == Component::ParentDir) {
        return Err(format!("@{roh}: `..` ist nicht erlaubt"));
    }
    if pfad.is_absolute() {
        // Absolute Pfade nur, wenn sie lexikalisch im Arbeitsordner liegen.
        return pfad
            .strip_prefix(wurzel)
            .map(Path::to_path_buf)
            .map_err(|_| format!("@{roh}: außerhalb des Arbeitsordners"));
    }
    Ok(pfad.to_path_buf())
}

/// Ein aufgeloester Pfad: kanonisch und innerhalb der Wurzel.
enum Ziel {
    Fehlt,
    Da(PathBuf),
}

fn aufloesen_einzeln(roh: &str, wurzel: &Path) -> Result<Ziel, String> {
    let relativ = relativ_im_arbeitsordner(roh, wurzel)?;
    let voll = wurzel.join(&relativ);
    match fs::symlink_metadata(&voll) {
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => return Ok(Ziel::Fehlt),
        Err(fehler) => return Err(format!("@{roh}: {fehler}")),
        Ok(_) => {}
    }
    let kanonisch = fs::canonicalize(&voll).map_err(|fehler| format!("@{roh}: {fehler}"))?;
    if !kanonisch.starts_with(wurzel) {
        return Err(format!(
            "@{roh}: außerhalb des Arbeitsordners (Symlink hinaus?)"
        ));
    }
    Ok(Ziel::Da(kanonisch))
}

/// Liest eine Textdatei mit Grenze; kein Binaerinhalt, keine Sonderdatei.
fn datei_lesen(pfad: &Path, anzeige: &str, rest: u64) -> Result<String, String> {
    let meta = fs::metadata(pfad).map_err(|fehler| format!("@{anzeige}: {fehler}"))?;
    if !meta.is_file() {
        return Err(format!("@{anzeige}: keine reguläre Datei"));
    }
    if meta.len() > DATEI_MAX {
        return Err(format!(
            "@{anzeige}: zu groß ({} KiB, erlaubt {} KiB je Datei)",
            meta.len().div_ceil(1024),
            DATEI_MAX / 1024
        ));
    }
    if meta.len() > rest {
        return Err(format!(
            "@{anzeige}: Anhänge überschreiten zusammen {} KiB",
            GESAMT_MAX / 1024
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(pfad)
        .and_then(|datei| datei.take(DATEI_MAX + 1).read_to_end(&mut bytes))
        .map_err(|fehler| format!("@{anzeige}: {fehler}"))?;
    if bytes.len() as u64 > DATEI_MAX {
        return Err(format!("@{anzeige}: zu groß"));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| format!("@{anzeige}: keine UTF-8-Textdatei"))?;
    if text.contains('\0') {
        return Err(format!("@{anzeige}: keine Textdatei"));
    }
    Ok(text)
}

/// Listet einen Ordner (eine Ebene, Symlinks nur genannt, nie gefolgt).
fn ordner_liste(pfad: &Path, anzeige: &str) -> Result<String, String> {
    let mut namen = Vec::new();
    for eintrag in fs::read_dir(pfad).map_err(|fehler| format!("@{anzeige}: {fehler}"))? {
        let eintrag = eintrag.map_err(|fehler| format!("@{anzeige}: {fehler}"))?;
        let art = eintrag
            .file_type()
            .map_err(|fehler| format!("@{anzeige}: {fehler}"))?;
        let mut name = eintrag.file_name().to_string_lossy().into_owned();
        if art.is_dir() {
            name.push('/');
        } else if art.is_symlink() {
            name.push('@');
        }
        namen.push(name);
    }
    namen.sort();
    let mehr = namen.len().saturating_sub(ORDNER_MAX);
    namen.truncate(ORDNER_MAX);
    let mut text = namen.join("\n");
    if mehr > 0 {
        text.push_str(&format!("\n... und {mehr} weitere"));
    }
    Ok(text)
}

/// Loest alle `@pfad`-Marken von `eingabe` relativ zu `wurzel` auf.
///
/// `wurzel` muss ein kanonischer Pfad sein. Ein Pfadangriff (`..`, absoluter
/// Pfad ausserhalb, Symlink hinaus, zu grosse Textdatei, unbekanntes Binärformat) ergibt `Err`; ein
/// nicht vorhandener Pfad bleibt Text und steht in `unbekannt`.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn eine Pfadmarke `wurzel` verlässt, ein Symlink
/// hinausführt, eine Datei zu groß oder ein Binärformat nicht zugelassen ist.
pub fn aufloesen(eingabe: &str, wurzel: &Path) -> Result<Aufloesung, String> {
    let mut auftrag = eingabe.to_owned();
    let mut angehaengt: Vec<String> = Vec::new();
    let mut unbekannt = Vec::new();
    let mut bilder = Vec::new();
    let mut belegt = 0_u64;
    let mut gesehen: Vec<PathBuf> = Vec::new();
    for roh in marken(eingabe) {
        let mut kandidaten = vec![roh.clone()];
        let ohne_satzzeichen = roh.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        if ohne_satzzeichen != roh && !ohne_satzzeichen.is_empty() {
            kandidaten.push(ohne_satzzeichen.to_owned());
        }
        let mut gefunden = None;
        for kandidat in &kandidaten {
            if let Ziel::Da(pfad) = aufloesen_einzeln(kandidat, wurzel)? {
                gefunden = Some((kandidat.clone(), pfad));
                break;
            }
        }
        let Some((name, pfad)) = gefunden else {
            unbekannt.push(roh);
            continue;
        };
        if gesehen.contains(&pfad) {
            continue;
        }
        let anzeige = pfad
            .strip_prefix(wurzel)
            .map(|rel| rel.display().to_string())
            .unwrap_or(name);
        let anzeige = if anzeige.is_empty() {
            ".".to_owned()
        } else {
            anzeige
        };
        if pfad.is_dir() {
            let liste = ordner_liste(&pfad, &anzeige)?;
            auftrag.push_str(&format!(
                "\n\n--- Anhang: Ordner {anzeige}/ ---\n{liste}\n--- Ende Anhang ---"
            ));
        } else if pfad
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif"
                )
            })
        {
            bilder.push(pfad.clone());
        } else {
            let text = datei_lesen(&pfad, &anzeige, GESAMT_MAX.saturating_sub(belegt))?;
            belegt += text.len() as u64;
            auftrag.push_str(&format!(
                "\n\n--- Anhang: {anzeige} ({} Bytes) ---\n{text}\n--- Ende Anhang ---",
                text.len()
            ));
        }
        gesehen.push(pfad);
        angehaengt.push(anzeige);
    }
    Ok(Aufloesung {
        auftrag,
        angehaengt,
        bilder,
        unbekannt,
    })
}

/// Liest ein PNG aus der lokalen Linux-Zwischenablage.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn weder `wl-paste` noch `xclip` ein gültiges PNG
/// innerhalb des Größenlimits liefern oder die temporäre Datei nicht geschrieben werden kann.
pub fn zwischenablage() -> Result<tempfile::NamedTempFile, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    for (programm, args) in [
        ("wl-paste", &["--no-newline", "--type", "image/png"][..]),
        (
            "xclip",
            &["-selection", "clipboard", "-target", "image/png", "-out"][..],
        ),
    ] {
        let Ok(mut kind) = Command::new("timeout")
            .args(["--kill-after=1s", "3s", programm])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let mut bytes = Vec::new();
        let lesen = kind.stdout.take().map(|kanal| {
            kanal
                .take(crate::bilder::BILD_MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        });
        if bytes.len() > crate::bilder::BILD_MAX_BYTES {
            let _ = kind.wait();
            return Err("Das Bild in der Zwischenablage ist größer als 5 MiB.".to_owned());
        }
        let status = kind.wait();
        if matches!(lesen, Some(Ok(_))) && status.is_ok_and(|status| status.success()) {
            let (bild, _, _) = crate::bilder::bereinigen(&bytes)?;
            let mut datei = tempfile::NamedTempFile::new().map_err(|fehler| fehler.to_string())?;
            datei
                .write_all(&bild)
                .map_err(|fehler| fehler.to_string())?;
            return Ok(datei);
        }
    }
    Err("Kein PNG aus der Zwischenablage lesbar. Benötigt wl-paste oder xclip. Alternativ @bild.png verwenden.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn arbeitsordner() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("Tempdir");
        let wurzel = fs::canonicalize(tmp.path()).expect("kanonisch").join("ws");
        fs::create_dir_all(wurzel.join("src")).expect("src");
        fs::write(wurzel.join("src/main.rs"), "fn main() {}\n").expect("Datei");
        fs::write(wurzel.join("README.md"), "Titel\n").expect("README");
        (tmp, wurzel)
    }

    #[test]
    fn marken_nur_nach_leerraum() {
        assert_eq!(marken("lies @a.rs und mail@b.de"), vec!["a.rs"]);
        assert_eq!(marken("@\"mit leer.txt\" x"), vec!["mit leer.txt"]);
        assert_eq!(marken("@"), Vec::<String>::new());
    }

    #[test]
    fn datei_und_ordner_werden_angehaengt() {
        let (_tmp, wurzel) = arbeitsordner();
        let ergebnis = aufloesen("prüfe @src/main.rs und @src", &wurzel).expect("ok");
        assert_eq!(ergebnis.angehaengt, vec!["src/main.rs", "src"]);
        assert!(ergebnis.auftrag.contains("fn main() {}"));
        assert!(ergebnis.auftrag.contains("Ordner src/"));
        assert!(ergebnis.auftrag.contains("main.rs"));
    }

    #[test]
    fn satzzeichen_und_doppelte_marken() {
        let (_tmp, wurzel) = arbeitsordner();
        let ergebnis = aufloesen("siehe @README.md, @README.md.", &wurzel).expect("ok");
        assert_eq!(ergebnis.angehaengt, vec!["README.md"]);
    }

    #[test]
    fn bildpfade_werden_als_bildanhaenge_weitergereicht() {
        let (_tmp, wurzel) = arbeitsordner();
        let bild = wurzel.join("Bild mit Leerzeichen.PNG");
        fs::write(&bild, b"\x89PNG\r\n\x1a\n").expect("Bildsignatur");
        let text = "Beschreibe @\"Bild mit Leerzeichen.PNG\"";
        let ergebnis = aufloesen(text, &wurzel).expect("Bild erkannt");
        assert_eq!(ergebnis.bilder, vec![bild]);
        assert_eq!(ergebnis.auftrag, text);
    }

    #[test]
    fn unbekannter_pfad_bleibt_text() {
        let (_tmp, wurzel) = arbeitsordner();
        let ergebnis = aufloesen("hallo @nicht-da", &wurzel).expect("ok");
        assert_eq!(ergebnis.auftrag, "hallo @nicht-da");
        assert_eq!(ergebnis.unbekannt, vec!["nicht-da"]);
    }

    #[test]
    fn pfadangriffe_werden_abgelehnt() {
        let (tmp, wurzel) = arbeitsordner();
        let draussen = tmp.path().join("geheim.txt");
        fs::write(&draussen, "geheim").expect("Datei");
        fs::create_dir_all(tmp.path().join("fremd")).expect("fremd");
        fs::write(tmp.path().join("fremd/x"), "x").expect("x");
        symlink(&draussen, wurzel.join("link.txt")).expect("Symlink");
        symlink(tmp.path().join("fremd"), wurzel.join("fremd-link")).expect("Symlink");
        symlink(wurzel.join("README.md"), wurzel.join("innen.md")).expect("Symlink");
        for eingabe in [
            "@../geheim.txt".to_owned(),
            "@src/../../geheim.txt".to_owned(),
            "@/etc/passwd".to_owned(),
            format!("@{}", draussen.display()),
            "@link.txt".to_owned(),
            "@fremd-link".to_owned(),
            "@fremd-link/x".to_owned(),
        ] {
            let fehler = aufloesen(&eingabe, &wurzel).expect_err(&eingabe);
            assert!(
                fehler.contains("außerhalb") || fehler.contains(".."),
                "{eingabe}: {fehler}"
            );
        }
        // Ein Symlink, der im Arbeitsordner bleibt, ist unkritisch.
        assert!(aufloesen("@innen.md", &wurzel).is_ok());
        // Absolut, aber innerhalb, ist erlaubt.
        let innen = format!("@{}", wurzel.join("README.md").display());
        assert!(aufloesen(&innen, &wurzel).is_ok());
    }

    #[test]
    fn grenzen_und_sonderdateien() {
        let (_tmp, wurzel) = arbeitsordner();
        fs::write(
            wurzel.join("gross.txt"),
            vec![b'a'; (DATEI_MAX + 1) as usize],
        )
        .expect("gross");
        let fehler = aufloesen("@gross.txt", &wurzel).expect_err("zu groß");
        assert!(fehler.contains("zu groß"), "{fehler}");
        // Gesamtgrenze: fuenf Dateien knapp unter der Dateigrenze.
        for i in 0..5 {
            fs::write(
                wurzel.join(format!("t{i}.txt")),
                vec![b'b'; DATEI_MAX as usize],
            )
            .expect("t");
        }
        let fehler = aufloesen("@t0.txt @t1.txt @t2.txt @t3.txt @t4.txt", &wurzel)
            .expect_err("Gesamtgrenze");
        assert!(fehler.contains("zusammen"), "{fehler}");
        fs::write(wurzel.join("bin.dat"), [0xff_u8, 0xfe, 0x00]).expect("bin");
        assert!(aufloesen("@bin.dat", &wurzel).is_err());
    }

    #[test]
    fn ordnerliste_hat_obergrenze() {
        let (_tmp, wurzel) = arbeitsordner();
        fs::create_dir_all(wurzel.join("viele")).expect("viele");
        for i in 0..(ORDNER_MAX + 5) {
            fs::write(wurzel.join(format!("viele/f{i:04}")), "").expect("f");
        }
        let ergebnis = aufloesen("@viele", &wurzel).expect("ok");
        assert!(ergebnis.auftrag.contains("... und 5 weitere"));
    }
}
