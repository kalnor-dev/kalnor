//! Hardware-Lagebild des Einstellungs-Assistenten (P4): alle GPUs mit Treiber und Fremdbelegung,
//! RAM, CPU, freier Platz je Modellablage und das VRAM-Budget fuer Modelle.
//!
//! Nur lesend. Quellen und Stufen nach Entwurf 3.4:
//! - Stufe 0: `/sys/class/drm/card*/device/vendor` (Hersteller), `/proc/cpuinfo`,
//!   `/proc/meminfo`, `statvfs` je Ablage.
//! - Stufe 2: `nvidia-smi` ueber den Sondenlaeufer (`NvidiaQuery`, Profil `isolated`).
//!
//! Das JSON enthaelt nie Pfade; Ablagen erscheinen als Kennung. Pfade stehen nur in der
//! Textausgabe der CLI ([`HardwareBild::text`]).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use super::fremd;
use super::passung;
use crate::llama::hardware::{self as llama_hw, GpuAbfrage, Hardware};

/// Debug-Haken fuer Tests: Wurzelordner statt `/sys/class/drm` (nur Debug-Build).
pub const DRM_WURZEL_ENV: &str = "KALNOR_DRM_ROOT";
/// Debug-Haken fuer Tests: Datei statt `/proc/meminfo` (nur Debug-Build).
pub const MEMINFO_ENV: &str = "KALNOR_MEMINFO";
/// Lebensdauer des Zwischenspeichers der Web-Route.
const TTL: Duration = Duration::from_secs(10);

/// Zustand der GPU-Erkennung insgesamt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuStatus {
    /// Mindestens eine NVIDIA-GPU wurde gelesen.
    Ok,
    /// Keine GPU erkannt.
    None,
    /// Das Kernel meldet NVIDIA, `nvidia-smi` fehlt oder laeuft nicht.
    ToolMissing,
    /// Nur AMD oder Intel erkannt: Kalnor liest deren VRAM nicht.
    Unsupported,
    /// `nvidia-smi` antwortet nicht innerhalb der Frist.
    Timeout,
}

/// Eine GPU. Nur NVIDIA hat Index (der von `nvidia-smi` und `gpu` in `local-servers.json`),
/// VRAM und Treiber.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gpu {
    /// GPU-Index aus `nvidia-smi` (nur NVIDIA).
    pub index: Option<u32>,
    /// `nvidia`, `amd`, `intel` oder `other`.
    pub vendor: &'static str,
    /// Anzeigename der GPU, falls bekannt.
    pub name: Option<String>,
    /// Gesamtes VRAM in MiB (nur NVIDIA).
    pub vram_total_mib: Option<u64>,
    /// Belegtes VRAM in MiB (nur NVIDIA).
    pub vram_used_mib: Option<u64>,
    /// Freies VRAM in MiB (nur NVIDIA).
    pub vram_free_mib: Option<u64>,
    /// Treiberversion (nur NVIDIA).
    pub driver: Option<String>,
    /// Laeuft auf dieser GPU ein von Kalnor verwalteter llama.cpp-Server?
    pub managed_server_running: bool,
}

/// Arbeitsspeicher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ram {
    /// Gesamter Arbeitsspeicher in MiB.
    pub total_mib: u64,
    /// Verfuegbarer Arbeitsspeicher in MiB.
    pub available_mib: u64,
}

/// Prozessor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cpu {
    /// Modellname des Prozessors, falls lesbar.
    pub name: Option<String>,
    /// Anzahl physischer Kerne.
    pub cores: u32,
    /// Anzahl logischer Threads.
    pub threads: u32,
}

/// Freier Platz einer Modellablage. `store` ist eine Kennung, kein Pfad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ablage {
    /// Stabile Kennung der Modellablage.
    pub store: &'static str,
    /// Freier Speicherplatz in Bytes.
    pub free_bytes: u64,
    /// Lokaler Pfad (nur fuer CLI-Textausgabe, nicht im JSON).
    #[serde(skip)]
    pub pfad: PathBuf,
}

/// VRAM-Budget fuer Modelle der gewaehlten GPU (B1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Budget {
    /// Index der betrachteten GPU.
    pub gpu: u32,
    /// Fuer Modelle verfuegbares VRAM nach Abzug des Puffers in MiB.
    pub vram_for_models_mib: u64,
    /// Abgezogener Sicherheits- und Rechenpuffer in MiB.
    pub buffer_mib: u64,
    /// Immer `free`: das aktuell freie VRAM, nicht das gesamte.
    pub basis: &'static str,
    /// Fremdbelegung im Klartext und Warnungen.
    pub notes: Vec<String>,
}

/// Das Hardware-Lagebild (`GET /api/settings/hardware`, `kalnor settings hardware --json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HardwareBild {
    /// Gesamtzustand der GPU-Erkennung.
    pub gpu_status: GpuStatus,
    /// Liste aller erkannten Grafikkarten.
    pub gpus: Vec<Gpu>,
    /// Arbeitsspeicher-Eckdaten.
    pub ram: Ram,
    /// Prozessor-Eckdaten.
    pub cpu: Cpu,
    /// Freier Speicherplatz je bekannter Modellablage.
    pub storage: Vec<Ablage>,
    /// Abgeleitetes VRAM-Budget fuer die primaere GPU.
    pub budget: Option<Budget>,
}

// ---------------------------------------------------------------------------
// Parser (Text als Eingabe)

/// Hersteller aus dem Inhalt von `device/vendor` (`0x10de`, `0x1002`, `0x8086`).
#[must_use]
pub fn hersteller(vendor_datei: &str) -> &'static str {
    match vendor_datei.trim().to_ascii_lowercase().as_str() {
        "0x10de" => "nvidia",
        "0x1002" | "0x1022" => "amd",
        "0x8086" => "intel",
        _ => "other",
    }
}

/// Hersteller der Grafikkarten unter `wurzel` (`card0`, `card1`, ...), ohne Anschluesse
/// (`card0-DP-1`), sortiert nach Kartennummer. Unlesbare Karten fehlen.
#[must_use]
pub fn drm_hersteller(wurzel: &Path) -> Vec<&'static str> {
    let Ok(eintraege) = std::fs::read_dir(wurzel) else {
        return Vec::new();
    };
    let mut karten: Vec<(u32, &'static str)> = eintraege
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let nr: u32 = name.strip_prefix("card")?.parse().ok()?;
            let text = std::fs::read_to_string(e.path().join("device/vendor")).ok()?;
            Some((nr, hersteller(&text)))
        })
        .collect();
    karten.sort_unstable();
    karten.into_iter().map(|(_, v)| v).collect()
}

/// Name, Kerne und Threads aus `/proc/cpuinfo`. Kerne zaehlen eindeutige Paare aus
/// `physical id` und `core id`; fehlen sie (etwa ARM), gilt die Threadzahl.
#[must_use]
pub fn cpuinfo_parsen(text: &str, ersatz_threads: u32) -> Cpu {
    let mut name = None;
    let mut threads = 0u32;
    let mut kerne = std::collections::BTreeSet::new();
    let (mut physisch, mut kern): (Option<String>, Option<String>) = (None, None);
    let mut abschluss = |physisch: &mut Option<String>, kern: &mut Option<String>| {
        if let (Some(p), Some(k)) = (physisch.take(), kern.take()) {
            kerne.insert((p, k));
        }
    };
    for zeile in text.lines() {
        if zeile.trim().is_empty() {
            abschluss(&mut physisch, &mut kern);
            continue;
        }
        let Some((schluessel, wert)) = zeile.split_once(':') else {
            continue;
        };
        let wert = wert.trim();
        match schluessel.trim() {
            "processor" => threads += 1,
            "model name" if name.is_none() && !wert.is_empty() => {
                name = Some(fremd::bereinigen(wert));
            }
            "physical id" => physisch = Some(wert.to_owned()),
            "core id" => kern = Some(wert.to_owned()),
            _ => {}
        }
    }
    abschluss(&mut physisch, &mut kern);
    let threads = if threads == 0 {
        ersatz_threads
    } else {
        threads
    };
    let cores = u32::try_from(kerne.len())
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(threads);
    Cpu {
        name,
        cores,
        threads,
    }
}

// ---------------------------------------------------------------------------
// Quellen

fn drm_wurzel() -> PathBuf {
    if cfg!(debug_assertions)
        && let Some(w) = std::env::var_os(DRM_WURZEL_ENV).filter(|w| !w.is_empty())
    {
        return PathBuf::from(w);
    }
    PathBuf::from("/sys/class/drm")
}

fn meminfo_pfad() -> PathBuf {
    if cfg!(debug_assertions)
        && let Some(p) = std::env::var_os(MEMINFO_ENV).filter(|p| !p.is_empty())
    {
        return PathBuf::from(p);
    }
    PathBuf::from("/proc/meminfo")
}

fn frei_bytes(pfad: &Path) -> Option<u64> {
    let s = rustix::fs::statvfs(pfad).ok()?;
    s.f_bavail.checked_mul(s.f_frsize)
}

fn ablagen() -> Vec<Ablage> {
    let mut liste = Vec::new();
    let mut ablage = |store: &'static str, pfad: PathBuf| {
        if let Some(free_bytes) = frei_bytes(&pfad) {
            liste.push(Ablage {
                store,
                free_bytes,
                pfad,
            });
        }
    };
    if let Some(wurzel) = crate::llama::ollama::modelle_wurzel() {
        ablage("ollama", wurzel);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let lmstudio = PathBuf::from(home).join(".lmstudio").join("models");
        if lmstudio.is_dir() {
            ablage("lmstudio", lmstudio);
        }
    }
    liste
}

/// Laeuft auf der NVIDIA-GPU `index` ein verwalteter Server von Kalnor?
fn verwalteter_server_laeuft(index: u32) -> bool {
    use crate::llama::lauf::{self, Art};
    let Ok(Some(liste)) = crate::lokal::gespeichert() else {
        return false;
    };
    liste
        .iter()
        .filter(|s| s.managed.as_ref().is_some_and(|m| m.gpu == index))
        .any(|s| matches!(lauf::status(s), Ok(z) if matches!(z.state, Art::Bereit | Art::Startet)))
}

/// Liest die Hardware. `gpu` ist die NVIDIA-GPU, fuer die das Budget gilt.
#[must_use]
pub fn erkennen(gpu: u32) -> HardwareBild {
    let drm = drm_hersteller(&drm_wurzel());
    let nvidia = llama_hw::nvidia_abfragen(None);
    let (gpu_status, mut gpus) = match nvidia {
        GpuAbfrage::Gpus(liste) => (
            GpuStatus::Ok,
            liste
                .into_iter()
                .map(|g| Gpu {
                    index: Some(g.index),
                    vendor: "nvidia",
                    name: Some(fremd::bereinigen(&g.name)),
                    vram_total_mib: Some(g.gesamt_mib),
                    vram_used_mib: Some(g.belegt_mib),
                    vram_free_mib: Some(g.frei_mib),
                    driver: g.treiber.as_deref().map(fremd::bereinigen),
                    managed_server_running: verwalteter_server_laeuft(g.index),
                })
                .collect::<Vec<_>>(),
        ),
        GpuAbfrage::Frist => (GpuStatus::Timeout, Vec::new()),
        GpuAbfrage::Fehlt if drm.contains(&"nvidia") => (GpuStatus::ToolMissing, Vec::new()),
        GpuAbfrage::Fehlt if drm.iter().any(|v| matches!(*v, "amd" | "intel")) => {
            (GpuStatus::Unsupported, Vec::new())
        }
        GpuAbfrage::Fehlt => (GpuStatus::None, Vec::new()),
    };
    // Andere Hersteller: nur Hersteller, ohne Index und VRAM (Kalnor liest sie nicht).
    for v in drm.iter().filter(|v| **v != "nvidia") {
        gpus.push(Gpu {
            index: None,
            vendor: v,
            name: None,
            vram_total_mib: None,
            vram_used_mib: None,
            vram_free_mib: None,
            driver: None,
            managed_server_running: false,
        });
    }
    let (ram_gesamt_mib, ram_verfuegbar_mib) =
        llama_hw::meminfo_parsen(&std::fs::read_to_string(meminfo_pfad()).unwrap_or_default());
    let ersatz = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let cpu = cpuinfo_parsen(
        &std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default(),
        ersatz,
    );
    let mut bild = HardwareBild {
        gpu_status,
        gpus,
        ram: Ram {
            total_mib: ram_gesamt_mib,
            available_mib: ram_verfuegbar_mib,
        },
        cpu,
        storage: ablagen(),
        budget: None,
    };
    bild.budget = bild.budget_fuer(gpu);
    bild
}

static ZWISCHENSPEICHER: Mutex<Option<(Instant, u32, HardwareBild)>> = Mutex::new(None);

/// Wie [`erkennen`], mit kurzem Zwischenspeicher fuer die Web-Route (`refresh` umgeht ihn).
#[must_use]
pub fn erkennen_gespeichert(gpu: u32, refresh: bool) -> HardwareBild {
    if !refresh
        && let Ok(speicher) = ZWISCHENSPEICHER.lock()
        && let Some((zeit, g, bild)) = speicher.as_ref()
        && *g == gpu
        && zeit.elapsed() < TTL
    {
        return bild.clone();
    }
    let bild = erkennen(gpu);
    if let Ok(mut speicher) = ZWISCHENSPEICHER.lock() {
        *speicher = Some((Instant::now(), gpu, bild.clone()));
    }
    bild
}

impl HardwareBild {
    fn nvidia(&self, index: u32) -> Option<&Gpu> {
        self.gpus
            .iter()
            .find(|g| g.vendor == "nvidia" && g.index == Some(index))
    }

    /// Das Hardware-Modell des Rechenkerns fuer die NVIDIA-GPU `gpu` (ohne GPU: ohne VRAM).
    #[must_use]
    pub fn fuer_rechnung(&self, gpu: u32) -> Hardware {
        let g = self.nvidia(gpu);
        Hardware {
            gpu_name: g.and_then(|g| g.name.clone()),
            vram_gesamt_mib: g.and_then(|g| g.vram_total_mib),
            vram_belegt_mib: g.and_then(|g| g.vram_used_mib),
            vram_frei_mib: g.and_then(|g| g.vram_free_mib),
            ram_gesamt_mib: self.ram.total_mib,
            ram_verfuegbar_mib: self.ram.available_mib,
            threads: self.cpu.threads,
        }
    }

    /// Budget fuer die NVIDIA-GPU `gpu` (B1); `None`, wenn es sie nicht gibt.
    #[must_use]
    pub fn budget_fuer(&self, gpu: u32) -> Option<Budget> {
        let g = self.nvidia(gpu)?;
        let hw = self.fuer_rechnung(gpu);
        let mut notes: Vec<String> = passung::fremdbelegung_text(&hw).into_iter().collect();
        if g.managed_server_running {
            notes.push(
                "Auf dieser GPU läuft ein von Kalnor verwalteter Server: sein Anteil zählt hier als Fremdbelegung, der Wert ist zu vorsichtig."
                    .to_owned(),
            );
        }
        Some(Budget {
            gpu,
            vram_for_models_mib: passung::budget_mib(&hw)?,
            buffer_mib: passung::PUFFER_MIB,
            basis: "free",
            notes,
        })
    }

    /// JSON ohne Pfade.
    #[must_use]
    pub fn json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Textausgabe fuer die CLI (nennt die Ablagen mit Pfad; das JSON nie).
    #[must_use]
    pub fn text(&self) -> String {
        use crate::terminal::terminal_sicher_zeile as sicher;
        let gib = |mib: u64| passung::gib_text(mib as f64);
        let mut t = String::new();
        match self.gpu_status {
            GpuStatus::Ok => {}
            GpuStatus::None => t.push_str("GPU: keine erkannt.\n"),
            GpuStatus::ToolMissing => t.push_str(
                "GPU: NVIDIA erkannt, aber nvidia-smi fehlt oder läuft nicht (Treiber installieren).\n",
            ),
            GpuStatus::Unsupported => t.push_str(
                "GPU: nur AMD oder Intel erkannt; deren VRAM liest Kalnor nicht, Modelle laufen auf der CPU.\n",
            ),
            GpuStatus::Timeout => t.push_str("GPU: nvidia-smi antwortet nicht rechtzeitig.\n"),
        }
        for g in &self.gpus {
            let ort = g
                .index
                .map_or_else(|| "GPU".to_owned(), |i| format!("GPU {i}"));
            let name = sicher(g.name.as_deref().unwrap_or("Name unbekannt"));
            let name = if g.name.is_none() {
                format!("{} ({name})", g.vendor)
            } else {
                name.into_owned()
            };
            match (g.vram_total_mib, g.vram_used_mib, g.vram_free_mib) {
                (Some(gesamt), Some(belegt), Some(frei)) => {
                    t.push_str(&format!(
                        "{ort}: {name} ({}), {} GiB VRAM, belegt {} GiB, frei {} GiB",
                        g.vendor,
                        gib(gesamt),
                        gib(belegt),
                        gib(frei)
                    ));
                    if let Some(d) = &g.driver {
                        t.push_str(&format!(", Treiber {}", sicher(d)));
                    }
                    if g.managed_server_running {
                        t.push_str(", verwalteter Server läuft");
                    }
                    t.push('\n');
                }
                _ => t.push_str(&format!("{ort}: {name}, VRAM nicht lesbar\n")),
            }
        }
        t.push_str(&format!(
            "RAM: {} GiB gesamt, {} GiB verfügbar\n",
            gib(self.ram.total_mib),
            gib(self.ram.available_mib)
        ));
        t.push_str(&format!(
            "CPU: {} ({} Kerne, {} Threads)\n",
            sicher(self.cpu.name.as_deref().unwrap_or("Name unbekannt")),
            self.cpu.cores,
            self.cpu.threads
        ));
        for a in &self.storage {
            t.push_str(&format!(
                "Platz {}: {} GiB frei ({})\n",
                a.store,
                gib(a.free_bytes / (1024 * 1024)),
                sicher(&a.pfad.to_string_lossy())
            ));
        }
        if let Some(b) = &self.budget {
            t.push_str(&format!(
                "Budget für Modelle (GPU {}): freies VRAM minus {} MiB Puffer\n",
                b.gpu, b.buffer_mib
            ));
            for n in &b.notes {
                t.push_str(&format!("  {n}\n"));
            }
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hersteller_aus_der_vendor_datei() {
        assert_eq!(hersteller("0x10de\n"), "nvidia");
        assert_eq!(hersteller("0x10DE"), "nvidia");
        assert_eq!(hersteller("0x1002\n"), "amd");
        assert_eq!(hersteller("0x8086\n"), "intel");
        assert_eq!(hersteller("0x1234"), "other");
        assert_eq!(hersteller(""), "other");
    }

    #[test]
    fn drm_wurzel_nur_karten_sortiert_ohne_anschluesse() {
        let t = tempfile::tempdir().unwrap();
        for (karte, vendor) in [
            ("card1", Some("0x1002\n")),
            ("card0", Some("0x10de\n")),
            ("card10", Some("0x8086\n")),
            ("card2", None),
            ("card0-DP-1", Some("0x10de\n")),
            ("renderD128", Some("0x10de\n")),
        ] {
            let dir = t.path().join(karte).join("device");
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(v) = vendor {
                std::fs::write(dir.join("vendor"), v).unwrap();
            }
        }
        assert_eq!(
            drm_hersteller(t.path()),
            ["nvidia", "amd", "intel"],
            "card2 ohne vendor und Anschluesse fehlen"
        );
        assert!(drm_hersteller(&t.path().join("fehlt")).is_empty());
    }

    #[test]
    fn cpuinfo_kerne_ueber_physical_und_core_id() {
        let text = "processor\t: 0\nmodel name\t: AMD Ryzen 9 7950X3D 16-Core Processor\nphysical id\t: 0\ncore id\t\t: 0\n\n\
                    processor\t: 1\nmodel name\t: AMD Ryzen 9 7950X3D 16-Core Processor\nphysical id\t: 0\ncore id\t\t: 0\n\n\
                    processor\t: 2\nmodel name\t: AMD Ryzen 9 7950X3D 16-Core Processor\nphysical id\t: 0\ncore id\t\t: 1\n\n\
                    processor\t: 3\nmodel name\t: AMD Ryzen 9 7950X3D 16-Core Processor\nphysical id\t: 1\ncore id\t\t: 0\n";
        let c = cpuinfo_parsen(text, 99);
        assert_eq!(
            c.name.as_deref(),
            Some("AMD Ryzen 9 7950X3D 16-Core Processor")
        );
        assert_eq!((c.cores, c.threads), (3, 4));
    }

    #[test]
    fn cpuinfo_ohne_model_name_und_kennungen() {
        let c = cpuinfo_parsen("processor : 0\nprocessor : 1\nprocessor : 2\n", 99);
        assert_eq!(c.name, None);
        assert_eq!((c.cores, c.threads), (3, 3));
        let leer = cpuinfo_parsen("", 8);
        assert_eq!((leer.cores, leer.threads), (8, 8));
        // Feindlicher Name: Steuer- und Bidi-Zeichen weg, gekuerzt.
        let boese = format!(
            "model name : A\u{1b}]52;c;x\u{7}B\u{202e}{}\n",
            "x".repeat(500)
        );
        let c = cpuinfo_parsen(&boese, 1);
        let name = c.name.unwrap();
        assert!(name.chars().count() <= fremd::TEXT_MAX);
        assert!(!name.chars().any(|ch| ch.is_control() || ch == '\u{202e}'));
    }

    fn bild(gpu_frei: Option<u64>, managed: bool) -> HardwareBild {
        let gpus = gpu_frei
            .map(|f| Gpu {
                index: Some(0),
                vendor: "nvidia",
                name: Some("NVIDIA GeForce RTX 4070".to_owned()),
                vram_total_mib: Some(12282),
                vram_used_mib: Some(12282 - f),
                vram_free_mib: Some(f),
                driver: Some("620.70.06".to_owned()),
                managed_server_running: managed,
            })
            .into_iter()
            .collect();
        let mut b = HardwareBild {
            gpu_status: if gpu_frei.is_some() {
                GpuStatus::Ok
            } else {
                GpuStatus::None
            },
            gpus,
            ram: Ram {
                total_mib: 127_939,
                available_mib: 99_164,
            },
            cpu: Cpu {
                name: Some("CPU".to_owned()),
                cores: 16,
                threads: 32,
            },
            storage: vec![Ablage {
                store: "ollama",
                free_bytes: 1_800_000_000_000,
                pfad: PathBuf::from("/geheim/ollama"),
            }],
            budget: None,
        };
        b.budget = b.budget_fuer(0);
        b
    }

    #[test]
    fn budget_ist_frei_minus_puffer_mit_klartext() {
        let b = bild(Some(9954), false);
        let budget = b.budget.as_ref().unwrap();
        assert_eq!(budget.vram_for_models_mib, 9954 - 1536);
        assert_eq!((budget.buffer_mib, budget.basis), (1536, "free"));
        assert!(budget.notes[0].starts_with("Andere Programme belegen gerade"));
        assert_eq!(budget.notes.len(), 1);
        let laeuft = bild(Some(9954), true);
        assert_eq!(laeuft.budget.unwrap().notes.len(), 2);
        // Keine GPU, kein Budget; die zweite GPU gibt es nicht.
        assert!(bild(None, false).budget.is_none());
        assert!(b.budget_fuer(1).is_none());
        let hw = b.fuer_rechnung(0);
        assert_eq!(hw.vram_frei_mib, Some(9954));
        assert_eq!(hw.threads, 32);
        assert_eq!(b.fuer_rechnung(3).vram_frei_mib, None);
    }

    #[test]
    fn json_hat_keine_pfade_und_text_nennt_den_pfad() {
        let b = bild(Some(9954), false);
        let j = b.json();
        assert!(!j.to_string().contains("geheim"), "{j}");
        assert_eq!(j["gpu_status"], "ok");
        assert_eq!(j["gpus"][0]["driver"], "620.70.06");
        assert_eq!(j["storage"][0]["store"], "ollama");
        assert_eq!(j["budget"]["vram_for_models_mib"], 9954 - 1536);
        assert!(b.text().contains("/geheim/ollama"));
        assert!(b.text().contains("Treiber 620.70.06"));
        assert_eq!(bild(None, false).json()["budget"], Value::Null);
    }
}
