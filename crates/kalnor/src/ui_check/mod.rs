//! UI-Konsistenz-, Anti-AI-Slop- und Copy-Qualitaetsgate (`kalnor ui-check`).
//!
//! Prueft statisch Design-Tokens, Inline-Stile, KI-Klischees, Entwickler-Jargon
//! und Anrede-Konsistenz sowie optional per Headless-Browser (CDP) Geometrie,
//! Alignment, WCAG-Kontrast und seitenuebergreifendes Look & Feel.

pub mod browser;
pub mod copy;
pub mod style;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::UiCheckArgs;
use crate::fehler::Fehler;

const SCHEMA: &str = include_str!("../../../../schemas/ui_profile.schema.json");
const MAX_PROFIL_BYTES: u64 = 64 * 1024;
const STANDARD_IGNORE: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
    "vendor",
];

/// Schweregrad eines UI-Pruefbefunds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schwere {
    /// Blockierender Fehler.
    Error,
    /// Nicht-blockierende Warnung.
    Warn,
}

/// Fachliche Kategorie eines UI-Pruefbefunds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kategorie {
    /// Stil-, Farb-, Schrift- oder Verlaufsregel.
    Style,
    /// Sichtbarer UI-Text, Jargon oder Anrede.
    Copy,
    /// Geometrie, Ausrichtung oder Seitenbreite.
    Layout,
    /// Seitenuebergreifende oder native Konsistenz.
    Consistency,
    /// Farbkontrast.
    Contrast,
}

/// Einzelner Befund aus statischer oder Browser-gestuetzter UI-Pruefung.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Befund {
    /// Schweregrad (`error` oder `warn`).
    pub schwere: Schwere,
    /// Fachliche Kategorie des Befunds.
    pub kategorie: Kategorie,
    /// Stabiler Regelbezeichner.
    pub regel: String,
    /// Fundort (Datei:Zeile, Route:Viewport oder Adapter).
    pub ort: String,
    /// Menschenlesbare Beschreibung des Befunds.
    pub meldung: String,
}

/// Extrahierter sichtbarer UI-Text samt Rolle und Fundort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SichtbarerText {
    /// Semantische Rolle (z.B. `button`, `tab`, `label`, `heading`).
    pub rolle: String,
    /// Fundort (Datei:Zeile, JSON-Pointer oder Route:Viewport).
    pub ort: String,
    /// Bereinigter sichtbarer Text.
    pub text: String,
}

/// Erkannter oder konfigurierter UI-Technologie-Adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiAdapter {
    /// Web-Oberflaeche (HTML/CSS/JS, optional Browser-Audit).
    Web,
    /// Flutter-Anwendung (Dart/ARB).
    Flutter,
    /// WPF-Desktopanwendung (XAML/RESX).
    Wpf,
}

impl UiAdapter {
    /// Stabiler Kleinbuchstabenname des Adapters.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Flutter => "flutter",
            Self::Wpf => "wpf",
        }
    }
}

/// Validiertes Projektprofil fuer `kalnor ui-check`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiProfil {
    /// Schemaversion des Profils.
    pub version: u64,
    /// Adapterwahl (`auto`, `web`, `flutter` oder `wpf`).
    #[serde(default = "standard_adapter")]
    pub adapter: String,
    /// Anwendungsdomaene (`tool-dense`, `business-clean`, `game-diegetic`).
    pub domain: String,
    /// Sprache der Oberflaeche (z.B. `de`).
    pub language: String,
    /// Vereinbarte Anredeform (`du` oder `sie`).
    pub address_form: String,
    /// Design- und Stilregeln.
    pub design: DesignRegeln,
    /// Regeln fuer sichtbare UI-Texte.
    pub copy: CopyRegeln,
    /// Optionale Browser-/CDP-Pruefkonfiguration.
    #[serde(default)]
    pub browser: Option<BrowserKonfig>,
}

fn standard_adapter() -> String {
    "auto".to_owned()
}

/// Design-, Layout- und Kontrastregeln eines UI-Profils.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignRegeln {
    /// Projektrelative Token-Dateien, in denen rohe Farbwerte erlaubt sind.
    pub token_files: Vec<String>,
    /// Explizite Liste zu pruefender Stil-/UI-Dateien (leer = Auto-Erkennung).
    pub style_files: Vec<String>,
    /// Nicht erlaubte Standard-Schriftarten.
    pub banned_fonts: Vec<String>,
    /// Generische KI-Farbverlaeufe melden.
    pub ban_generic_gradients: bool,
    /// Inline-`style`-Attribute in HTML verbieten.
    pub ban_inline_styles: bool,
    /// Zulaessige Hoehenabweichung gleichartiger Bedienelemente in Pixeln.
    pub control_height_tolerance_px: u32,
    /// Zulaessige Ausrichtungsabweichung in Pixeln.
    pub alignment_tolerance_px: u32,
    /// Mindestkontrast in Prozent (z.B. `450` fuer 4.5:1).
    pub min_contrast_percent: u32,
    /// Layoutmodus fuer die Desktop-Breitenpruefung.
    #[serde(default = "standard_layout_mode")]
    pub layout_mode: String,
    /// Mindestnutzung der Desktop-Viewportbreite in Prozent.
    #[serde(default = "standard_min_desktop_width_usage_percent")]
    pub min_desktop_width_usage_percent: u32,
    /// Maximale Zeichenzahl pro Fliesstextzeile.
    #[serde(default = "standard_max_prose_chars_per_line")]
    pub max_prose_chars_per_line: u32,
}

fn standard_layout_mode() -> String {
    "workspace-full".to_owned()
}

fn standard_min_desktop_width_usage_percent() -> u32 {
    75
}

fn standard_max_prose_chars_per_line() -> u32 {
    90
}

/// Regeln fuer sichtbare Texte in `kalnor ui-check`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyRegeln {
    /// Explizite Liste zu pruefender Textquellen (leer = Auto-Erkennung).
    pub source_files: Vec<String>,
    /// Maximale Zeichenlaenge fuer Button- und Tab-Beschriftungen.
    pub max_button_chars: usize,
    /// Maximale Wortanzahl fuer Button- und Tab-Beschriftungen.
    pub max_button_words: usize,
    /// Emojis und dekorative Pfeile in Kontrollelementen verbieten.
    pub ban_emojis_in_controls: bool,
    /// Typische KI-Floskeln melden.
    pub ban_ai_cliches: bool,
    /// Entwickler-Jargon und interne Kuerzel melden.
    pub ban_dev_leakage: bool,
    /// Ausdruecklich erlaubte Fachbegriffe oder Kuerzel.
    pub allow_terms: Vec<String>,
    /// Projektweit verbotene Begriffe.
    pub forbidden_terms: Vec<String>,
}

/// Konfiguration fuer das optionale Headless-Browser-Audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserKonfig {
    /// Loopback-Basis-URL der laufenden Web-Oberflaeche.
    #[serde(default)]
    pub url: Option<String>,
    /// Zu pruefende Viewport-Groessen.
    #[serde(default)]
    pub viewports: Option<Vec<ViewportSpec>>,
    /// Zu pruefende Routen und optionale Klick-/Warteselektoren.
    #[serde(default)]
    pub routes: Option<Vec<RouteSpec>>,
    /// Optionaler Ausgabeordner fuer Screenshots.
    #[serde(default)]
    pub screenshots_dir: Option<String>,
    /// Optionaler Zielpfad fuer den extrahierten Copy-Dump.
    #[serde(default)]
    pub copy_dump_path: Option<String>,
}

/// Beschreibung einer zu pruefenden Viewport-Groesse.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewportSpec {
    /// Anzeigename des Viewports (z.B. `desktop`).
    pub name: String,
    /// Viewport-Breite in Pixeln.
    pub width: u32,
    /// Viewport-Hoehe in Pixeln.
    pub height: u32,
}

/// Beschreibung einer zu pruefenden Browser-Route.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteSpec {
    /// Kurzer Bezeichner fuer Bericht und Screenshot-Dateinamen.
    pub name: String,
    /// Relativer URL-Pfad auf der Loopback-Instanz.
    pub path: String,
    /// Optionaler CSS-Selektor, der vor der Messung geklickt wird.
    #[serde(default)]
    pub click_selector: Option<String>,
    /// Optionaler CSS-Selektor, auf dessen Sichtbarkeit gewartet wird.
    #[serde(default)]
    pub wait_selector: Option<String>,
}

/// Zusammenfassender Bericht eines `kalnor ui-check`-Laufs.
#[derive(Debug, Clone, Serialize)]
pub struct Bericht {
    /// Verwendeter UI-Adapter.
    pub adapter: String,
    /// Verwendete Profildomaene.
    pub domain: String,
    /// Anzahl der Befunde mit Schwere `Error`.
    pub errors: usize,
    /// Anzahl der Befunde mit Schwere `Warn`.
    pub warnings: usize,
    /// Anzahl gepruefter Browser-Ansichten (Routen * Viewports).
    pub pages_checked: usize,
    /// Anzahl gepruefter sichtbarer UI-Texte.
    pub texts_checked: usize,
    /// Pfade erzeugter Screenshots.
    pub screenshots: Vec<String>,
    /// Deduplizierte und sortierte Befundliste.
    pub findings: Vec<Befund>,
}

impl UiProfil {
    /// Baut ein typgeprueftes Preset fuer die gaengigen Anwendungsdomaenen.
    ///
    /// # Errors
    /// Gibt `Fehler::Bedienung` zurueck, wenn `domain` kein bekanntes Preset ist.
    pub fn standard(domain: &str) -> Result<Self, Fehler> {
        let clean_domain = match domain.trim() {
            "tool-dense" | "business-clean" | "game-diegetic" => domain.trim().to_owned(),
            other => {
                return Err(Fehler::Bedienung(format!(
                    "ui-check: unbekanntes Preset `{other}` (erlaubt: tool-dense, business-clean, game-diegetic)"
                )));
            }
        };
        let (max_button_chars, max_button_words, address_form, allow_terms) =
            match clean_domain.as_str() {
                "game-diegetic" => (28, 4, "du".to_owned(), Vec::new()),
                "business-clean" => (32, 5, "sie".to_owned(), Vec::new()),
                _ => (
                    36,
                    5,
                    "du".to_owned(),
                    vec!["API".to_owned(), "CLI".to_owned()],
                ),
            };
        Ok(Self {
            version: 1,
            adapter: standard_adapter(),
            domain: clean_domain,
            language: "de".to_owned(),
            address_form,
            design: DesignRegeln {
                token_files: Vec::new(),
                style_files: Vec::new(),
                banned_fonts: vec![
                    "Inter".to_owned(),
                    "Roboto".to_owned(),
                    "Arial".to_owned(),
                    "Helvetica".to_owned(),
                ],
                ban_generic_gradients: true,
                ban_inline_styles: true,
                control_height_tolerance_px: 2,
                alignment_tolerance_px: 2,
                min_contrast_percent: 450,
                layout_mode: standard_layout_mode(),
                min_desktop_width_usage_percent: standard_min_desktop_width_usage_percent(),
                max_prose_chars_per_line: standard_max_prose_chars_per_line(),
            },
            copy: CopyRegeln {
                source_files: Vec::new(),
                max_button_chars,
                max_button_words,
                ban_emojis_in_controls: true,
                ban_ai_cliches: true,
                ban_dev_leakage: true,
                allow_terms,
                forbidden_terms: Vec::new(),
            },
            browser: None,
        })
    }
}

fn validierer() -> Result<&'static jsonschema::Validator, String> {
    static VALIDIERER: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    VALIDIERER
        .get_or_init(|| {
            let schema: Value = serde_json::from_str(SCHEMA)
                .map_err(|f| format!("ui_profile.schema.json nicht lesbar: {f}"))?;
            jsonschema::options()
                .offline()
                .build(&schema)
                .map_err(|f| format!("ui_profile.schema.json nicht baubar: {f}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Laedt und validiert `.kalnor/ui-profile.json` oder faellt auf das Preset zurueck,
/// wenn keine explizite `--profile`-Datei gefordert wurde.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn die Profildatei fehlt, ein Symlink ist, das Groessenlimit
/// ueberschreitet, ausserhalb von `root` liegt, ungueltiges JSON enthaelt oder das Schema verletzt.
pub fn lade_profil(
    root: &Path,
    pfad_opt: Option<&Path>,
    preset_opt: Option<&str>,
) -> Result<UiProfil, Fehler> {
    let ziel = match pfad_opt {
        Some(p) => {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            }
        }
        None => {
            let standard = root.join(".kalnor/ui-profile.json");
            if !standard.exists() && fs::symlink_metadata(&standard).is_err() {
                return UiProfil::standard(preset_opt.unwrap_or("tool-dense"));
            }
            standard
        }
    };

    let meta = fs::symlink_metadata(&ziel).map_err(|e| {
        Fehler::Bedienung(format!(
            "ui-check: UI-Profil {} nicht lesbar: {e}",
            ziel.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Fehler::Bedienung(format!(
            "ui-check: UI-Profil {} muss eine regulaere Datei (kein Symlink) sein",
            ziel.display()
        )));
    }
    if meta.len() > MAX_PROFIL_BYTES {
        return Err(Fehler::Bedienung(format!(
            "ui-check: UI-Profil {} ueberschreitet {MAX_PROFIL_BYTES} Bytes",
            ziel.display()
        )));
    }
    let kanonisch = fs::canonicalize(&ziel).map_err(|e| {
        Fehler::Bedienung(format!(
            "ui-check: UI-Profil {} nicht aufloesbar: {e}",
            ziel.display()
        ))
    })?;
    if !kanonisch.starts_with(root) {
        return Err(Fehler::Bedienung(format!(
            "ui-check: UI-Profil {} liegt ausserhalb von {}",
            kanonisch.display(),
            root.display()
        )));
    }

    let text = fs::read_to_string(&kanonisch).map_err(Fehler::Io)?;
    let wert: Value = serde_json::from_str(&text)
        .map_err(|e| Fehler::Bedienung(format!("ui-check: UI-Profil JSON ungueltig: {e}")))?;
    let val = validierer().map_err(Fehler::Bedienung)?;
    if let Err(err) = val.validate(&wert) {
        return Err(Fehler::Bedienung(format!(
            "ui-check: UI-Profil verletzt Schema: {err}"
        )));
    }
    let profil: UiProfil = serde_json::from_value(wert)
        .map_err(|e| Fehler::Bedienung(format!("ui-check: UI-Profil unbrauchbar: {e}")))?;
    Ok(profil)
}

/// Bestimmt den UI-Adapter aus explizitem Profilfeld (`web`, `flutter`, `wpf`)
/// oder automatisch anhand von Projektmarkern (`pubspec.yaml`, `.csproj`+WPF/XAML).
///
/// # Errors
/// Gibt `Fehler::Bedienung` zurueck, wenn das Profil einen unbekannten Adapter nennt.
pub fn erkenne_adapter(root: &Path, profil: &UiProfil) -> Result<UiAdapter, Fehler> {
    match profil.adapter.trim().to_ascii_lowercase().as_str() {
        "web" => return Ok(UiAdapter::Web),
        "flutter" => return Ok(UiAdapter::Flutter),
        "wpf" => return Ok(UiAdapter::Wpf),
        "" | "auto" => {}
        anderer => {
            return Err(Fehler::Bedienung(format!(
                "ui-check: unbekannter Adapter `{anderer}` (erlaubt: auto, web, flutter, wpf)"
            )));
        }
    }
    if root.join("pubspec.yaml").is_file() {
        return Ok(UiAdapter::Flutter);
    }
    if hat_wpf_projekt(root) {
        return Ok(UiAdapter::Wpf);
    }
    Ok(UiAdapter::Web)
}

fn hat_wpf_projekt(root: &Path) -> bool {
    let mut csproj_gefunden = false;
    let mut xaml_gefunden = false;
    let mut ebenen = vec![(root.to_path_buf(), 0_usize)];
    while let Some((dir, tiefe)) = ebenen.pop() {
        let Ok(eintraege) = fs::read_dir(&dir) else {
            continue;
        };
        for eintrag in eintraege.flatten() {
            let p = eintrag.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if tiefe < 2 && !STANDARD_IGNORE.contains(&name) && name != "bin" && name != "obj" {
                    ebenen.push((p, tiefe + 1));
                }
            } else if meta.is_file() {
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ext == "csproj" {
                    csproj_gefunden = true;
                    if let Ok(inhalt) = fs::read_to_string(&p)
                        && inhalt
                            .to_ascii_lowercase()
                            .contains("<usewpf>true</usewpf>")
                    {
                        return true;
                    }
                } else if ext == "xaml" {
                    xaml_gefunden = true;
                }
            }
        }
    }
    csproj_gefunden && xaml_gefunden
}

/// Fuehrt nur fest codierte, shell-freie native Testkommandos fuer Flutter oder WPF aus.
fn native_tests_ausfuehren(root: &Path, adapter: UiAdapter, befunde: &mut Vec<Befund>) {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let (programm, args): (&str, &[&str]) = match adapter {
        UiAdapter::Flutter => ("flutter", &["test", "--no-pub"]),
        UiAdapter::Wpf => ("dotnet", &["test", "--nologo"]),
        UiAdapter::Web => return,
    };

    let mut kind = match Command::new(programm)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(k) => k,
        Err(e) => {
            befunde.push(Befund {
                schwere: Schwere::Error,
                kategorie: Kategorie::Consistency,
                regel: "native_test_failed".to_owned(),
                ort: adapter.name().to_owned(),
                meldung: format!(
                    "Nativer Testlauf `{programm} {}` konnte nicht gestartet werden: {e}",
                    args.join(" ")
                ),
            });
            return;
        }
    };

    let frist = Instant::now() + Duration::from_secs(120);
    loop {
        match kind.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    befunde.push(Befund {
                        schwere: Schwere::Error,
                        kategorie: Kategorie::Consistency,
                        regel: "native_test_failed".to_owned(),
                        ort: adapter.name().to_owned(),
                        meldung: format!(
                            "Nativer Testlauf `{programm} {}` fehlgeschlagen (Exit {:?}).",
                            args.join(" "),
                            status.code()
                        ),
                    });
                }
                break;
            }
            Ok(None) => {
                if Instant::now() >= frist {
                    let _ = kind.kill();
                    let _ = kind.wait();
                    befunde.push(Befund {
                        schwere: Schwere::Error,
                        kategorie: Kategorie::Consistency,
                        regel: "native_test_failed".to_owned(),
                        ort: adapter.name().to_owned(),
                        meldung: format!(
                            "Nativer Testlauf `{programm} {}` nach 120 s abgebrochen.",
                            args.join(" ")
                        ),
                    });
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                befunde.push(Befund {
                    schwere: Schwere::Error,
                    kategorie: Kategorie::Consistency,
                    regel: "native_test_failed".to_owned(),
                    ort: adapter.name().to_owned(),
                    meldung: format!("Warten auf nativen Testlauf fehlgeschlagen: {e}"),
                });
                break;
            }
        }
    }
}

/// Prueft das gesamte Projekt (statischer Style-, statischer Copy- und optional Browser-Sensor).
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der Wurzelordner nicht aufloesbar ist, Profil/Adapter
/// ungueltig sind, einer der Sensoren fehlschlaegt oder der Copy-Dump nicht geschrieben werden kann.
pub fn pruefe_projekt(args: &UiCheckArgs) -> Result<Bericht, Fehler> {
    let root = fs::canonicalize(&args.root).map_err(|e| {
        Fehler::Bedienung(format!(
            "ui-check: Wurzelordner {} nicht lesbar: {e}",
            args.root.display()
        ))
    })?;
    let profil = lade_profil(&root, args.profile.as_deref(), args.preset.as_deref())?;
    let adapter = erkenne_adapter(&root, &profil)?;

    let mut befunde = style::pruefen(&root, &profil, adapter)?;
    let (mut texte, statische_copy_befunde) = copy::pruefen_dateien(&root, &profil, adapter)?;
    befunde.extend(statische_copy_befunde);

    if args.native_test {
        native_tests_ausfuehren(&root, adapter, &mut befunde);
    }

    let url_opt = if args.no_browser || adapter != UiAdapter::Web {
        None
    } else {
        args.url
            .clone()
            .or_else(|| profil.browser.as_ref().and_then(|b| b.url.clone()))
    };

    let mut pages_checked = 0_usize;
    let mut screenshots = Vec::new();
    if let Some(url) = url_opt {
        let shots_dir = args.screenshots.clone().or_else(|| {
            profil
                .browser
                .as_ref()
                .and_then(|b| b.screenshots_dir.as_ref())
                .map(|s| root.join(s))
        });
        let erg = browser::pruefen(&url, &profil, shots_dir.as_deref())?;
        pages_checked = erg.seiten_geprueft;
        screenshots = erg.screenshots;
        let live_copy_befunde = copy::pruefe_texte(&erg.texte, &profil);
        texte.extend(erg.texte);
        befunde.extend(erg.befunde);
        befunde.extend(live_copy_befunde);
    }

    if let Some(dump_pfad) = args.copy_dump.clone().or_else(|| {
        profil
            .browser
            .as_ref()
            .and_then(|b| b.copy_dump_path.as_ref())
            .map(|s| root.join(s))
    }) {
        schreibe_copy_dump(&dump_pfad, &texte)?;
    }

    // Deterministisch nach Schwere -> Kategorie -> Ort sortieren und deduplizieren.
    let einzig: BTreeSet<Befund> = befunde.into_iter().collect();
    let findings: Vec<Befund> = einzig.into_iter().collect();
    let errors = findings
        .iter()
        .filter(|b| b.schwere == Schwere::Error)
        .count();
    let warnings = findings
        .iter()
        .filter(|b| b.schwere == Schwere::Warn)
        .count();

    Ok(Bericht {
        adapter: adapter.name().to_owned(),
        domain: profil.domain,
        errors,
        warnings,
        pages_checked,
        texts_checked: texte.len(),
        screenshots,
        findings,
    })
}

/// CLI-Einstiegspunkt fuer `kalnor ui-check`.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn die Projektpruefung oder die JSON-Serialisierung fehlschlaegt.
pub fn ausfuehren(args: UiCheckArgs) -> Result<i32, Fehler> {
    let json_modus = args.json;
    let bericht = pruefe_projekt(&args)?;
    if json_modus {
        let ausgabe = serde_json::to_string_pretty(&bericht)?;
        println!("{ausgabe}");
    } else {
        println!(
            "ui-check ({}, {}): {} Fehler, {} Warnungen ({} Texte, {} Browser-Ansichten geprüft)",
            bericht.adapter,
            bericht.domain,
            bericht.errors,
            bericht.warnings,
            bericht.texts_checked,
            bericht.pages_checked
        );
        for b in &bericht.findings {
            let sev = match b.schwere {
                Schwere::Error => "FEHLER",
                Schwere::Warn => "WARNUNG",
            };
            let kat = match b.kategorie {
                Kategorie::Style => "style",
                Kategorie::Copy => "copy",
                Kategorie::Layout => "layout",
                Kategorie::Consistency => "consistency",
                Kategorie::Contrast => "contrast",
            };
            println!("[{sev}] {kat}/{} @ {}: {}", b.regel, b.ort, b.meldung);
        }
        if !bericht.screenshots.is_empty() {
            println!("Screenshots: {}", bericht.screenshots.join(", "));
        }
    }
    Ok(if bericht.errors > 0 { 1 } else { 0 })
}

fn schreibe_copy_dump(pfad: &Path, texte: &[SichtbarerText]) -> Result<(), Fehler> {
    if let Some(eltern) = pfad.parent()
        && !eltern.as_os_str().is_empty()
    {
        fs::create_dir_all(eltern).map_err(Fehler::Io)?;
    }
    let mut zeilen = Vec::with_capacity(texte.len() + 1);
    zeilen.push(format!("# Extrahierte UI-Texte ({})", texte.len()));
    for t in texte {
        zeilen.push(format!("[{}] {} | {}", t.rolle, t.ort, t.text));
    }
    fs::write(pfad, zeilen.join("\n")).map_err(Fehler::Io)
}

/// Prueft eine projektrelative Datei auf Symlink-/Pfadausbruch und Groessenlimit.
pub(crate) fn sichere_projektdatei(
    root: &Path,
    rel: &str,
    max_bytes: u64,
    erforderlich: bool,
) -> Result<Option<(PathBuf, String)>, Fehler> {
    let sauber = rel.trim();
    if sauber.is_empty() || sauber.starts_with('/') || sauber.contains("..") {
        return Err(Fehler::Bedienung(format!(
            "ui-check: ungueltiger Projektpfad `{rel}`"
        )));
    }
    let pfad = root.join(sauber);
    let meta = match fs::symlink_metadata(&pfad) {
        Ok(m) => m,
        Err(e) => {
            if erforderlich {
                return Err(Fehler::Bedienung(format!(
                    "ui-check: konfigurierte Datei `{sauber}` fehlt: {e}"
                )));
            }
            return Ok(None);
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Fehler::Bedienung(format!(
            "ui-check: `{sauber}` muss eine regulaere Datei (kein Symlink) sein"
        )));
    }
    if meta.len() > max_bytes {
        return Err(Fehler::Bedienung(format!(
            "ui-check: `{sauber}` ueberschreitet {max_bytes} Bytes"
        )));
    }
    let kanonisch = fs::canonicalize(&pfad).map_err(Fehler::Io)?;
    if !kanonisch.starts_with(root) {
        return Err(Fehler::Bedienung(format!(
            "ui-check: `{sauber}` verlaesst den Projektordner"
        )));
    }
    Ok(Some((kanonisch, sauber.to_owned())))
}

/// Sammelt sortierte, regulaere Dateien unter `root` mit einer der `endungen`,
/// unter Auslassung typischer Build-/Cache-/Vendor-Ordner und Symlinks.
pub(crate) fn sammle_projektdateien(root: &Path, endungen: &[&str]) -> Vec<PathBuf> {
    let mut ergebnis = Vec::new();
    let mut stapel = vec![root.to_path_buf()];
    while let Some(dir) = stapel.pop() {
        let Ok(eintraege) = fs::read_dir(&dir) else {
            continue;
        };
        for eintrag in eintraege.flatten() {
            let p = eintrag.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !STANDARD_IGNORE.contains(&name) {
                    stapel.push(p);
                }
            } else if meta.is_file() {
                let passt = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| endungen.iter().any(|x| ext.eq_ignore_ascii_case(x)));
                if passt {
                    ergebnis.push(p);
                }
            }
        }
    }
    ergebnis.sort();
    ergebnis
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_ist_gueltiges_2020_12_und_offline_baubar() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        jsonschema::meta::validate(&schema).expect("Meta-Schema 2020-12");
        assert!(validierer().is_ok());
    }

    #[test]
    fn lade_profil_lehnt_symlink_und_ungueltiges_schema_ab() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".kalnor")).unwrap();
        fs::write(root.join("ziel.json"), "{}").unwrap();
        std::os::unix::fs::symlink(root.join("ziel.json"), root.join(".kalnor/ui-profile.json"))
            .unwrap();
        assert!(lade_profil(&root, None, None).is_err());

        fs::remove_file(root.join(".kalnor/ui-profile.json")).unwrap();
        fs::write(root.join(".kalnor/ui-profile.json"), r#"{"version": 99}"#).unwrap();
        assert!(lade_profil(&root, None, None).is_err());
    }

    #[test]
    fn schema_akzeptiert_adapter_und_auto_erkennung_unterscheidet_flutter_wpf_web() {
        let val = validierer().unwrap();
        for adapter in ["auto", "web", "flutter", "wpf"] {
            let p = serde_json::json!({
                "version": 1,
                "adapter": adapter,
                "domain": "tool-dense",
                "language": "de",
                "address_form": "du",
                "design": {
                    "token_files": [],
                    "style_files": [],
                    "banned_fonts": ["Inter"],
                    "ban_generic_gradients": true,
                    "ban_inline_styles": true,
                    "control_height_tolerance_px": 2,
                    "alignment_tolerance_px": 2,
                    "min_contrast_percent": 450
                },
                "copy": {
                    "source_files": [],
                    "max_button_chars": 32,
                    "max_button_words": 5,
                    "ban_emojis_in_controls": true,
                    "ban_ai_cliches": true,
                    "ban_dev_leakage": true,
                    "allow_terms": [],
                    "forbidden_terms": []
                }
            });
            assert!(val.validate(&p).is_ok(), "adapter {adapter}");
        }

        let fl = tempfile::tempdir().unwrap();
        fs::write(fl.path().join("pubspec.yaml"), "name: app\n").unwrap();
        let p = UiProfil::standard("tool-dense").unwrap();
        assert_eq!(erkenne_adapter(fl.path(), &p).unwrap(), UiAdapter::Flutter);

        let wpf = tempfile::tempdir().unwrap();
        fs::write(
            wpf.path().join("Demo.csproj"),
            "<Project><PropertyGroup><UseWPF>true</UseWPF></PropertyGroup></Project>",
        )
        .unwrap();
        assert_eq!(erkenne_adapter(wpf.path(), &p).unwrap(), UiAdapter::Wpf);

        let web = tempfile::tempdir().unwrap();
        assert_eq!(erkenne_adapter(web.path(), &p).unwrap(), UiAdapter::Web);
    }
}
