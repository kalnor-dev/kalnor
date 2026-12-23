//! Hardware des Rechners: GPU (nvidia-smi), RAM (`/proc/meminfo`), Threads.

use serde::Serialize;

use crate::einstellungen::sonde::{self, Sondenart};

/// Gemessene Hardware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hardware {
    /// Name der ausgewaehlten GPU, falls erkannt.
    pub gpu_name: Option<String>,
    /// Gesamtes VRAM der GPU in MiB.
    #[serde(rename = "vram_total_mib")]
    pub vram_gesamt_mib: Option<u64>,
    /// Belegtes VRAM der GPU in MiB.
    #[serde(rename = "vram_used_mib")]
    pub vram_belegt_mib: Option<u64>,
    /// Freies VRAM der GPU in MiB.
    #[serde(rename = "vram_free_mib")]
    pub vram_frei_mib: Option<u64>,
    /// Gesamter Arbeitsspeicher in MiB.
    #[serde(rename = "ram_total_mib")]
    pub ram_gesamt_mib: u64,
    /// Verfuegbarer Arbeitsspeicher in MiB.
    #[serde(rename = "ram_available_mib")]
    pub ram_verfuegbar_mib: u64,
    /// Anzahl logischer CPU-Threads.
    pub threads: u32,
}

impl Hardware {
    /// Kurze Kennung fuer die Mess-Datei.
    #[must_use]
    pub fn kennung(&self) -> String {
        format!(
            "{}, {} MiB VRAM, {} MiB RAM, {} Threads",
            self.gpu_name.as_deref().unwrap_or("ohne GPU"),
            self.vram_gesamt_mib.unwrap_or(0),
            self.ram_gesamt_mib,
            self.threads
        )
    }
}

/// Eine GPU aus `nvidia-smi --query-gpu=index,name,memory.total,memory.used,memory.free,
/// driver_version --format=csv,noheader,nounits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaGpu {
    /// GPU-Index laut `nvidia-smi`.
    pub index: u32,
    /// Modellname der Grafikkarte.
    pub name: String,
    /// Gesamtes VRAM in MiB.
    pub gesamt_mib: u64,
    /// Belegtes VRAM in MiB.
    pub belegt_mib: u64,
    /// Freies VRAM in MiB.
    pub frei_mib: u64,
    /// Treiberversion, falls in der Ausgabe enthalten.
    pub treiber: Option<String>,
}

/// Liest eine Zeile der Abfrage. Gelesen wird von hinten: ein Treiber (keine ganze Zahl),
/// dann drei Zahlen (gesamt, belegt, frei); davor steht der Name, ein fuehrender Index ist
/// optional. Ein Komma im Namen bleibt dadurch Teil des Namens. `zeile_nr` ist der Index, wenn
/// die Zeile keinen nennt (aeltere oder gefaelschte Ausgabe ohne Indexspalte).
#[must_use]
pub fn nvidia_zeile_parsen(zeile: &str, zeile_nr: u32) -> Option<NvidiaGpu> {
    let mut teile: Vec<&str> = zeile.trim().split(',').map(str::trim).collect();
    let treiber = match teile.last() {
        Some(letzte) if !letzte.is_empty() && letzte.parse::<u64>().is_err() => {
            teile.pop().map(str::to_owned)
        }
        _ => None,
    };
    let frei = teile.pop()?.parse().ok()?;
    let belegt = teile.pop()?.parse().ok()?;
    let gesamt = teile.pop()?.parse().ok()?;
    let (index, name) = match teile.split_first() {
        Some((erste, rest)) if !rest.is_empty() && erste.parse::<u32>().is_ok() => {
            (erste.parse().ok()?, rest.join(", "))
        }
        _ => (zeile_nr, teile.join(", ")),
    };
    // Ein leerer oder rein numerischer Name ist keine GPU-Zeile (verrutschte Spalten).
    if name.is_empty() || name.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(NvidiaGpu {
        index,
        name,
        gesamt_mib: gesamt,
        belegt_mib: belegt,
        frei_mib: frei,
        treiber: treiber.filter(|t| !t.is_empty()),
    })
}

/// Alle GPUs der Ausgabe; unlesbare Zeilen werden uebersprungen.
#[must_use]
pub fn nvidia_parsen(text: &str) -> Vec<NvidiaGpu> {
    text.lines()
        .filter(|z| !z.trim().is_empty())
        .enumerate()
        .filter_map(|(i, zeile)| nvidia_zeile_parsen(zeile, u32::try_from(i).ok()?))
        .collect()
}

/// Ergebnis der GPU-Abfrage ueber den Sondenlaeufer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuAbfrage {
    /// Die Abfrage lieferte mindestens eine GPU.
    Gpus(Vec<NvidiaGpu>),
    /// Frist abgelaufen.
    Frist,
    /// Programm fehlt, Huelle nicht startbar, Ausgabe ungueltig oder ohne GPU.
    Fehlt,
}

/// Fragt alle (oder die eine) NVIDIA-GPU ab.
#[must_use]
pub fn nvidia_abfragen(gpu: Option<u8>) -> GpuAbfrage {
    match sonde::ausfuehren(
        Sondenart::NvidiaQuery { gpu },
        &sonde::nvidia_programm(),
        None,
        None,
    ) {
        Ok(ausgabe) => {
            let gpus = nvidia_parsen(&ausgabe.stdout);
            if gpus.is_empty() {
                GpuAbfrage::Fehlt
            } else {
                GpuAbfrage::Gpus(gpus)
            }
        }
        Err(sonde::SondeFehler::Frist) => GpuAbfrage::Frist,
        Err(_) => GpuAbfrage::Fehlt,
    }
}

/// VRAM-Belegung der GPU `index` (belegt, gesamt) in MiB, falls nvidia-smi antwortet.
#[must_use]
pub fn vram_belegung(index: u32) -> Option<(u64, u64)> {
    gpu_lesen(index).map(|g| (g.belegt_mib, g.gesamt_mib))
}

fn gpu_lesen(index: u32) -> Option<NvidiaGpu> {
    // Ein Index ausserhalb 0 bis 15 gibt es nicht (kein Aufruf, wie ein fehlender Treiber).
    let gpu = u8::try_from(index).ok()?;
    match nvidia_abfragen(Some(gpu)) {
        GpuAbfrage::Gpus(liste) => liste.into_iter().next(),
        _ => None,
    }
}

/// `MemTotal` und `MemAvailable` aus `/proc/meminfo` in MiB.
#[must_use]
pub fn meminfo_parsen(text: &str) -> (u64, u64) {
    let wert = |schluessel: &str| {
        text.lines()
            .find_map(|zeile| zeile.strip_prefix(schluessel))
            .and_then(|rest| rest.trim().strip_suffix("kB"))
            .and_then(|zahl| zahl.trim().parse::<u64>().ok())
            .map_or(0, |kb| kb / 1024)
    };
    (wert("MemTotal:"), wert("MemAvailable:"))
}

/// Erkennt die Hardware (GPU 0 oder die genannte).
#[must_use]
pub fn erkennen(gpu: u32) -> Hardware {
    let (ram_gesamt_mib, ram_verfuegbar_mib) =
        meminfo_parsen(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default());
    let gpu_daten = gpu_lesen(gpu);
    Hardware {
        gpu_name: gpu_daten.as_ref().map(|g| g.name.clone()),
        vram_gesamt_mib: gpu_daten.as_ref().map(|g| g.gesamt_mib),
        vram_belegt_mib: gpu_daten.as_ref().map(|g| g.belegt_mib),
        vram_frei_mib: gpu_daten.as_ref().map(|g| g.frei_mib),
        ram_gesamt_mib,
        ram_verfuegbar_mib,
        threads: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_und_meminfo_werden_geparst() {
        let gpu = |index, name: &str, g, b, f, t: Option<&str>| NvidiaGpu {
            index,
            name: name.to_owned(),
            gesamt_mib: g,
            belegt_mib: b,
            frei_mib: f,
            treiber: t.map(str::to_owned),
        };
        // Neue Form mit Index und Treiber.
        assert_eq!(
            nvidia_zeile_parsen(
                "0, NVIDIA GeForce RTX 4070, 12282, 1971, 9954, 620.70.06\n",
                7
            ),
            Some(gpu(
                0,
                "NVIDIA GeForce RTX 4070",
                12282,
                1971,
                9954,
                Some("620.70.06")
            ))
        );
        // Ohne Treiberfeld.
        assert_eq!(
            nvidia_zeile_parsen("1, RTX, 8000, 100, 7900", 0),
            Some(gpu(1, "RTX", 8000, 100, 7900, None))
        );
        // Komma im Namen.
        assert_eq!(
            nvidia_zeile_parsen("2, NVIDIA A, B 40GB, 40000, 1, 39999, 555.1", 0),
            Some(gpu(2, "NVIDIA A, B 40GB", 40000, 1, 39999, Some("555.1")))
        );
        // Alte Form ohne Index und Treiber: der Index ist die Zeilennummer.
        assert_eq!(
            nvidia_zeile_parsen("NVIDIA GeForce RTX 4070, 12282, 2405, 9500\n", 3),
            Some(gpu(3, "NVIDIA GeForce RTX 4070", 12282, 2405, 9500, None))
        );
        assert_eq!(nvidia_zeile_parsen("kaputt", 0), None);
        assert_eq!(nvidia_zeile_parsen("a, b, c, d", 0), None);
        assert_eq!(nvidia_zeile_parsen("", 0), None);
        assert_eq!(nvidia_zeile_parsen("0, 1, 2, 3", 0), None);
        // Mehrere Zeilen, eine kaputt.
        let liste = nvidia_parsen("0, A, 10, 1, 9, 1.0\nmuell\n\n1, B, 20, 2, 18, 1.0\n");
        assert_eq!(liste.len(), 2);
        assert_eq!((liste[0].index, liste[1].index), (0, 1));
        let (gesamt, frei) = meminfo_parsen(
            "MemTotal:       130000000 kB\nMemFree: 1 kB\nMemAvailable:   100000000 kB\n",
        );
        assert_eq!((gesamt, frei), (126953, 97656));
        assert_eq!(meminfo_parsen("Unsinn"), (0, 0));
    }
}
