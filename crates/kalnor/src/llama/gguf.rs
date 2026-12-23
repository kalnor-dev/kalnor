//! Minimaler GGUF-Kopfleser (Version 2 und 3) mit harten Grenzen.
//!
//! Gelesen werden nur die Metadaten, die die Empfehlung braucht (Architektur,
//! Schichten, Experten, Kontext, Quantisierung). Tensor-Daten bleiben unberuehrt.
//! Jede Groesse aus der Datei wird gegen feste Obergrenzen und die Dateilaenge
//! geprueft; eine boese oder abgeschnittene Datei fuehrt zu einem Fehler, nie zu
//! grossem Speicherbedarf oder langen Schleifen.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

const MAGIC: &[u8; 4] = b"GGUF";
const MAX_KV: u64 = 8192;
const MAX_TENSOREN: u64 = 1_000_000;
const MAX_SCHLUESSEL: u64 = 512;
const MAX_TEXT_BEHALTEN: u64 = 4096;
const MAX_TEXT_UEBERSPRINGEN: u64 = 1024 * 1024;
const MAX_ARRAY: u64 = 16 * 1024 * 1024;
/// Gesamtbudget aller Array-Elemente im Kopf (echte Modelle brauchen unter 1 Mio.).
const MAX_ELEMENTE: u64 = 2 * 1024 * 1024;
/// Gesamtbudget der Kopfbytes (gelesen und uebersprungen).
const MAX_KOPF_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SCHICHTEN: u64 = 4096;
/// Hoechstlaenge einer Zeichenkette aus dem Kopf nach dem Bereinigen (in Zeichen).
const MAX_NAME_ZEICHEN: usize = 200;

/// Relevante Metadaten eines Modells.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GgufInfo {
    /// GGUF-Formatversion (2 oder 3).
    pub version: u32,
    /// Bereinigte Modellarchitektur (`general.architecture`).
    #[serde(rename = "architecture")]
    pub architektur: String,
    /// Bereinigter Modellname (`general.name`), falls vorhanden.
    pub name: Option<String>,
    /// Anzahl der Transformer-Schichten (`block_count`).
    #[serde(rename = "layers")]
    pub schichten: u64,
    /// Gesamtzahl der MoE-Experten (`0` bei dichten Modellen).
    #[serde(rename = "experts")]
    pub experten: u64,
    /// Anzahl aktiver MoE-Experten je Token (`0` bei dichten Modellen).
    #[serde(rename = "experts_active")]
    pub experten_aktiv: u64,
    /// Trainierte Kontextlaenge des Modells (`context_length`).
    #[serde(rename = "context")]
    pub kontext: u64,
    /// Breite der Token-Embeddings (`embedding_length`).
    pub embedding: u64,
    /// Anzahl der Attention-Koepfe (`attention.head_count`).
    #[serde(rename = "heads")]
    pub koepfe: u64,
    /// Anzahl der KV-Attention-Koepfe (`attention.head_count_kv`).
    #[serde(rename = "kv_heads")]
    pub kv_koepfe: u64,
    /// Laenge eines Schluessel-Kopfes; 0, wenn die Datei sie nicht nennt.
    #[serde(rename = "head_dim")]
    pub kopf_dim: u64,
    /// Name der Quantisierung laut `general.file_type`.
    pub quant: String,
    /// Dateigroesse in Bytes.
    #[serde(rename = "file_bytes")]
    pub datei_bytes: u64,
    /// Anzahl der im Kopf deklarierten Tensoren.
    #[serde(rename = "tensors")]
    pub tensoren: u64,
}

struct Leser<R: Read + Seek> {
    r: R,
    laenge: u64,
    pos: u64,
}

impl<R: Read + Seek> Leser<R> {
    fn lesen<const N: usize>(&mut self) -> Result<[u8; N], String> {
        if self.pos + N as u64 > self.laenge {
            return Err("Datei abgeschnitten".to_owned());
        }
        let mut puffer = [0u8; N];
        self.r
            .read_exact(&mut puffer)
            .map_err(|fehler| format!("Lesefehler: {fehler}"))?;
        self.pos += N as u64;
        Ok(puffer)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.lesen()?))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.lesen()?))
    }

    fn ueberspringen(&mut self, n: u64) -> Result<(), String> {
        let ziel = self
            .pos
            .checked_add(n)
            .filter(|ziel| *ziel <= self.laenge)
            .ok_or_else(|| "Datei abgeschnitten".to_owned())?;
        if ziel > MAX_KOPF_BYTES {
            return Err("Kopf größer als das Budget".to_owned());
        }
        if n <= 4096 {
            // Kleine Spruenge ueber den Lesepuffer: kein Systemaufruf je Element.
            let mut puffer = [0u8; 4096];
            self.r
                .read_exact(&mut puffer[..n as usize])
                .map_err(|fehler| format!("Lesefehler: {fehler}"))?;
            self.pos = ziel;
            return Ok(());
        }
        self.r
            .seek(SeekFrom::Start(ziel))
            .map_err(|fehler| format!("Suchfehler: {fehler}"))?;
        self.pos = ziel;
        Ok(())
    }

    fn text(&mut self, behalten: bool) -> Result<Option<String>, String> {
        let n = self.u64()?;
        if behalten && n <= MAX_TEXT_BEHALTEN {
            if self.pos + n > self.laenge {
                return Err("Datei abgeschnitten".to_owned());
            }
            let mut bytes = vec![0u8; n as usize];
            self.r
                .read_exact(&mut bytes)
                .map_err(|fehler| format!("Lesefehler: {fehler}"))?;
            self.pos += n;
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        if n > MAX_TEXT_UEBERSPRINGEN {
            return Err("Text im Kopf zu lang".to_owned());
        }
        self.ueberspringen(n)?;
        Ok(None)
    }
}

fn typ_groesse(typ: u32) -> Option<u64> {
    match typ {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

/// Wert einer Ganzzahl (0 u8 .. 5 i32, 10 u64, 11 i64); negative gelten als ungueltig.
fn ganzzahl<R: Read + Seek>(l: &mut Leser<R>, typ: u32) -> Result<Option<u64>, String> {
    Ok(match typ {
        0 => Some(u64::from(l.lesen::<1>()?[0])),
        1 => {
            let wert = i8::from_le_bytes(l.lesen()?);
            u64::try_from(wert).ok()
        }
        2 => Some(u64::from(u16::from_le_bytes(l.lesen()?))),
        3 => u64::try_from(i16::from_le_bytes(l.lesen()?)).ok(),
        4 => Some(u64::from(l.u32()?)),
        5 => u64::try_from(i32::from_le_bytes(l.lesen()?)).ok(),
        10 => Some(l.u64()?),
        11 => u64::try_from(i64::from_le_bytes(l.lesen()?)).ok(),
        _ => None,
    })
}

/// Bereinigt eine Zeichenkette aus dem Kopf (Fremdtext aus dem Netz): keine Steuer- und
/// Bidi-Zeichen, keine Escape-Sequenzen, Zeilenumbrueche als sichtbares `\n`, hoechstens
/// [`MAX_NAME_ZEICHEN`] Zeichen. Alles, was `GgufInfo` an Text traegt, ist damit fuer Terminal,
/// JSON und Web unbedenklich.
#[must_use]
pub fn text_bereinigen(text: &str) -> String {
    crate::terminal::terminal_sicher_zeile(text)
        .chars()
        .take(MAX_NAME_ZEICHEN)
        .collect()
}

enum Wert {
    Zahl(u64),
    Text(String),
}

fn relevant(schluessel: &str) -> bool {
    schluessel == "general.architecture"
        || schluessel == "general.name"
        || schluessel == "general.file_type"
        || [
            ".block_count",
            ".expert_count",
            ".expert_used_count",
            ".context_length",
            ".embedding_length",
            ".attention.head_count",
            ".attention.head_count_kv",
            ".attention.key_length",
        ]
        .iter()
        .any(|ende| schluessel.ends_with(ende))
}

/// Liest Kopf und Metadaten. `laenge` ist die Dateilaenge in Bytes.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn Magic/Version ungueltig sind, Budgets oder
/// Grenzen ueberschritten werden, die Datei abgeschnitten ist oder Pflichtfelder fehlen.
pub fn lesen<R: Read + Seek>(quelle: R, laenge: u64) -> Result<GgufInfo, String> {
    let mut l = Leser {
        r: quelle,
        laenge,
        pos: 0,
    };
    if &l.lesen::<4>()? != MAGIC {
        return Err("keine GGUF-Datei (Magic fehlt)".to_owned());
    }
    let version = l.u32()?;
    if !(2..=3).contains(&version) {
        return Err(format!(
            "GGUF-Version {version} nicht unterstützt (2 und 3)"
        ));
    }
    let tensoren = l.u64()?;
    let anzahl = l.u64()?;
    if tensoren > MAX_TENSOREN {
        return Err(format!("Tensor-Anzahl {tensoren} unplausibel"));
    }
    if anzahl > MAX_KV {
        return Err(format!("Metadaten-Anzahl {anzahl} unplausibel"));
    }
    let werte = lese_kv_eintraege(&mut l, anzahl)?;
    baue_gguf_info(&werte, version, tensoren, laenge)
}

fn lese_kv_eintraege<R: Read + Seek>(
    l: &mut Leser<R>,
    anzahl: u64,
) -> Result<HashMap<String, Wert>, String> {
    let mut werte: HashMap<String, Wert> = HashMap::new();
    let mut besucht: u64 = 0;
    for _ in 0..anzahl {
        let laenge_schluessel = l.u64()?;
        if laenge_schluessel == 0 || laenge_schluessel > MAX_SCHLUESSEL {
            return Err("Schlüssellänge unplausibel".to_owned());
        }
        if l.pos + laenge_schluessel > l.laenge {
            return Err("Datei abgeschnitten".to_owned());
        }
        let mut bytes = vec![0u8; laenge_schluessel as usize];
        l.r.read_exact(&mut bytes)
            .map_err(|fehler| format!("Lesefehler: {fehler}"))?;
        l.pos += laenge_schluessel;
        let schluessel = String::from_utf8_lossy(&bytes).into_owned();
        let typ = l.u32()?;
        if l.pos > MAX_KOPF_BYTES {
            return Err("Kopf größer als das Budget".to_owned());
        }
        let behalten = relevant(&schluessel);
        match typ {
            8 => {
                let text = l.text(behalten)?;
                if let (true, Some(text)) = (behalten, text) {
                    werte.insert(schluessel, Wert::Text(text));
                }
            }
            9 => {
                let elem = l.u32()?;
                let n = l.u64()?;
                if n > MAX_ARRAY {
                    return Err("Array im Kopf zu groß".to_owned());
                }
                besucht = besucht.saturating_add(n);
                if besucht > MAX_ELEMENTE {
                    return Err("Kopf überschreitet das Elementbudget".to_owned());
                }
                match elem {
                    8 => {
                        for _ in 0..n {
                            l.text(false)?;
                        }
                    }
                    9 => return Err("verschachtelte Arrays nicht unterstützt".to_owned()),
                    andere => {
                        let groesse = typ_groesse(andere)
                            .ok_or_else(|| format!("unbekannter Elementtyp {andere}"))?;
                        let gesamt = n
                            .checked_mul(groesse)
                            .ok_or_else(|| "Array zu groß".to_owned())?;
                        l.ueberspringen(gesamt)?;
                    }
                }
            }
            andere => {
                if behalten && matches!(andere, 0..=5 | 10 | 11) {
                    if let Some(zahl) = ganzzahl(l, andere)? {
                        werte.insert(schluessel, Wert::Zahl(zahl));
                    }
                } else {
                    let groesse =
                        typ_groesse(andere).ok_or_else(|| format!("unbekannter Typ {andere}"))?;
                    l.ueberspringen(groesse)?;
                }
            }
        }
    }
    Ok(werte)
}

fn baue_gguf_info(
    werte: &HashMap<String, Wert>,
    version: u32,
    tensoren: u64,
    laenge: u64,
) -> Result<GgufInfo, String> {
    let text_von = |schluessel: &str| match werte.get(schluessel) {
        Some(Wert::Text(text)) => Some(text.clone()),
        _ => None,
    };
    let zahl_von = |schluessel: &str| match werte.get(schluessel) {
        Some(Wert::Zahl(zahl)) => Some(*zahl),
        _ => None,
    };
    let architektur = text_von("general.architecture")
        .filter(|a| {
            !a.is_empty()
                && a.len() <= 64
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .ok_or_else(|| "general.architecture fehlt".to_owned())?;
    let arch_zahl = |ende: &str| zahl_von(&format!("{architektur}.{ende}"));
    let schichten = arch_zahl("block_count").ok_or_else(|| "block_count fehlt".to_owned())?;
    if schichten == 0 || schichten > MAX_SCHICHTEN {
        return Err(format!("Schichtenzahl {schichten} unplausibel"));
    }
    let koepfe = arch_zahl("attention.head_count").unwrap_or(0);
    let kv_koepfe = arch_zahl("attention.head_count_kv").unwrap_or(koepfe);
    let embedding = arch_zahl("embedding_length").unwrap_or(0);
    let kopf_dim = arch_zahl("attention.key_length")
        .or_else(|| (koepfe > 0).then(|| embedding / koepfe))
        .unwrap_or(0);
    let quant = match zahl_von("general.file_type") {
        Some(typ) => quant_name(typ),
        None => "unbekannt".to_owned(),
    };
    Ok(GgufInfo {
        version,
        name: text_von("general.name")
            .map(|name| text_bereinigen(&name))
            .filter(|name| !name.is_empty()),
        schichten,
        experten: arch_zahl("expert_count").unwrap_or(0),
        experten_aktiv: arch_zahl("expert_used_count").unwrap_or(0),
        kontext: arch_zahl("context_length").unwrap_or(0),
        embedding,
        koepfe,
        kv_koepfe,
        kopf_dim,
        quant,
        datei_bytes: laenge,
        tensoren,
        architektur,
    })
}

/// Liest den Kopf einer Datei.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die Datei nicht oeffenbar, keine regulaere Datei
/// oder kein gueltiger GGUF-Kopf ist.
pub fn datei_lesen(pfad: &std::path::Path) -> Result<GgufInfo, String> {
    let datei = std::fs::File::open(pfad)
        .map_err(|fehler| format!("{} nicht lesbar: {fehler}", pfad.display()))?;
    let meta = datei
        .metadata()
        .map_err(|fehler| format!("{}: {fehler}", pfad.display()))?;
    if !meta.is_file() {
        return Err(format!("{} ist keine Datei", pfad.display()));
    }
    lesen(std::io::BufReader::new(datei), meta.len())
}

/// Name der Quantisierung zu `general.file_type` (llama_ftype).
#[must_use]
pub fn quant_name(typ: u64) -> String {
    match typ {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        36 => "TQ1_0",
        37 => "TQ2_0",
        38 => "MXFP4_MOE",
        andere => return format!("Typ {andere}"),
    }
    .to_owned()
}

/// Baut einen GGUF-Kopf fuer Tests (nur Metadaten, keine Tensoren).
#[cfg(test)]
pub(crate) mod bauen {
    pub enum V {
        U32(u32),
        U64(u64),
        Text(&'static str),
        Zahlen(Vec<u32>),
        Texte(Vec<&'static str>),
    }

    pub fn kopf(version: u32, eintraege: &[(&str, V)]) -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(version.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend((eintraege.len() as u64).to_le_bytes());
        for (schluessel, wert) in eintraege {
            b.extend((schluessel.len() as u64).to_le_bytes());
            b.extend(schluessel.as_bytes());
            match wert {
                V::U32(w) => {
                    b.extend(4u32.to_le_bytes());
                    b.extend(w.to_le_bytes());
                }
                V::U64(w) => {
                    b.extend(10u32.to_le_bytes());
                    b.extend(w.to_le_bytes());
                }
                V::Text(t) => {
                    b.extend(8u32.to_le_bytes());
                    b.extend((t.len() as u64).to_le_bytes());
                    b.extend(t.as_bytes());
                }
                V::Zahlen(z) => {
                    b.extend(9u32.to_le_bytes());
                    b.extend(4u32.to_le_bytes());
                    b.extend((z.len() as u64).to_le_bytes());
                    for w in z {
                        b.extend(w.to_le_bytes());
                    }
                }
                V::Texte(t) => {
                    b.extend(9u32.to_le_bytes());
                    b.extend(8u32.to_le_bytes());
                    b.extend((t.len() as u64).to_le_bytes());
                    for s in t {
                        b.extend((s.len() as u64).to_le_bytes());
                        b.extend(s.as_bytes());
                    }
                }
            }
        }
        b
    }

    pub fn moe_modell() -> Vec<u8> {
        kopf(
            3,
            &[
                ("general.architecture", V::Text("qwen3moe")),
                ("general.name", V::Text("Test")),
                ("tokenizer.ggml.tokens", V::Texte(vec!["a", "bb", "ccc"])),
                ("general.file_type", V::U32(15)),
                ("qwen3moe.block_count", V::U32(48)),
                ("qwen3moe.expert_count", V::U32(128)),
                ("qwen3moe.expert_used_count", V::U32(8)),
                ("qwen3moe.context_length", V::U32(262144)),
                ("qwen3moe.embedding_length", V::U32(2048)),
                ("qwen3moe.attention.head_count", V::U32(32)),
                ("qwen3moe.attention.head_count_kv", V::U32(4)),
                ("qwen3moe.attention.key_length", V::U32(128)),
                ("irgendwas.liste", V::Zahlen(vec![1, 2, 3])),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::bauen::*;
    use super::*;
    use std::io::Cursor;

    fn lies(bytes: &[u8]) -> Result<GgufInfo, String> {
        lesen(Cursor::new(bytes.to_vec()), bytes.len() as u64)
    }

    /// Fremdtext aus dem Kopf kommt bereinigt und gekuerzt an (Befund 1).
    #[test]
    fn name_wird_beim_einlesen_bereinigt_und_gekuerzt() {
        let boese = "m\x1b]52;c;ZXZpbA==\x07\x1b]8;;http://x\x1b\\l\x1b]8;;\x1b\\\u{202e}\0b\nSkill erfunden\r";
        let b = kopf(
            3,
            &[
                ("general.architecture", V::Text("llama")),
                ("general.name", V::Text(boese)),
                ("llama.block_count", V::U32(32)),
            ],
        );
        let name = lies(&b).unwrap().name.unwrap();
        assert_eq!(name, "mlb\\nSkill erfunden\\r");
        assert!(!name.chars().any(|c| c.is_control() || c == '\u{202e}'));
        // 4000 Zeichen (unter der Leseobergrenze): gekuerzt; 10.000 Zeichen: gar nicht gelesen.
        let lang: &'static str = Box::leak("x".repeat(4_000).into_boxed_str());
        let b = kopf(
            3,
            &[
                ("general.architecture", V::Text("llama")),
                ("general.name", V::Text(lang)),
                ("llama.block_count", V::U32(32)),
            ],
        );
        assert_eq!(lies(&b).unwrap().name.unwrap().chars().count(), 200);
        let sehr_lang: &'static str = Box::leak("x".repeat(10_000).into_boxed_str());
        let b = kopf(
            3,
            &[
                ("general.architecture", V::Text("llama")),
                ("general.name", V::Text(sehr_lang)),
                ("llama.block_count", V::U32(32)),
            ],
        );
        assert_eq!(lies(&b).unwrap().name, None);
        // Nur Steuerzeichen: kein Name.
        let b = kopf(
            3,
            &[
                ("general.architecture", V::Text("llama")),
                ("general.name", V::Text("\x1b[2J\x07")),
                ("llama.block_count", V::U32(32)),
            ],
        );
        assert_eq!(lies(&b).unwrap().name, None);
    }

    #[test]
    fn liest_moe_kopf() {
        let info = lies(&moe_modell()).unwrap();
        assert_eq!(info.architektur, "qwen3moe");
        assert_eq!(info.schichten, 48);
        assert_eq!(info.experten, 128);
        assert_eq!(info.experten_aktiv, 8);
        assert_eq!(info.kv_koepfe, 4);
        assert_eq!(info.kopf_dim, 128);
        assert_eq!(info.quant, "Q4_K_M");
        assert_eq!(info.kontext, 262144);
    }

    #[test]
    fn kaputte_dateien_fuehren_zu_fehlern() {
        let gut = moe_modell();
        // Jede Abschneidung ist ein Fehler, nie ein Panic.
        for n in 0..gut.len() {
            assert!(lies(&gut[..n]).is_err(), "Abschnitt {n}");
        }
        assert!(lies(b"GGUX").is_err());
        assert!(lies(&kopf(1, &[])).unwrap_err().contains("Version"));
        assert!(lies(&kopf(9, &[])).is_err());
        assert!(lies(&kopf(3, &[])).unwrap_err().contains("architecture"));
        // Zufallsmuell hinter dem Magic.
        let mut muell = b"GGUF".to_vec();
        muell.extend(std::iter::repeat_n(0xFFu8, 64));
        assert!(lies(&muell).is_err());
    }

    #[test]
    fn grenzen_gegen_boese_werte() {
        // Riesige KV-Anzahl.
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(u64::MAX.to_le_bytes());
        assert!(lies(&b).unwrap_err().contains("Metadaten-Anzahl"));
        // Riesiges Array in kleiner Datei.
        let mut b = kopf(3, &[]);
        b[16..24].copy_from_slice(&1u64.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.push(b'x');
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend((MAX_ARRAY).to_le_bytes());
        assert!(lies(&b).is_err());
        // Array jenseits der Grenze.
        let n = b.len();
        b[n - 8..].copy_from_slice(&(MAX_ARRAY + 1).to_le_bytes());
        assert!(lies(&b).unwrap_err().contains("zu groß"));
        // Ueberlanger Text.
        let mut b = kopf(3, &[]);
        b[16..24].copy_from_slice(&1u64.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.push(b'x');
        b.extend(8u32.to_le_bytes());
        b.extend(u64::MAX.to_le_bytes());
        assert!(lies(&b).is_err());
        // Schichtenzahl 0.
        let b = kopf(
            3,
            &[
                ("general.architecture", V::Text("llama")),
                ("llama.block_count", V::U32(0)),
            ],
        );
        assert!(lies(&b).unwrap_err().contains("Schichtenzahl"));
        // Schluessel der Laenge 0.
        let mut b = kopf(3, &[]);
        b[16..24].copy_from_slice(&1u64.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        assert!(lies(&b).is_err());
    }

    fn leere_strings(n: u64) -> Vec<u8> {
        let mut b = kopf(3, &[]);
        b[16..24].copy_from_slice(&1u64.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.push(b'x');
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(n.to_le_bytes());
        b.resize(b.len() + 8 * n as usize, 0);
        b
    }

    #[test]
    fn budget_gegen_millionen_leerer_elemente() {
        let start = std::time::Instant::now();
        // Ueber dem Elementbudget: sofort abgelehnt, ohne die Elemente zu durchlaufen.
        let fehler = lies(&leere_strings(3_000_000)).unwrap_err();
        assert!(fehler.contains("Elementbudget"), "{fehler}");
        // Mehrere Arrays zaehlen zusammen.
        let mut b = kopf(3, &[]);
        b[16..24].copy_from_slice(&2u64.to_le_bytes());
        for schluessel in *b"xy" {
            b.extend(1u64.to_le_bytes());
            b.push(schluessel);
            b.extend(9u32.to_le_bytes());
            b.extend(4u32.to_le_bytes());
            b.extend(1_500_000u64.to_le_bytes());
            b.resize(b.len() + 4 * 1_500_000, 0);
        }
        assert!(lies(&b).unwrap_err().contains("Elementbudget"));
        // Innerhalb des Budgets bleibt es schnell (gepufferte Spruenge).
        let ok = lies(&leere_strings(1_000_000));
        assert!(ok.unwrap_err().contains("architecture"));
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn dichtes_modell_ohne_experten() {
        let b = kopf(
            2,
            &[
                ("general.architecture", V::Text("llama")),
                ("llama.block_count", V::U64(32)),
                ("llama.embedding_length", V::U32(4096)),
                ("llama.attention.head_count", V::U32(32)),
            ],
        );
        let info = lies(&b).unwrap();
        assert_eq!(info.experten, 0);
        assert_eq!(info.kv_koepfe, 32);
        assert_eq!(info.kopf_dim, 128);
        assert_eq!(info.quant, "unbekannt");
    }
}
