//! Live-Browser-Geometrie-, Kontrast- und seitenuebergreifender Konsistenz-Sensor
//! via Headless Chrome + CDP ueber Node.js (ohne externe npm-Abhaengigkeiten).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use super::{Befund, Kategorie, Schwere, SichtbarerText, UiProfil};
use crate::fehler::Fehler;
use crate::kette::dateien::zufall_hex;

const CDP_AUDIT_MJS: &str = include_str!("cdp_audit.mjs");
const AUDIT_FRIST: Duration = Duration::from_secs(60);

struct TempOrdner(PathBuf);

impl TempOrdner {
    fn neu() -> Result<Self, Fehler> {
        let zufall = zufall_hex(8)?;
        let pfad = std::env::temp_dir().join(format!("kalnor-uicheck-{zufall}"));
        DirBuilder::new()
            .mode(0o700)
            .create(&pfad)
            .map_err(Fehler::Io)?;
        Ok(Self(pfad))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempOrdner {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Aggregiertes Ergebnis eines Headless-Browser-Audits ueber alle Routen und Viewports.
#[derive(Debug)]
pub struct BrowserErgebnis {
    /// Gefundene Layout-, Kontrast-, Stil- und Konsistenzbefunde.
    pub befunde: Vec<Befund>,
    /// Aus den gerenderten Seiten extrahierte sichtbare Texte.
    pub texte: Vec<SichtbarerText>,
    /// Pfade der gespeicherten Screenshots.
    pub screenshots: Vec<String>,
    /// Anzahl der ausgewerteten Seiten-Viewport-Kombinationen.
    pub seiten_geprueft: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CdpAusgabe {
    results: Vec<SeitenAudit>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeitenAudit {
    route: String,
    viewport: String,
    screenshot_path: Option<String>,
    layout_issues: Vec<RohesProblem>,
    contrast_issues: Vec<KontrastProblem>,
    style_fingerprints: Vec<StilFingerabdruck>,
    visible_texts: Vec<RoherText>,
}

#[derive(Debug, Deserialize)]
struct RohesProblem {
    rule: String,
    #[serde(default)]
    severity: Option<String>,
    selector: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KontrastProblem {
    rule: String,
    selector: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StilFingerabdruck {
    kind: String,
    selector: String,
    height_px: i64,
    border_radius: String,
    font_family: String,
}

#[derive(Debug, Deserialize)]
struct RoherText {
    role: String,
    selector: String,
    text: String,
}

/// Prueft, dass die Ziel-URL ausschliesslich Loopback HTTP ohne Userinfo ist.
///
/// # Errors
/// Gibt `Fehler::Bedienung` zurueck, wenn die URL nicht parsbar ist, kein `http://`-Schema nutzt
/// oder auf keinen Loopback-Host zeigt.
pub fn pruefe_loopback_url(url: &str) -> Result<(), Fehler> {
    let sauber = url.trim();
    let auth = kalnor_security::net::parse_authority(sauber)
        .map_err(|err| Fehler::Bedienung(format!("ui-check: {err}: {sauber}")))?;
    if auth.scheme != "http" {
        return Err(Fehler::Bedienung(format!(
            "ui-check: nur Loopback-http:// erlaubt, abgelehnt: {sauber}"
        )));
    }
    if !kalnor_security::net::is_loopback_host(&auth.host) {
        return Err(Fehler::Bedienung(format!(
            "ui-check: nur Loopback-Ziele (127.0.0.1, localhost, [::1]) erlaubt, nicht `{}`",
            auth.host
        )));
    }
    Ok(())
}

/// Fuehrt das Headless-Browser-Audit gegen `base_url` aus.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn `base_url` kein Loopback-HTTP ist, `node` oder Chrome fehlt,
/// temporaere Konfigurationsdateien nicht geschrieben werden koennen, das CDP-Audit fehlschlaegt
/// oder das Timeout ueberschreitet, oder die Ergebnisdatei nicht lesbar ist.
pub fn pruefen(
    base_url: &str,
    profil: &UiProfil,
    screenshots_dir: Option<&Path>,
) -> Result<BrowserErgebnis, Fehler> {
    pruefe_loopback_url(base_url)?;
    let node_bin = finde_node().ok_or_else(|| {
        Fehler::Bedienung("ui-check: `node` wurde nicht gefunden (benoetigt Node >= 22)".to_owned())
    })?;
    let chrome_bin = finde_chrome().ok_or_else(|| {
        Fehler::Bedienung(
            "ui-check: kein Chrome/Chromium gefunden (KALNOR_CHROME_BIN, Playwright cache oder /usr/bin/google-chrome-stable)".to_owned(),
        )
    })?;

    let temp = TempOrdner::neu()?;
    let skript_pfad = temp.path().join("cdp_audit.mjs");
    let cfg_pfad = temp.path().join("config.json");
    let result_pfad = temp.path().join("result.json");
    schreibe_streng(&skript_pfad, CDP_AUDIT_MJS.as_bytes())?;
    let cfg_bytes = baue_cdp_konfig(base_url, profil, screenshots_dir, &result_pfad)?;
    schreibe_streng(&cfg_pfad, &cfg_bytes)?;

    fuehre_cdp_skript_aus(&node_bin, &skript_pfad, &chrome_bin, &cfg_pfad)?;

    let cdp_daten = fs::read(&result_pfad).map_err(Fehler::Io)?;
    let cdp: CdpAusgabe = serde_json::from_slice(&cdp_daten)?;
    Ok(auswerten(cdp, profil))
}

fn baue_cdp_konfig(
    base_url: &str,
    profil: &UiProfil,
    screenshots_dir: Option<&Path>,
    result_pfad: &Path,
) -> Result<Vec<u8>, Fehler> {
    let browser_cfg = profil.browser.as_ref();
    let viewports = browser_cfg
        .and_then(|b| b.viewports.as_ref())
        .cloned()
        .unwrap_or_else(|| {
            vec![super::ViewportSpec {
                name: "desktop".to_owned(),
                width: 1440,
                height: 900,
            }]
        });
    let routes = browser_cfg
        .and_then(|b| b.routes.as_ref())
        .cloned()
        .unwrap_or_else(|| {
            vec![super::RouteSpec {
                name: "start".to_owned(),
                path: "/".to_owned(),
                click_selector: None,
                wait_selector: None,
            }]
        });

    let cfg_json = json!({
        "baseUrl": base_url,
        "resultPath": result_pfad.display().to_string(),
        "alignmentTolerancePx": profil.design.alignment_tolerance_px,
        "minContrastPercent": profil.design.min_contrast_percent,
        "layoutMode": profil.design.layout_mode,
        "minWidthUsagePercent": profil.design.min_desktop_width_usage_percent,
        "maxProseCharsPerLine": profil.design.max_prose_chars_per_line,
        "screenshotsDir": screenshots_dir.map(|p| p.display().to_string()),
        "viewports": viewports,
        "routes": routes.iter().map(|r| json!({
            "name": r.name,
            "path": r.path,
            "clickSelector": r.click_selector,
            "waitSelector": r.wait_selector,
        })).collect::<Vec<_>>(),
    });
    serde_json::to_vec(&cfg_json).map_err(Into::into)
}

fn fuehre_cdp_skript_aus(
    node_bin: &Path,
    skript_pfad: &Path,
    chrome_bin: &Path,
    cfg_pfad: &Path,
) -> Result<(), Fehler> {
    let mut kind = Command::new(node_bin)
        .arg(skript_pfad)
        .arg(chrome_bin)
        .arg(cfg_pfad)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Fehler::Io)?;

    let stdout_pipe = kind.stdout.take();
    let stderr_pipe = kind.stderr.take();
    let (status, _stdout_bytes, stderr_bytes) = std::thread::scope(|scope| {
        let out_t = scope.spawn(move || lese_pipe_begrenzt(stdout_pipe, 64 * 1024));
        let err_t = scope.spawn(move || lese_pipe_begrenzt(stderr_pipe, 64 * 1024));

        let start = Instant::now();
        let status = loop {
            match kind.try_wait() {
                Ok(Some(s)) => break Ok(s),
                Ok(None) => {
                    if start.elapsed() >= AUDIT_FRIST {
                        let _ = kind.kill();
                        let _ = kind.wait();
                        break Err(Fehler::Bedienung(
                            "ui-check: Browser-Audit nach 60s wegen Zeitueberschreitung abgebrochen"
                                .to_owned(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => break Err(Fehler::Io(e)),
            }
        };
        let out_b = out_t.join().unwrap_or_default();
        let err_b = err_t.join().unwrap_or_default();
        (status, out_b, err_b)
    });

    let status = status?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        return Err(Fehler::Bedienung(format!(
            "ui-check: Browser-Audit fehlgeschlagen ({status}): {}",
            stderr.trim()
        )));
    }
    Ok(())
}

fn lese_pipe_begrenzt<R: std::io::Read>(pipe: Option<R>, max_bytes: usize) -> Vec<u8> {
    let Some(mut r) = pipe else {
        return Vec::new();
    };
    let mut gesamt = Vec::new();
    let mut buf = [0_u8; 4096];
    while let Ok(n) = r.read(&mut buf) {
        if n == 0 {
            break;
        }
        if gesamt.len() < max_bytes {
            let platz = max_bytes - gesamt.len();
            gesamt.extend_from_slice(&buf[..n.min(platz)]);
        }
    }
    gesamt
}

fn auswerten(cdp: CdpAusgabe, profil: &UiProfil) -> BrowserErgebnis {
    let mut befunde = Vec::new();
    let mut texte = Vec::new();
    let mut screenshots = Vec::new();
    let mut kontroll_stichproben: BTreeMap<String, Vec<(String, i64, String)>> = BTreeMap::new();
    let mut verbotene_schrift_gemeldet: BTreeSet<(String, String)> = BTreeSet::new();
    let seiten_geprueft = cdp.results.len();

    for seite in cdp.results {
        if let Some(shot) = seite.screenshot_path {
            screenshots.push(shot);
        }
        let ort_prefix = format!("{}:{}", seite.route, seite.viewport);

        for issue in seite.layout_issues {
            let schwere = match issue.severity.as_deref() {
                Some("warn") => Schwere::Warn,
                _ => Schwere::Error,
            };
            befunde.push(Befund {
                schwere,
                kategorie: Kategorie::Layout,
                regel: issue.rule,
                ort: format!("{ort_prefix} ({})", issue.selector),
                meldung: issue.message,
            });
        }
        for issue in seite.contrast_issues {
            befunde.push(Befund {
                schwere: Schwere::Warn,
                kategorie: Kategorie::Contrast,
                regel: issue.rule,
                ort: format!("{ort_prefix} ({})", issue.selector),
                meldung: issue.message,
            });
        }
        for fp in seite.style_fingerprints {
            if fp.kind.starts_with("button") || matches!(fp.kind.as_str(), "input" | "select") {
                kontroll_stichproben
                    .entry(fp.kind.clone())
                    .or_default()
                    .push((
                        format!("{ort_prefix} ({})", fp.selector),
                        fp.height_px,
                        fp.border_radius,
                    ));
            }
            let ff_klein = fp.font_family.to_ascii_lowercase();
            for banned in &profil.design.banned_fonts {
                let b_klein = banned.trim().to_ascii_lowercase();
                if !b_klein.is_empty()
                    && ff_klein.contains(&b_klein)
                    && verbotene_schrift_gemeldet.insert((ort_prefix.clone(), banned.clone()))
                {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Style,
                        regel: "banned_font".to_owned(),
                        ort: format!("{ort_prefix} ({})", fp.selector),
                        meldung: format!(
                            "Gerenderte Schrift enthaelt verbotenes `{banned}` (`{}`).",
                            fp.font_family
                        ),
                    });
                }
            }
        }
        for t in seite.visible_texts {
            texte.push(SichtbarerText {
                rolle: t.role,
                ort: format!("{ort_prefix} ({})", t.selector),
                text: t.text,
            });
        }
    }

    pruefe_seiten_konsistenz(
        kontroll_stichproben,
        i64::from(profil.design.control_height_tolerance_px),
        &mut befunde,
    );

    BrowserErgebnis {
        befunde,
        texte,
        screenshots,
        seiten_geprueft,
    }
}

fn pruefe_seiten_konsistenz(
    kontroll_stichproben: BTreeMap<String, Vec<(String, i64, String)>>,
    tol: i64,
    befunde: &mut Vec<Befund>,
) {
    // Seitenuebergreifende Look-&-Feel-Konsistenz (Median-Hoehe + Radius)
    for (kind, liste) in kontroll_stichproben {
        if liste.len() < 2 {
            continue;
        }
        let mut hoehen: Vec<i64> = liste.iter().map(|(_, h, _)| *h).collect();
        hoehen.sort_unstable();
        let median = hoehen[hoehen.len() / 2];

        let mut radien: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, _, r) in &liste {
            *radien.entry(r.as_str()).or_insert(0) += 1;
        }
        let haupt_radius = radien
            .iter()
            .max_by_key(|(_, n)| *n)
            .map_or("", |(r, _)| *r);

        for (ort, h, r) in &liste {
            let diff = (*h - median).abs();
            if diff > tol {
                befunde.push(Befund {
                    schwere: Schwere::Error,
                    kategorie: Kategorie::Consistency,
                    regel: "cross_page_height_drift".to_owned(),
                    ort: ort.clone(),
                    meldung: format!(
                        "`<{kind}>`-Hoehe {h}px weicht vom seitenuebergreifenden Median {median}px ab (Abweichung {diff}px > Toleranz {tol}px)."
                    ),
                });
            }
            if !haupt_radius.is_empty() && r != haupt_radius {
                befunde.push(Befund {
                    schwere: Schwere::Warn,
                    kategorie: Kategorie::Consistency,
                    regel: "cross_page_radius_drift".to_owned(),
                    ort: ort.clone(),
                    meldung: format!(
                        "`<{kind}>`-Radius `{r}` weicht vom vorherrschenden `{haupt_radius}` ab."
                    ),
                });
            }
        }
    }
}

fn schreibe_streng(pfad: &Path, daten: &[u8]) -> Result<(), Fehler> {
    use std::io::Write as _;
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(pfad)
        .map_err(Fehler::Io)?;
    f.write_all(daten).map_err(Fehler::Io)
}

fn finde_node() -> Option<PathBuf> {
    if Path::new("/usr/bin/node").is_file() {
        return Some(PathBuf::from("/usr/bin/node"));
    }
    suche_im_path("node")
}

fn finde_chrome() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os("KALNOR_CHROME_BIN") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let cache = PathBuf::from(home).join(".cache/ms-playwright");
        if let Ok(eintraege) = fs::read_dir(&cache) {
            let mut kandidaten: Vec<PathBuf> = eintraege
                .flatten()
                .map(|e| {
                    e.path()
                        .join("chrome-headless-shell-linux64/chrome-headless-shell")
                })
                .filter(|p| p.is_file())
                .collect();
            kandidaten.sort();
            if let Some(neueste) = kandidaten.pop() {
                return Some(neueste);
            }
        }
    }
    for bin in [
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ] {
        let p = PathBuf::from(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    suche_im_path("google-chrome-stable").or_else(|| suche_im_path("chromium"))
}

fn suche_im_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::pruefe_loopback_url;

    #[test]
    fn akzeptiert_nur_loopback_http_ohne_userinfo() {
        assert!(pruefe_loopback_url("http://127.0.0.1:8741").is_ok());
        assert!(pruefe_loopback_url("http://localhost:3000/app").is_ok());
        assert!(pruefe_loopback_url("http://[::1]:8080").is_ok());

        assert!(pruefe_loopback_url("https://127.0.0.1:8741").is_err());
        assert!(pruefe_loopback_url("http://example.com").is_err());
        assert!(pruefe_loopback_url("http://user@127.0.0.1:8741").is_err());
        assert!(pruefe_loopback_url("file:///etc/passwd").is_err());
    }
}
