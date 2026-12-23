//! Empfehlung fuer `gpu_layers`, `cpu_moe` und `ctx` aus Hardware und GGUF-Kopf.
//!
//! Duenner Aufsatz auf dem Rechenkern (`einstellungen::passung`): waehlt den Kontext (ein
//! genannter Zielkontext oder der groesste Kandidat, der ganz in den VRAM passt) und uebersetzt
//! die Rechnung in einen [`Vorschlag`]. Reine Rechnung ohne Seiteneffekte; sie schreibt
//! nichts. Die Zahlen sind Schaetzungen und gehoeren mit `local bench` gegengeprueft.

use serde::Serialize;

use super::gguf::GgufInfo;
use super::hardware::Hardware;
use crate::einstellungen::passung::{self, Eingabe, KvTyp, Passung};

/// Kontext-Kandidaten, absteigend.
const KONTEXTE: [u32; 5] = [65536, 32768, 16384, 8192, 4096];

/// Empfohlene Einstellungen mit Begruendung.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Vorschlag {
    /// `"auto"` oder die Zahl der Schichten auf der GPU.
    pub gpu_layers: serde_json::Value,
    /// Anzahl der MoE-Schichten mit Experten im RAM.
    pub cpu_moe: u32,
    /// Empfohlene Kontextlaenge in Tokens.
    pub ctx: u32,
    /// Wie gut das Modell mit diesen Werten passt.
    pub fit: Passung,
    /// Geschaetzter Bedarf im RAM (ausgelagerte Teile).
    pub ram_mib: u64,
    /// Nachvollziehbare Begruendungszeilen der Empfehlung.
    #[serde(rename = "reasons")]
    pub begruendung: Vec<String>,
}

/// Berechnet die Empfehlung fuer beide Cache-Typen gleich. `ziel_ctx`: genannter Kontext; ohne
/// ihn gilt der groesste Kandidat, der ganz in den VRAM passt (sonst hoechstens 32768, ohne GPU
/// hoechstens 16384).
#[must_use]
pub fn berechnen(
    hw: &Hardware,
    modell: &GgufInfo,
    cache: KvTyp,
    ziel_ctx: Option<u32>,
) -> Vorschlag {
    let rechne = |ctx: u32| {
        passung::rechnen_mit_typen(hw, modell, &Eingabe::einfach(ctx, cache), cache, cache)
    };
    let r = if let Some(ctx) = ziel_ctx {
        rechne(ctx)
    } else {
        let ctx_max = if modell.kontext > 0 {
            modell.kontext.min(u64::from(u32::MAX)) as u32
        } else {
            u32::MAX
        };
        let kandidaten: Vec<u32> = KONTEXTE.iter().copied().filter(|c| *c <= ctx_max).collect();
        let kandidaten = if kandidaten.is_empty() {
            vec![ctx_max.clamp(512, 4096)]
        } else {
            kandidaten
        };
        let klein = kandidaten
            .iter()
            .copied()
            .find(|c| *c <= 32768)
            .unwrap_or(kandidaten[kandidaten.len() - 1]);
        if hw.vram_frei_mib.is_none() {
            rechne(klein.min(16384))
        } else {
            kandidaten
                .iter()
                .map(|c| rechne(*c))
                .find(|r| r.fit == Passung::FullGpu)
                .unwrap_or_else(|| rechne(klein.min(32768)))
        }
    };
    Vorschlag {
        gpu_layers: r.gpu_layers,
        cpu_moe: r.cpu_moe,
        ctx: r.ctx,
        fit: r.fit,
        ram_mib: r.ram_mib,
        begruendung: r.reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(frei: Option<u64>) -> Hardware {
        Hardware {
            gpu_name: Some("RTX 4070".to_owned()),
            vram_gesamt_mib: frei.map(|_| 12288),
            vram_belegt_mib: None,
            vram_frei_mib: frei,
            ram_gesamt_mib: 126_000,
            ram_verfuegbar_mib: 100_000,
            threads: 32,
        }
    }

    fn modell(experten: u64, schichten: u64, gib: f64) -> GgufInfo {
        GgufInfo {
            version: 3,
            architektur: "test".to_owned(),
            name: None,
            schichten,
            experten,
            experten_aktiv: if experten > 0 { 8 } else { 0 },
            kontext: 262_144,
            embedding: 2048,
            koepfe: 32,
            kv_koepfe: 4,
            kopf_dim: 128,
            quant: "Q4_K_M".to_owned(),
            datei_bytes: (gib * 1024.0 * 1024.0 * 1024.0) as u64,
            tensoren: 100,
        }
    }

    #[test]
    fn kleines_modell_passt_ganz() {
        let v = berechnen(&hw(Some(10_000)), &modell(0, 36, 5.0), KvTyp::Q8_0, None);
        assert_eq!(v.gpu_layers, serde_json::json!("auto"));
        assert_eq!(v.cpu_moe, 0);
        assert!(v.ctx >= 32768, "{}", v.ctx);
    }

    #[test]
    fn grosses_moe_modell_nutzt_cpu_moe() {
        let v = berechnen(&hw(Some(10_000)), &modell(128, 48, 18.0), KvTyp::Q8_0, None);
        assert_eq!(v.gpu_layers, serde_json::json!("auto"));
        assert!(v.cpu_moe > 0 && v.cpu_moe <= 48, "{}", v.cpu_moe);
        assert_eq!(v.ctx, 32768);
        // Je weniger VRAM, desto mehr Schichten mit Experten im RAM.
        let weniger = berechnen(&hw(Some(6_000)), &modell(128, 48, 18.0), KvTyp::Q8_0, None);
        assert!(weniger.cpu_moe > v.cpu_moe);
    }

    #[test]
    fn grosses_dichtes_modell_teilt_schichten() {
        let v = berechnen(&hw(Some(10_000)), &modell(0, 60, 40.0), KvTyp::F16, None);
        let n = v.gpu_layers.as_u64().unwrap();
        assert!(n > 0 && n < 60, "{n}");
        assert_eq!(v.cpu_moe, 0);
        assert!(
            v.begruendung
                .iter()
                .any(|z| z.contains("Schichten auf die GPU"))
        );
    }

    #[test]
    fn ohne_gpu_alles_cpu() {
        let v = berechnen(&hw(None), &modell(0, 32, 8.0), KvTyp::F16, None);
        assert_eq!(v.gpu_layers, serde_json::json!(0));
        assert!(v.begruendung.iter().any(|z| z.contains("Keine GPU")));
    }

    #[test]
    fn kontext_bleibt_unter_modellgrenze_und_ram_warnung() {
        let mut m = modell(0, 32, 5.0);
        m.kontext = 8192;
        let v = berechnen(&hw(Some(10_000)), &m, KvTyp::F16, None);
        assert_eq!(v.ctx, 8192);
        let mut knapp = hw(Some(1_000));
        knapp.ram_verfuegbar_mib = 1_000;
        let v = berechnen(&knapp, &modell(0, 60, 40.0), KvTyp::F16, None);
        assert!(v.begruendung.iter().any(|z| z.starts_with("Warnung")));
    }
}
