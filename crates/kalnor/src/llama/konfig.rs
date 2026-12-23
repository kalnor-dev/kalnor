//! Konfiguration eines verwalteten llama.cpp-Servers (`managed`), Validierung,
//! Erlaubtliste fuer `extra_args` und Aufbau der `llama-server`-Kommandozeile.

use std::ffi::OsString;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Zulaessige Typen fuer `cache_type_k/v`.
pub const CACHE_TYPEN: [&str; 9] = [
    "f32", "f16", "bf16", "q8_0", "q4_0", "q4_1", "iq4_nl", "q5_0", "q5_1",
];

/// Anzahl der Schichten auf der GPU: `auto` oder eine Zahl.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuSchichten {
    /// Automatische Aufteilung durch `llama-server` (`-ngl auto` bzw. `999`).
    #[default]
    Auto,
    /// Feste Anzahl an Schichten auf der GPU.
    Zahl(u32),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum GpuSchichtenRoh {
    Text(String),
    Zahl(u32),
}

impl TryFrom<GpuSchichtenRoh> for GpuSchichten {
    type Error = String;
    fn try_from(roh: GpuSchichtenRoh) -> Result<Self, String> {
        match roh {
            GpuSchichtenRoh::Text(t) if t == "auto" => Ok(Self::Auto),
            GpuSchichtenRoh::Text(t) => Err(format!(
                "gpu_layers {t:?}: erwartet \"auto\" oder eine Zahl"
            )),
            GpuSchichtenRoh::Zahl(n) => Ok(Self::Zahl(n)),
        }
    }
}

impl From<GpuSchichten> for GpuSchichtenRoh {
    fn from(wert: GpuSchichten) -> Self {
        match wert {
            GpuSchichten::Auto => Self::Text("auto".to_owned()),
            GpuSchichten::Zahl(n) => Self::Zahl(n),
        }
    }
}

impl Serialize for GpuSchichten {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        GpuSchichtenRoh::from(*self).serialize(s)
    }
}

impl<'de> Deserialize<'de> for GpuSchichten {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        GpuSchichtenRoh::deserialize(d)?
            .try_into()
            .map_err(serde::de::Error::custom)
    }
}

fn ctx_standard() -> u32 {
    32768
}
fn wahr() -> bool {
    true
}
fn draft_max_standard() -> u32 {
    16
}
fn idle_standard() -> u32 {
    15
}

/// Block `managed` eines Servers in `local-servers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verwaltet {
    /// Pfad zu einer `.gguf`-Datei oder `ollama:NAME:TAG`.
    pub model: String,
    /// Modellname, den der Server meldet; Standard: der Servername.
    #[serde(default)]
    pub alias: Option<String>,
    /// Kontextlaenge in Tokens.
    #[serde(default = "ctx_standard")]
    pub ctx: u32,
    /// Anzahl der Schichten auf der GPU (`auto` oder Zahl).
    #[serde(default)]
    pub gpu_layers: GpuSchichten,
    /// Anzahl der MoE-Schichten mit Experten im RAM.
    #[serde(default)]
    pub cpu_moe: u32,
    /// Ob Flash-Attention aktiviert ist.
    #[serde(default = "wahr")]
    pub flash_attn: bool,
    /// Quantisierungstyp des K-Caches (z.B. `f16`, `q8_0`).
    #[serde(default)]
    pub cache_type_k: Option<String>,
    /// Quantisierungstyp des V-Caches (z.B. `f16`, `q8_0`).
    #[serde(default)]
    pub cache_type_v: Option<String>,
    /// Optionale Thread-Anzahl fuer CPU-Berechnung.
    #[serde(default)]
    pub threads: Option<u32>,
    /// Optionales Entwurfsmodell fuer spekulatives Dekodieren.
    #[serde(default)]
    pub draft_model: Option<String>,
    /// Maximale Entwurfstiefe pro Schritt.
    #[serde(default = "draft_max_standard")]
    pub draft_max: u32,
    /// Minuten ohne Anfrage bis zum Anhalten; 0 schaltet das Anhalten ab.
    #[serde(default = "idle_standard")]
    pub idle_stop_min: u32,
    /// GPU-Index; je GPU laeuft hoechstens ein verwalteter Server.
    #[serde(default)]
    pub gpu: u32,
    /// Zusaetzliche, per Erlaubtliste gepruefte Argumente fuer `llama-server`.
    #[serde(default)]
    pub extra_args: Vec<String>,
}

impl Verwaltet {
    /// Neue Konfiguration mit den Standardwerten.
    #[must_use]
    pub fn neu(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            alias: None,
            ctx: ctx_standard(),
            gpu_layers: GpuSchichten::Auto,
            cpu_moe: 0,
            flash_attn: true,
            cache_type_k: None,
            cache_type_v: None,
            threads: None,
            draft_model: None,
            draft_max: draft_max_standard(),
            idle_stop_min: idle_standard(),
            gpu: 0,
            extra_args: Vec::new(),
        }
    }

    /// Modellname des Servers.
    #[must_use]
    pub fn alias_oder<'a>(&'a self, name: &'a str) -> &'a str {
        self.alias.as_deref().unwrap_or(name)
    }

    /// Prueft alle Felder.
    ///
    /// # Errors
    /// Gibt eine Fehlerbeschreibung zurueck, wenn Modellpfad, Alias, Wertebereich, Cache-Typ,
    /// Flash-Attention-Kombination oder `extra_args` ungueltig sind.
    pub fn pruefen(&self) -> Result<(), String> {
        modell_angabe_pruefen(&self.model, "model")?;
        if let Some(draft) = &self.draft_model {
            modell_angabe_pruefen(draft, "draft_model")?;
        }
        if let Some(alias) = &self.alias {
            let ok = !alias.is_empty()
                && alias.len() <= 64
                && alias
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'));
            if !ok {
                return Err(format!(
                    "alias {alias:?} ungültig (erlaubt: Buchstaben, Ziffern, . _ - :, höchstens 64 Zeichen)"
                ));
            }
        }
        bereich("ctx", u64::from(self.ctx), 256, 4_194_304)?;
        if let GpuSchichten::Zahl(n) = self.gpu_layers {
            bereich("gpu_layers", u64::from(n), 0, 999)?;
        }
        bereich("cpu_moe", u64::from(self.cpu_moe), 0, 999)?;
        if let Some(t) = self.threads {
            bereich("threads", u64::from(t), 1, 512)?;
        }
        bereich("draft_max", u64::from(self.draft_max), 1, 256)?;
        bereich("idle_stop_min", u64::from(self.idle_stop_min), 0, 10_080)?;
        bereich("gpu", u64::from(self.gpu), 0, 15)?;
        for (feld, wert) in [
            ("cache_type_k", &self.cache_type_k),
            ("cache_type_v", &self.cache_type_v),
        ] {
            if let Some(wert) = wert
                && !CACHE_TYPEN.contains(&wert.as_str())
            {
                return Err(format!(
                    "{feld} {wert:?} unbekannt (erlaubt: {})",
                    CACHE_TYPEN.join(", ")
                ));
            }
        }
        if let Some(v) = &self.cache_type_v
            && !matches!(v.as_str(), "f32" | "f16" | "bf16")
            && !self.flash_attn
        {
            return Err(
                "cache_type_v mit Quantisierung braucht flash_attn (llama.cpp verlangt das)"
                    .to_owned(),
            );
        }
        extra_args_pruefen(&self.extra_args)
    }
}

fn bereich(feld: &str, wert: u64, min: u64, max: u64) -> Result<(), String> {
    if wert < min || wert > max {
        return Err(format!("{feld} {wert} außerhalb {min}..{max}"));
    }
    Ok(())
}

/// `ollama:NAME:TAG` oder absoluter `.gguf`-Pfad (Form; Existenz erst beim Start).
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die Angabe leer, zu lang, mit Steuerzeichen,
/// kein gueltiger Ollama-Name oder kein absoluter `.gguf`-Pfad ohne `..` ist.
pub fn modell_angabe_pruefen(angabe: &str, feld: &str) -> Result<(), String> {
    if angabe.is_empty() || angabe.len() > 1024 || angabe.chars().any(char::is_control) {
        return Err(format!("{feld} ungültig"));
    }
    if let Some(name) = angabe.strip_prefix("ollama:") {
        return super::ollama::name_zerlegen(name).map(|_| ());
    }
    let pfad = Path::new(angabe);
    if !pfad.is_absolute()
        || pfad
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        || pfad.extension().is_none_or(|e| e != "gguf")
    {
        return Err(format!(
            "{feld} {angabe:?}: erwartet ollama:NAME:TAG oder einen absoluten Pfad zu einer .gguf-Datei"
        ));
    }
    Ok(())
}

/// Anzeigename einer Modellangabe fuer die Web-API: `ollama:NAME:TAG` bleibt unveraendert,
/// bei Dateipfaden bleibt nur die letzte Pfadkomponente (abschliessende `/` zaehlen nicht).
/// Ohne Komponente (`""`, `"/"`) ist das Ergebnis leer; nie ein Pfad.
#[must_use]
pub fn modell_anzeigename(angabe: &str) -> &str {
    if angabe.starts_with("ollama:") {
        return angabe;
    }
    let ohne_ende = angabe.trim_end_matches('/');
    ohne_ende.rsplit('/').next().unwrap_or_default()
}

/// Quelle einer Modellangabe fuer die Web-API: `"ollama"` bei `ollama:NAME:TAG`, sonst `"file"`.
/// Der Anzeigename allein ist dafuer nicht eindeutig (die Datei `/m/ollama:x.gguf` heisst
/// `ollama:x.gguf`).
#[must_use]
pub fn modell_quelle(angabe: &str) -> &'static str {
    if angabe.starts_with("ollama:") {
        "ollama"
    } else {
        "file"
    }
}

/// Ersetzt in einer als JSON serialisierten Konfiguration (`Verwaltet`) die Pfadfelder
/// `model` und `draft_model` durch `model_name`/`model_source` und `draft_model_name`/
/// `draft_model_source` (Anzeigename und Quelle `file|ollama`, ohne Pfad).
/// Fuer die Web-API; die Konfigurationsdatei und die CLI behalten die vollen Angaben.
pub fn konfig_ohne_pfade(wert: &mut serde_json::Value) {
    let Some(karte) = wert.as_object_mut() else {
        return;
    };
    for (feld, anzeige, quelle) in [
        ("model", "model_name", "model_source"),
        ("draft_model", "draft_model_name", "draft_model_source"),
    ] {
        let angabe = karte.remove(feld);
        let angabe = angabe.as_ref().and_then(|w| w.as_str());
        karte.insert(anzeige.to_owned(), angabe.map(modell_anzeigename).into());
        karte.insert(quelle.to_owned(), angabe.map(modell_quelle).into());
    }
}

/// Wertform einer erlaubten Option.
#[derive(Clone, Copy)]
enum Wertart {
    Flag,
    Zahl(i64, i64),
    Aus(&'static [&'static str]),
}

/// Erlaubtliste fuer `extra_args`: nur diese Optionen, nie Pfade, Adressen,
/// Schluessel oder die vom Wrapper selbst gesetzten Optionen.
const ERLAUBT: &[(&str, Wertart)] = &[
    (
        "-lm",
        Wertart::Aus(&["auto", "none", "mmap", "mlock", "mmap+mlock", "dio"]),
    ),
    (
        "--load-mode",
        Wertart::Aus(&["auto", "none", "mmap", "mlock", "mmap+mlock", "dio"]),
    ),
    ("--no-warmup", Wertart::Flag),
    ("--no-kv-offload", Wertart::Flag),
    ("-nkvo", Wertart::Flag),
    ("--swa-full", Wertart::Flag),
    ("--no-context-shift", Wertart::Flag),
    ("--cpu-moe", Wertart::Flag),
    ("-b", Wertart::Zahl(1, 65536)),
    ("--batch-size", Wertart::Zahl(1, 65536)),
    ("-ub", Wertart::Zahl(1, 65536)),
    ("--ubatch-size", Wertart::Zahl(1, 65536)),
    ("-tb", Wertart::Zahl(1, 512)),
    ("--threads-batch", Wertart::Zahl(1, 512)),
    ("--cache-reuse", Wertart::Zahl(0, 1_048_576)),
    ("-mg", Wertart::Zahl(0, 15)),
    ("--main-gpu", Wertart::Zahl(0, 15)),
    ("--spec-draft-n-min", Wertart::Zahl(0, 256)),
    ("--reasoning-budget", Wertart::Zahl(-1, 1_048_576)),
    ("-sm", Wertart::Aus(&["none", "layer", "row", "tensor"])),
    (
        "--split-mode",
        Wertart::Aus(&["none", "layer", "row", "tensor"]),
    ),
    (
        "--numa",
        Wertart::Aus(&["distribute", "isolate", "numactl"]),
    ),
];

/// Namen der erlaubten Optionen (fuer Hilfe und Oberflaeche).
#[must_use]
pub fn erlaubte_optionen() -> Vec<&'static str> {
    ERLAUBT.iter().map(|(name, _)| *name).collect()
}

/// Prueft `extra_args` gegen die Erlaubtliste.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn mehr als 32 Eintraege uebergeben werden, eine
/// Option nicht erlaubt ist oder ein Optionswert fehlt bzw. ausserhalb seines Bereichs liegt.
pub fn extra_args_pruefen(args: &[String]) -> Result<(), String> {
    if args.len() > 32 {
        return Err("extra_args: höchstens 32 Einträge".to_owned());
    }
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let Some((_, art)) = ERLAUBT.iter().find(|(name, _)| name == arg) else {
            return Err(format!(
                "extra_args: Option {arg:?} nicht erlaubt (erlaubt: {})",
                erlaubte_optionen().join(" ")
            ));
        };
        i += 1;
        match art {
            Wertart::Flag => {}
            Wertart::Zahl(min, max) => {
                let wert = args
                    .get(i)
                    .ok_or_else(|| format!("extra_args: {arg} braucht einen Wert"))?;
                let n: i64 = wert
                    .parse()
                    .map_err(|_| format!("extra_args: {arg} {wert:?} ist keine Zahl"))?;
                if n < *min || n > *max {
                    return Err(format!("extra_args: {arg} {n} außerhalb {min}..{max}"));
                }
                i += 1;
            }
            Wertart::Aus(werte) => {
                let wert = args
                    .get(i)
                    .ok_or_else(|| format!("extra_args: {arg} braucht einen Wert"))?;
                if !werte.contains(&wert.as_str()) {
                    return Err(format!(
                        "extra_args: {arg} {wert:?} unbekannt (erlaubt: {})",
                        werte.join(", ")
                    ));
                }
                i += 1;
            }
        }
    }
    Ok(())
}

/// Optionsschreibweise der installierten `llama-server`-Version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialekt {
    /// `-fa on|off|auto` (neu) statt eines reinen Schalters `-fa` (alt).
    pub fa_wert: bool,
    /// `-ngl auto` ist moeglich und Standard; sonst wird `-ngl 999` gesetzt.
    pub ngl_auto: bool,
}

impl Default for Dialekt {
    fn default() -> Self {
        Self {
            fa_wert: true,
            ngl_auto: true,
        }
    }
}

/// Liest den Dialekt aus der `--help`-Ausgabe von `llama-server`.
#[must_use]
pub fn dialekt_aus_hilfe(hilfe: &str) -> Dialekt {
    let zeilen: Vec<&str> = hilfe.lines().collect();
    let position = |marke: &str| zeilen.iter().position(|z| z.contains(marke));
    // Die Beschreibung von -ngl kann in der Folgezeile weitergehen.
    let mit_folge = |i: usize| zeilen[i..zeilen.len().min(i + 2)].join(" ");
    Dialekt {
        fa_wert: position("--flash-attn")
            .is_none_or(|i| zeilen[i].contains("on|off") || zeilen[i].contains("on, off")),
        ngl_auto: position("--n-gpu-layers").is_none_or(|i| mit_folge(i).contains("auto")),
    }
}

/// Optionen aus `argv`, die die Hilfe nicht kennt (leer, wenn `hilfe` leer ist).
#[must_use]
pub fn unbekannte_optionen(hilfe: &str, argv: &[OsString]) -> Vec<String> {
    if hilfe.trim().is_empty() {
        return Vec::new();
    }
    argv.iter()
        .filter_map(|a| a.to_str())
        .filter(|a| a.starts_with('-') && a.len() > 1 && a.parse::<f64>().is_err())
        .filter(|a| !hilfe.contains(a))
        .map(str::to_owned)
        .collect()
}

/// Baut die Argumente von `llama-server` (ohne Programmname).
#[must_use]
pub fn kommandozeile(
    v: &Verwaltet,
    name: &str,
    modell: &Path,
    draft: Option<&Path>,
    port: u16,
    dialekt: Dialekt,
) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut text = |s: &str| a.push(OsString::from(s));
    text("-m");
    a.push(modell.as_os_str().to_owned());
    let mut text = |s: &str| a.push(OsString::from(s));
    text("--alias");
    text(v.alias_oder(name));
    text("--host");
    text("127.0.0.1");
    text("--port");
    text(&port.to_string());
    text("-c");
    text(&v.ctx.to_string());
    // Eine Anfrage zugleich: der Kontext gehoert ganz einem Lauf.
    text("-np");
    text("1");
    text("--jinja");
    text("--no-webui");
    text("--slots");
    match v.gpu_layers {
        GpuSchichten::Zahl(n) => {
            text("-ngl");
            text(&n.to_string());
        }
        GpuSchichten::Auto if !dialekt.ngl_auto => {
            text("-ngl");
            text("999");
        }
        GpuSchichten::Auto => {}
    }
    if v.cpu_moe > 0 {
        text("--n-cpu-moe");
        text(&v.cpu_moe.to_string());
    }
    if dialekt.fa_wert {
        text("-fa");
        text(if v.flash_attn { "on" } else { "off" });
    } else if v.flash_attn {
        text("-fa");
    }
    if let Some(k) = &v.cache_type_k {
        text("-ctk");
        text(k);
    }
    if let Some(w) = &v.cache_type_v {
        text("-ctv");
        text(w);
    }
    if let Some(t) = v.threads {
        text("-t");
        text(&t.to_string());
    }
    if let Some(draft) = draft {
        a.push(OsString::from("-md"));
        a.push(draft.as_os_str().to_owned());
        a.push(OsString::from("--spec-draft-n-max"));
        a.push(OsString::from(v.draft_max.to_string()));
    }
    a.extend(v.extra_args.iter().map(OsString::from));
    a
}

/// Port aus der Basis-URL eines verwalteten Servers (nur `http://127.0.0.1` oder `localhost`).
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn die URL nicht `http://` auf Loopback ist oder
/// keinen gueltigen Port in `1024..=65535` enthaelt.
pub fn port_aus_url(url: &str) -> Result<u16, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("verwalteter Server: Adresse {url} muss mit http:// beginnen"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("verwalteter Server: Adresse {url} braucht einen Port"))?;
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return Err(format!(
            "verwalteter Server: Adresse {url} muss 127.0.0.1 oder localhost sein"
        ));
    }
    match port.parse::<u16>() {
        Ok(p) if p >= 1024 => Ok(p),
        _ => Err(format!(
            "verwalteter Server: Port in {url} ungültig (1024..65535)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anzeigename_ist_nie_ein_pfad() {
        for (angabe, erwartet) in [
            ("/models/qwen/x.gguf", "x.gguf"),
            ("/models/qwen/x.gguf/", "x.gguf"),
            ("/models/qwen/x.gguf//", "x.gguf"),
            ("/", ""),
            ("///", ""),
            ("", ""),
            ("x.gguf", "x.gguf"),
            ("rel/ordner/x.gguf", "x.gguf"),
            ("~/m/x.gguf", "x.gguf"),
            ("ollama:qwen3-coder:30b", "ollama:qwen3-coder:30b"),
            ("ollama:hf.co/user/modell:Q4", "ollama:hf.co/user/modell:Q4"),
            ("/m/a b (1)\\x'\"<b>&.gguf", "a b (1)\\x'\"<b>&.gguf"),
            ("/m/ä ö ü.gguf", "ä ö ü.gguf"),
        ] {
            assert_eq!(modell_anzeigename(angabe), erwartet, "{angabe:?}");
        }
    }

    #[test]
    fn konfig_ohne_pfade_ersetzt_nur_die_pfadfelder() {
        let mut v = Verwaltet::neu("/geheim/dir/haupt.gguf");
        v.draft_model = Some("/geheim/dir/entwurf.gguf".to_owned());
        let mut w = serde_json::to_value(&v).unwrap();
        konfig_ohne_pfade(&mut w);
        assert_eq!(w["model_name"], "haupt.gguf");
        assert_eq!(w["draft_model_name"], "entwurf.gguf");
        assert_eq!(w["model_source"], "file");
        assert_eq!(w["draft_model_source"], "file");
        assert!(w.get("model").is_none() && w.get("draft_model").is_none());
        assert_eq!(w["ctx"], 32768);
        assert!(!w.to_string().contains("geheim"));

        let mut o = serde_json::to_value(Verwaltet::neu("ollama:a:b")).unwrap();
        konfig_ohne_pfade(&mut o);
        assert_eq!(o["model_name"], "ollama:a:b");
        assert_eq!(o["model_source"], "ollama");
        assert!(o["draft_model_name"].is_null() && o["draft_model_source"].is_null());

        // Eine Datei namens `ollama:x.gguf` bleibt eine Datei (Name allein ist nicht eindeutig).
        let mut d = serde_json::to_value(Verwaltet::neu("/m/ollama:qwen3.gguf")).unwrap();
        konfig_ohne_pfade(&mut d);
        assert_eq!(d["model_name"], "ollama:qwen3.gguf");
        assert_eq!(d["model_source"], "file");

        let mut kein_objekt = serde_json::Value::Null;
        konfig_ohne_pfade(&mut kein_objekt);
        assert!(kein_objekt.is_null());
    }

    fn gut() -> Verwaltet {
        let mut v = Verwaltet::neu("ollama:qwen3-coder:30b");
        v.cache_type_k = Some("q8_0".to_owned());
        v.cache_type_v = Some("q8_0".to_owned());
        v.cpu_moe = 20;
        v.threads = Some(16);
        v
    }

    #[test]
    fn beispiel_aus_der_spec_wird_gelesen() {
        let text = r#"{"model":"ollama:qwen3-coder:30b","alias":"qwen3-coder-30b",
            "ctx":32768,"gpu_layers":"auto","cpu_moe":0,"flash_attn":true,
            "cache_type_k":"q8_0","cache_type_v":"q8_0","threads":null,
            "draft_model":null,"draft_max":16,"idle_stop_min":15,"extra_args":[]}"#;
        let v: Verwaltet = serde_json::from_str(text).unwrap();
        v.pruefen().unwrap();
        assert_eq!(v.gpu_layers, GpuSchichten::Auto);
        let zurueck: Verwaltet = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(zurueck, v);
        let n: Verwaltet =
            serde_json::from_str(r#"{"model":"/a/b.gguf","gpu_layers":12}"#).unwrap();
        assert_eq!(n.gpu_layers, GpuSchichten::Zahl(12));
        assert!(
            serde_json::from_str::<Verwaltet>(r#"{"model":"/a/b.gguf","gpu_layers":"x"}"#).is_err()
        );
        assert!(
            serde_json::from_str::<Verwaltet>(r#"{"model":"/a/b.gguf","unbekannt":1}"#).is_err()
        );
    }

    #[test]
    fn validierung_lehnt_schlechtes_ab() {
        gut().pruefen().unwrap();
        let mut v = gut();
        v.model = "relativ.gguf".to_owned();
        assert!(v.pruefen().is_err());
        v.model = "/a/../b.gguf".to_owned();
        assert!(v.pruefen().is_err());
        v.model = "ollama:../x".to_owned();
        assert!(v.pruefen().is_err());
        let mut v = gut();
        v.ctx = 10;
        assert!(v.pruefen().is_err());
        let mut v = gut();
        v.cache_type_k = Some("evil".to_owned());
        assert!(v.pruefen().unwrap_err().contains("cache_type_k"));
        let mut v = gut();
        v.flash_attn = false;
        assert!(v.pruefen().unwrap_err().contains("flash_attn"));
        let mut v = gut();
        v.alias = Some("a b".to_owned());
        assert!(v.pruefen().is_err());
        let mut v = gut();
        v.draft_model = Some("x.bin".to_owned());
        assert!(v.pruefen().is_err());
    }

    #[test]
    fn erlaubtliste_fuer_extra_args() {
        let s = |l: &[&str]| l.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(extra_args_pruefen(&s(&["-lm", "mmap", "-b", "2048", "-sm", "layer"])).is_ok());
        for schlecht in [
            s(&["--host", "0.0.0.0"]),
            s(&["--api-key-file", "/x"]),
            s(&["-m", "/x.gguf"]),
            s(&["--lora", "/x"]),
            s(&["--chat-template-file", "/x"]),
            s(&["--log-file", "/x"]),
            s(&["--port", "1"]),
            s(&["-b"]),
            s(&["-b", "abc"]),
            s(&["-b", "0"]),
            s(&["-sm", "evil"]),
            s(&["--no-mmap"]),
            s(&["--no-mmap=1"]),
            s(&["2048"]),
            vec!["--no-warmup".to_owned(); 40],
        ] {
            assert!(extra_args_pruefen(&schlecht).is_err(), "{schlecht:?}");
        }
    }

    fn text(a: &[OsString]) -> Vec<String> {
        a.iter().map(|x| x.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn kommandozeile_neuer_dialekt() {
        let a = text(&kommandozeile(
            &gut(),
            "llama",
            Path::new("/m/model.gguf"),
            None,
            8091,
            Dialekt::default(),
        ));
        let erwartet = [
            "-m",
            "/m/model.gguf",
            "--alias",
            "llama",
            "--host",
            "127.0.0.1",
            "--port",
            "8091",
            "-c",
            "32768",
            "-np",
            "1",
            "--jinja",
            "--no-webui",
            "--slots",
            "--n-cpu-moe",
            "20",
            "-fa",
            "on",
            "-ctk",
            "q8_0",
            "-ctv",
            "q8_0",
            "-t",
            "16",
        ];
        assert_eq!(a, erwartet);
    }

    #[test]
    fn kommandozeile_alter_dialekt_draft_und_extra() {
        let mut v = Verwaltet::neu("/m/a.gguf");
        v.alias = Some("a".to_owned());
        v.gpu_layers = GpuSchichten::Zahl(20);
        v.draft_model = Some("/m/d.gguf".to_owned());
        v.draft_max = 8;
        v.extra_args = vec!["--no-warmup".to_owned()];
        let alt = Dialekt {
            fa_wert: false,
            ngl_auto: false,
        };
        let a = text(&kommandozeile(
            &v,
            "x",
            Path::new("/m/a.gguf"),
            Some(Path::new("/m/d.gguf")),
            9000,
            alt,
        ));
        assert!(a.windows(2).any(|w| w == ["-ngl", "20"]));
        assert!(a.windows(2).any(|w| w == ["-md", "/m/d.gguf"]));
        assert!(a.windows(2).any(|w| w == ["--spec-draft-n-max", "8"]));
        assert!(a.contains(&"-fa".to_owned()) && !a.contains(&"on".to_owned()));
        assert_eq!(a.last().unwrap(), "--no-warmup");
        v.gpu_layers = GpuSchichten::Auto;
        v.flash_attn = false;
        let a = text(&kommandozeile(
            &v,
            "x",
            Path::new("/m/a.gguf"),
            None,
            9000,
            alt,
        ));
        assert!(a.windows(2).any(|w| w == ["-ngl", "999"]));
        assert!(!a.contains(&"-fa".to_owned()));
    }

    #[test]
    fn dialekt_und_unbekannte_optionen() {
        let neu = "-fa,   --flash-attn [on|off|auto]  set Flash Attention\n-ngl, --n-gpu-layers N  max layers (auto)";
        assert_eq!(
            dialekt_aus_hilfe(neu),
            Dialekt {
                fa_wert: true,
                ngl_auto: true
            }
        );
        let alt = "-fa,   --flash-attn   enable flash attention\n-ngl, --n-gpu-layers N  number of layers";
        assert_eq!(
            dialekt_aus_hilfe(alt),
            Dialekt {
                fa_wert: false,
                ngl_auto: false
            }
        );
        let argv: Vec<OsString> = ["-m", "x", "-c", "5", "--neu-option", "-1"]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            unbekannte_optionen("-m, --model\n -c, --ctx-size", &argv),
            vec!["--neu-option".to_owned()]
        );
        assert!(unbekannte_optionen("", &argv).is_empty());
    }

    #[test]
    fn port_aus_adresse() {
        assert_eq!(port_aus_url("http://127.0.0.1:8091/v1"), Ok(8091));
        assert_eq!(port_aus_url("http://localhost:9000"), Ok(9000));
        for schlecht in [
            "http://127.0.0.1/v1",
            "https://127.0.0.1:8091",
            "http://[::1]:8091",
            "http://127.0.0.2:8091",
            "http://127.0.0.1:80",
            "http://127.0.0.1:x",
        ] {
            assert!(port_aus_url(schlecht).is_err(), "{schlecht}");
        }
    }
}
