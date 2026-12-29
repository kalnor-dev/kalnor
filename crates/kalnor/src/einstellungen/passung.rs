//! Rechenkern des Einstellungs-Assistenten (P4, Regeln B1, B2 und R1 bis R3 aus dem Entwurf).
//!
//! Reine Rechnung ohne Seiteneffekte. Aus Hardware, GGUF-Kopf und der wirksamen Einstellung
//! (Zielkontext, getrennte Cache-Typen fuer K und V, Entwurfsmodell, `extra_args`) entsteht eine
//! [`Rechnung`]: was in VRAM und RAM liegt, wie viele Schichten auf die GPU gehen, wie viel
//! `cpu_moe` noetig ist, mit Begruendung. Alle Zahlen sind Schaetzungen (Faustregeln, etwa
//! +-15 %); der Text sagt "etwa". P5 ("Was passt") und P6 ("Optimieren") bauen auf demselben
//! Kern auf. Kombinationen, die der Kern nicht kennt, ergeben [`NichtBewertbar`], nie eine
//! Rechnung mit Ersatzwerten (R2, R3).

use serde::Serialize;

use crate::llama::gguf::GgufInfo;
use crate::llama::hardware::Hardware;

const MIB: f64 = 1024.0 * 1024.0;
/// Puffer fuer CUDA-Kontext und Rechenpuffer. Zaehlt genau einmal, im Budget (B1).
pub const PUFFER_MIB: u64 = 1536;
/// Anteil des verfuegbaren RAM, den ausgelagerte Teile hoechstens belegen duerfen (B2).
pub const RAM_ANTEIL: f64 = 0.8;
/// Anteil der Experten-Gewichte am Gewicht einer MoE-Schicht.
const EXPERTEN_ANTEIL: f64 = 0.92;
/// Speicherwirksame Optionen aus der Erlaubtliste von `extra_args` (R2): Kanonischer Name und
/// Schreibweisen. Ist eine davon gesetzt, ist der Server nicht bewertbar.
const SPEICHERWIRKSAM: [&[&str]; 7] = [
    &["--cpu-moe"],
    &["--no-kv-offload", "-nkvo"],
    &["-b", "--batch-size"],
    &["-ub", "--ubatch-size"],
    &["--swa-full"],
    &["-sm", "--split-mode"],
    &["-mg", "--main-gpu"],
];

/// KV-Cache-Typ, den der Rechenkern kennt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KvTyp {
    /// Unkomprimierter 16-Bit-Gleitkomma-Cache.
    F16,
    /// 8-Bit-quantisierter Cache (`q8_0`).
    Q8_0,
}

impl KvTyp {
    /// Liest `f16` oder `q8_0`; alles andere kennt der Kern nicht (R3).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "f16" => Some(Self::F16),
            "q8_0" => Some(Self::Q8_0),
            _ => None,
        }
    }

    /// Name wie in `llama-server` und `local-servers.json`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::F16 => "f16",
            Self::Q8_0 => "q8_0",
        }
    }

    /// Bytes je Element (q8_0: 34 Bytes je 32 Werte).
    #[must_use]
    pub fn bytes_je_element(self) -> f64 {
        match self {
            Self::F16 => 2.0,
            Self::Q8_0 => 34.0 / 32.0,
        }
    }

    fn quantisiert(self) -> bool {
        self != Self::F16
    }
}

/// Wie gut ein Modell auf die Hardware passt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Passung {
    /// Alles liegt im VRAM-Budget.
    FullGpu,
    /// Teile liegen im RAM (Schichten oder MoE-Experten).
    Partial,
    /// Keine GPU: alles im RAM.
    CpuOnly,
    /// Auch mit Auslagerung zu gross (VRAM oder RAM reichen nicht).
    TooLarge,
}

/// Ampel-Einstufung der praktischen Laufgeschwindigkeit auf der Hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ampel {
    /// Passt komplett ins VRAM-Budget (schnell).
    Green,
    /// Sparse-MoE-Hybrid oder ueberwiegender GPU-Anteil (gut nutzbar).
    Yellow,
    /// Dichter starker CPU-Offload, nur CPU oder zu gross (sehr langsam).
    Red,
}

/// Berechnet die Ampel-Stufe aus Passung, MoE-Auslagerung und GPU-Schichtanteil.
#[must_use]
pub fn berechne_ampel(
    fit: Passung,
    cpu_moe: u32,
    gpu_layers: &serde_json::Value,
    schichten: u64,
) -> Ampel {
    match fit {
        Passung::FullGpu => Ampel::Green,
        Passung::Partial if cpu_moe > 0 => Ampel::Yellow,
        Passung::Partial => {
            let gpu_n = gpu_layers.as_u64().unwrap_or(0);
            if schichten > 0 && gpu_n.saturating_mul(4) >= schichten.saturating_mul(3) {
                Ampel::Yellow
            } else {
                Ampel::Red
            }
        }
        Passung::CpuOnly | Passung::TooLarge => Ampel::Red,
    }
}

/// Die wirksame Einstellung, fuer die gerechnet wird (R1).
#[derive(Debug, Clone, Copy)]
pub struct Eingabe<'a> {
    /// Zielkontext in Tokens (wird auf den Modellkontext gekappt).
    pub ziel_ctx: u32,
    /// `cache_type_k`; `None` heisst Standard von llama.cpp (f16).
    pub cache_k: Option<&'a str>,
    /// `cache_type_v`; `None` heisst Standard von llama.cpp (f16).
    pub cache_v: Option<&'a str>,
    /// Ob Flash-Attention aktiviert ist (Voraussetzung fuer quantisierten V-Cache).
    pub flash_attn: bool,
    /// Entwurfsmodell (liegt mit Gewichten und eigenem f16-KV-Cache im VRAM).
    pub entwurf: Option<&'a GgufInfo>,
    /// Zusaetzliche Startargumente des Servers (werden auf speicherwirksame Flags geprueft).
    pub extra_args: &'a [String],
}

impl<'a> Eingabe<'a> {
    /// Eingabe mit gleichem Cache-Typ fuer K und V, Flash-Attention an, ohne Entwurfsmodell.
    #[must_use]
    pub fn einfach(ziel_ctx: u32, cache: KvTyp) -> Self {
        Self {
            ziel_ctx,
            cache_k: Some(cache.name()),
            cache_v: Some(cache.name()),
            flash_attn: true,
            entwurf: None,
            extra_args: &[],
        }
    }
}

/// Grund, warum nicht gerechnet wird.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NichtBewertbar {
    /// `extra_args_unrated` oder `cache_type_unrated`.
    pub code: &'static str,
    /// Namen der Optionen bzw. Felder, die den Server nicht bewertbar machen.
    pub options: Vec<String>,
    /// Menschenlesbare Begruendung.
    pub text: String,
}

/// Ergebnis der Rechnung.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rechnung {
    /// Einstufung der Modellpassung auf der vorhandenen Hardware.
    pub fit: Passung,
    /// Ampel-Einstufung (`green`, `yellow`, `red`) fuer die Praxisgeschwindigkeit.
    pub traffic_light: Ampel,
    /// Ob das Modell eine Sparse-MoE-Architektur mit mehr als einem Experten ist.
    pub is_moe: bool,
    /// Wirksamer Kontext (Zielkontext, gekappt auf den Modellkontext).
    pub ctx: u32,
    /// `"auto"` oder die Zahl der Schichten auf der GPU.
    pub gpu_layers: serde_json::Value,
    /// Anzahl der MoE-Schichten, deren Experten im RAM bleiben.
    pub cpu_moe: u32,
    /// Gewichte des Hauptmodells (Dateigroesse).
    pub weights_mib: u64,
    /// KV-Cache des Hauptmodells ueber alle Schichten.
    pub kv_mib: u64,
    /// Gewichte und KV-Cache des Entwurfsmodells (0 ohne).
    pub draft_mib: u64,
    /// Bedarf im VRAM ohne Puffer (M1).
    pub vram_mib: u64,
    /// Bedarf im RAM (ausgelagerte Gewichte und KV-Cache).
    pub ram_mib: u64,
    /// VRAM-Budget nach Abzug des Puffers (B1); `None` ohne GPU.
    pub budget_mib: Option<u64>,
    /// Herkunft der Zahlen: immer `estimate`.
    pub basis: &'static str,
    /// Nachvollziehbare Begruendungszeilen der Rechnung.
    pub reasons: Vec<String>,
}

/// GiB mit einer Nachkommastelle und Komma, fuer die Begruendungen.
#[must_use]
pub fn gib_text(mib: f64) -> String {
    format!("{:.1}", mib / 1024.0).replace('.', ",")
}

/// VRAM-Budget (B1): frei minus Puffer. `None` ohne GPU. Der Puffer zaehlt nur hier.
#[must_use]
pub fn budget_mib(hw: &Hardware) -> Option<u64> {
    hw.vram_frei_mib.map(|f| f.saturating_sub(PUFFER_MIB))
}

/// Fremdbelegung im Klartext: was andere Programme belegen und was fuer Modelle bleibt.
#[must_use]
pub fn fremdbelegung_text(hw: &Hardware) -> Option<String> {
    let frei = hw.vram_frei_mib?;
    let belegt = hw
        .vram_belegt_mib
        .or_else(|| hw.vram_gesamt_mib.map(|g| g.saturating_sub(frei)))?;
    Some(format!(
        "Other programs are currently using {} GiB, leaving about {} GiB for models.",
        gib_text(belegt as f64),
        gib_text(budget_mib(hw)? as f64)
    ))
}

/// Speicherwirksame Optionen in `extra_args` (R2), je Option der kanonische Name (die erste
/// Schreibweise), ohne Doppelte, in der Reihenfolge der Tabelle.
#[must_use]
pub fn speicherwirksame_optionen(extra_args: &[String]) -> Vec<String> {
    SPEICHERWIRKSAM
        .iter()
        .filter(|schreibweisen| {
            extra_args
                .iter()
                .any(|a| schreibweisen.contains(&a.as_str()))
        })
        .map(|schreibweisen| schreibweisen[0].to_owned())
        .collect()
}

fn kv_je_token_und_schicht(modell: &GgufInfo, k: KvTyp, v: KvTyp) -> f64 {
    let kv_koepfe = if modell.kv_koepfe > 0 {
        modell.kv_koepfe
    } else {
        modell.koepfe.max(1)
    };
    let dim = if modell.kopf_dim > 0 {
        modell.kopf_dim
    } else if modell.embedding > 0 && modell.koepfe > 0 {
        modell.embedding / modell.koepfe
    } else {
        128
    };
    kv_koepfe as f64 * dim as f64 * (k.bytes_je_element() + v.bytes_je_element())
}

fn kv_mib_gesamt(modell: &GgufInfo, k: KvTyp, v: KvTyp, ctx: u32) -> f64 {
    kv_je_token_und_schicht(modell, k, v) * f64::from(ctx) * modell.schichten.max(1) as f64 / MIB
}

/// Rechnet fuer die wirksame Einstellung.
///
/// # Errors
/// Gibt [`NichtBewertbar`] zurueck, wenn der Kern die Einstellung nicht kennt
/// (speicherwirksame `extra_args`, andere Cache-Typen als `f16` und `q8_0`, quantisierter V-Cache
/// ohne Flash-Attention).
pub fn rechnen(
    hw: &Hardware,
    modell: &GgufInfo,
    eingabe: &Eingabe<'_>,
) -> Result<Rechnung, NichtBewertbar> {
    let optionen = speicherwirksame_optionen(eingabe.extra_args);
    if !optionen.is_empty() {
        let text = format!(
            "Cannot evaluate: {} in extra_args changes memory requirements that Kalnor does not yet account for.",
            optionen.join(", ")
        );
        return Err(NichtBewertbar {
            code: "extra_args_unrated",
            options: optionen,
            text,
        });
    }
    let typ = |feld: &'static str, wert: Option<&str>| match wert {
        None => Ok(KvTyp::F16),
        Some(name) => KvTyp::parse(name).ok_or_else(|| NichtBewertbar {
            code: "cache_type_unrated",
            options: vec![feld.to_owned()],
            text: format!(
                "Cannot evaluate: estimator does not recognize {feld} {name:?} (only f16 and q8_0)."
            ),
        }),
    };
    let k = typ("cache_type_k", eingabe.cache_k)?;
    let v = typ("cache_type_v", eingabe.cache_v)?;
    if v.quantisiert() && !eingabe.flash_attn {
        return Err(NichtBewertbar {
            code: "cache_type_unrated",
            options: vec!["cache_type_v".to_owned(), "flash_attn".to_owned()],
            text: "Cannot evaluate: a quantized V cache requires flash_attn.".to_owned(),
        });
    }
    Ok(rechnen_mit_typen(hw, modell, eingabe, k, v))
}

/// Kern der Rechnung mit bereits geprueften Typen.
pub(crate) fn rechnen_mit_typen(
    hw: &Hardware,
    modell: &GgufInfo,
    eingabe: &Eingabe<'_>,
    k: KvTyp,
    v: KvTyp,
) -> Rechnung {
    let mut grund = Vec::new();
    let schichten = modell.schichten.max(1);
    let gewichte = modell.datei_bytes as f64 / MIB;
    let je_schicht = gewichte / (schichten as f64 + 1.0);
    let ist_moe = modell.experten > 1;
    let (ctx, kv_je_schicht, kv, entwurf_mib) = modell_und_kv_vorbereiten(
        modell, eingabe, k, v, schichten, gewichte, ist_moe, &mut grund,
    );
    let ram_grenze = hw.ram_verfuegbar_mib as f64 * RAM_ANTEIL;
    // B2: die Passungsgrenze, nicht nur Text. Ohne bekanntes RAM keine Aussage dagegen.
    let (fit, gpu_layers, cpu_moe, vram, ram, budget) = match budget_mib(hw) {
        None => {
            grund.push(
                "No GPU detected (nvidia-smi missing or unresponsive): running everything on CPU."
                    .to_owned(),
            );
            let ram = gewichte + kv + entwurf_mib;
            let reicht = hw.ram_verfuegbar_mib == 0 || ram <= ram_grenze;
            schreibe_ram_satz(hw, ram, reicht, &mut grund);
            let fit = if reicht {
                Passung::CpuOnly
            } else {
                Passung::TooLarge
            };
            (fit, serde_json::json!(0), 0, 0.0, ram, None)
        }
        Some(budget_voll) => {
            let verfuegbar = vram_budget_pruefen(hw, budget_voll, entwurf_mib, &mut grund);
            if gewichte + kv <= verfuegbar {
                // 1. Alles auf der GPU.
                grund.push(format!(
                    "Weights ({gewichte:.0} MiB) and KV cache ({kv:.0} MiB at context {ctx}) fit completely in VRAM."
                ));
                (
                    Passung::FullGpu,
                    serde_json::json!("auto"),
                    0,
                    gewichte + kv + entwurf_mib,
                    0.0,
                    Some(budget_voll),
                )
            } else if ist_moe {
                let (fit, gpu_layers, cpu_moe, vram, ram) = rechne_moe_offload(
                    hw,
                    ctx,
                    schichten,
                    gewichte,
                    kv,
                    kv_je_schicht,
                    je_schicht,
                    entwurf_mib,
                    verfuegbar,
                    ram_grenze,
                    &mut grund,
                );
                (fit, gpu_layers, cpu_moe, vram, ram, Some(budget_voll))
            } else {
                // 3. Dicht: so viele Schichten wie passen (Gewicht plus KV je Schicht).
                let (fit, n, vram, im_ram) = rechne_dicht_offload(
                    hw,
                    modell.schichten,
                    schichten,
                    ctx,
                    gewichte,
                    kv_je_schicht,
                    je_schicht,
                    entwurf_mib,
                    verfuegbar,
                    ram_grenze,
                    &mut grund,
                );
                (
                    fit,
                    serde_json::json!(n),
                    0,
                    vram,
                    im_ram,
                    Some(budget_voll),
                )
            }
        }
    };
    baue_rechnung(
        fit,
        ist_moe,
        schichten,
        ctx,
        gpu_layers,
        cpu_moe,
        gewichte,
        kv,
        entwurf_mib,
        vram,
        ram,
        budget,
        grund,
    )
}

#[allow(clippy::too_many_arguments)]
fn baue_rechnung(
    fit: Passung,
    is_moe: bool,
    schichten: u64,
    ctx: u32,
    gpu_layers: serde_json::Value,
    cpu_moe: u32,
    gewichte: f64,
    kv: f64,
    entwurf_mib: f64,
    vram: f64,
    ram: f64,
    budget_mib: Option<u64>,
    reasons: Vec<String>,
) -> Rechnung {
    let traffic_light = berechne_ampel(fit, cpu_moe, &gpu_layers, schichten);
    Rechnung {
        fit,
        traffic_light,
        is_moe,
        ctx,
        gpu_layers,
        cpu_moe,
        weights_mib: gewichte.round() as u64,
        kv_mib: kv.round() as u64,
        draft_mib: entwurf_mib.round() as u64,
        vram_mib: vram.max(0.0).ceil() as u64,
        ram_mib: ram.max(0.0).ceil() as u64,
        budget_mib,
        basis: "estimate",
        reasons,
    }
}

#[allow(clippy::too_many_arguments)]
fn modell_und_kv_vorbereiten(
    modell: &GgufInfo,
    eingabe: &Eingabe<'_>,
    k: KvTyp,
    v: KvTyp,
    schichten: u64,
    gewichte: f64,
    ist_moe: bool,
    grund: &mut Vec<String>,
) -> (u32, f64, f64, f64) {
    grund.push(format!(
        "Model: {} layers, {}{} quantization {}, file {} GiB.",
        modell.schichten,
        if ist_moe {
            format!(
                "{} Experten ({} aktiv), ",
                modell.experten, modell.experten_aktiv
            )
        } else {
            "dicht, ".to_owned()
        },
        modell.architektur,
        modell.quant,
        gib_text(gewichte)
    ));
    let mut ctx = eingabe.ziel_ctx.max(1);
    if modell.kontext > 0 && u64::from(ctx) > modell.kontext {
        ctx = modell.kontext.min(u64::from(u32::MAX)) as u32;
        grund.push(format!("Context capped to model limit of {ctx} tokens."));
    }
    let kv_je_schicht = kv_mib_gesamt(modell, k, v, ctx) / schichten as f64;
    let kv = kv_je_schicht * schichten as f64;
    grund.push(format!(
        "KV cache ~{} GiB at context {ctx} (K {}, V {}).",
        gib_text(kv),
        k.name(),
        v.name()
    ));
    let entwurf_mib = eingabe.entwurf.map_or(0.0, |d| {
        let gesamt = d.datei_bytes as f64 / MIB + kv_mib_gesamt(d, KvTyp::F16, KvTyp::F16, ctx);
        grund.push(format!(
            "Draft model: weights and f16 KV cache ~{} GiB in VRAM.",
            gib_text(gesamt)
        ));
        gesamt
    });
    (ctx, kv_je_schicht, kv, entwurf_mib)
}

fn vram_budget_pruefen(
    hw: &Hardware,
    budget_voll: u64,
    entwurf_mib: f64,
    grund: &mut Vec<String>,
) -> f64 {
    if let Some(satz) = fremdbelegung_text(hw) {
        grund.push(satz);
    }
    grund.push(format!(
        "Free VRAM {} MiB (total {} MiB), minus {PUFFER_MIB} MiB buffer.",
        hw.vram_frei_mib.unwrap_or(0),
        hw.vram_gesamt_mib.unwrap_or(0)
    ));
    let budget = budget_voll as f64;
    if entwurf_mib > budget {
        grund.push(
            "The draft model alone exceeds the VRAM budget; nothing remains for the main model."
                .to_owned(),
        );
        0.0
    } else {
        budget - entwurf_mib
    }
}

#[allow(clippy::too_many_arguments)]
fn rechne_dicht_offload(
    hw: &Hardware,
    modell_schichten: u64,
    schichten: u64,
    ctx: u32,
    gewichte: f64,
    kv_je_schicht: f64,
    je_schicht: f64,
    entwurf_mib: f64,
    verfuegbar: f64,
    ram_grenze: f64,
    grund: &mut Vec<String>,
) -> (Passung, u64, f64, f64) {
    let n = (verfuegbar / (je_schicht + kv_je_schicht))
        .floor()
        .max(0.0)
        .min(schichten as f64) as u64;
    grund.push(format!(
        "Dense model does not fit completely in VRAM: {n} of {modell_schichten} layers on GPU \
         (~{je_schicht:.0} MiB weights plus {kv_je_schicht:.0} MiB KV cache per layer at context {ctx}), \
         the rest runs on CPU and is significantly slower."
    ));
    let im_ram = (gewichte - n as f64 * je_schicht) + kv_je_schicht * (schichten - n) as f64;
    let reicht = hw.ram_verfuegbar_mib == 0 || im_ram <= ram_grenze;
    schreibe_ram_satz(hw, im_ram, reicht, grund);
    let fit = if reicht {
        Passung::Partial
    } else {
        Passung::TooLarge
    };
    (
        fit,
        n,
        n as f64 * (je_schicht + kv_je_schicht) + entwurf_mib,
        im_ram,
    )
}

fn schreibe_ram_satz(hw: &Hardware, ram: f64, reicht: bool, grund: &mut Vec<String>) {
    if reicht {
        grund.push(format!(
            "RAM is sufficient ({} MiB available, ~{ram:.0} MiB required); {} threads available.",
            hw.ram_verfuegbar_mib, hw.threads
        ));
    } else {
        grund.push(format!(
            "Warning: ~{ram:.0} MiB will be placed in RAM, {} MiB available (at most 80% is budgeted).",
            hw.ram_verfuegbar_mib
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn rechne_moe_offload(
    hw: &Hardware,
    ctx: u32,
    schichten: u64,
    gewichte: f64,
    kv: f64,
    kv_je_schicht: f64,
    je_schicht: f64,
    entwurf_mib: f64,
    verfuegbar: f64,
    ram_grenze: f64,
    grund: &mut Vec<String>,
) -> (Passung, serde_json::Value, u32, f64, f64) {
    let ram_reicht = |ram: f64| hw.ram_verfuegbar_mib == 0 || ram <= ram_grenze;
    // 2. MoE: alle Schichten auf die GPU, Experten der ersten N Schichten im RAM.
    let experten_je_schicht = je_schicht * EXPERTEN_ANTEIL;
    let fehlt = gewichte + kv - verfuegbar;
    let n = (fehlt / experten_je_schicht)
        .ceil()
        .max(1.0)
        .min(schichten as f64) as u32;
    let im_ram = f64::from(n) * experten_je_schicht;
    grund.push(format!(
        "MoE model does not fit completely in VRAM (short by {fehlt:.0} MiB at context {ctx}): \
         experts of the first {n} layers (~{im_ram:.0} MiB) stay in RAM, all layers \
         on GPU (cpu_moe {n})."
    ));
    let rest_vram = gewichte + kv - im_ram;
    let vram_knapp = u64::from(n) >= schichten && rest_vram > verfuegbar;
    if vram_knapp {
        // 3. Stufe (3-Tier-MoE-Offload): Alle Experten im RAM reichen im VRAM noch nicht;
        // verbliebene dichte Schichten + KV-Cache auf GPU und RAM aufteilen.
        let dicht_je_schicht = je_schicht * (1.0 - EXPERTEN_ANTEIL);
        let vram_je_schicht = dicht_je_schicht + kv_je_schicht;
        let gpu_n = ((verfuegbar - je_schicht).max(0.0) / vram_je_schicht)
            .floor()
            .max(0.0)
            .min(schichten as f64) as u64;
        let gpu_vram = if gpu_n > 0 {
            je_schicht + gpu_n as f64 * vram_je_schicht
        } else {
            0.0
        };
        let rest_schichten = schichten - gpu_n;
        let im_ram_gesamt = im_ram
            + if gpu_n > 0 {
                rest_schichten as f64 * vram_je_schicht
            } else {
                je_schicht + schichten as f64 * vram_je_schicht
            };
        if gpu_n >= 1 && ram_reicht(im_ram_gesamt) {
            grund.push(format!(
                "3-tier MoE split: even with --n-cpu-moe {n} (all experts in RAM), \
                 remaining layers and KV cache exceed free VRAM; place {gpu_n} of {schichten} layers \
                 on GPU and the rest in RAM (optionally --draft-model or strata for MoE offload)."
            ));
            schreibe_ram_satz(hw, im_ram_gesamt, true, grund);
            return (
                Passung::Partial,
                serde_json::json!(gpu_n),
                n,
                gpu_vram + entwurf_mib,
                im_ram_gesamt,
            );
        }
        grund.push(
            "Memory is still tight even with all experts and partial layers in RAM; reduce context."
                .to_owned(),
        );
        schreibe_ram_satz(hw, im_ram_gesamt, ram_reicht(im_ram_gesamt), grund);
        return (
            Passung::TooLarge,
            serde_json::json!(gpu_n),
            n,
            gpu_vram + entwurf_mib,
            im_ram_gesamt,
        );
    }
    let reicht = ram_reicht(im_ram);
    schreibe_ram_satz(hw, im_ram, reicht, grund);
    let fit = if !reicht {
        Passung::TooLarge
    } else {
        Passung::Partial
    };
    (
        fit,
        serde_json::json!("auto"),
        n,
        rest_vram + entwurf_mib,
        im_ram,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(frei: Option<u64>) -> Hardware {
        Hardware {
            gpu_name: Some("RTX 4070".to_owned()),
            vram_gesamt_mib: frei.map(|_| 12288),
            vram_belegt_mib: frei.map(|f| 12288_u64.saturating_sub(f)),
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

    fn ein(ctx: u32, k: &'static str, v: &'static str) -> Eingabe<'static> {
        Eingabe {
            ziel_ctx: ctx,
            cache_k: Some(k),
            cache_v: Some(v),
            flash_attn: true,
            entwurf: None,
            extra_args: &[],
        }
    }

    #[test]
    fn kv_preise_je_typ_und_getrennt() {
        let m = modell(0, 32, 4.0);
        // 4 KV-Koepfe * 128 Dim * (K + V) Bytes je Token und Schicht.
        let f16 = kv_je_token_und_schicht(&m, KvTyp::F16, KvTyp::F16);
        let q8 = kv_je_token_und_schicht(&m, KvTyp::Q8_0, KvTyp::Q8_0);
        let gemischt = kv_je_token_und_schicht(&m, KvTyp::F16, KvTyp::Q8_0);
        assert_eq!(f16, 4.0 * 128.0 * 4.0);
        assert!((q8 - 4.0 * 128.0 * 2.125).abs() < 1e-9);
        assert!((gemischt - 4.0 * 128.0 * 3.0625).abs() < 1e-9);
        assert!(q8 < gemischt && gemischt < f16);
        // Fehlt die Kopflaenge, gilt Embedding durch Koepfe, zuletzt 128.
        let mut ohne = modell(0, 32, 4.0);
        ohne.kopf_dim = 0;
        ohne.embedding = 4096;
        assert_eq!(
            kv_je_token_und_schicht(&ohne, KvTyp::F16, KvTyp::F16),
            4.0 * 128.0 * 4.0
        );
        ohne.embedding = 0;
        assert_eq!(kv_je_token_und_schicht(&ohne, KvTyp::F16, KvTyp::F16), f16);
    }

    #[test]
    fn kleines_modell_passt_ganz_und_ram_ist_null() {
        let r = rechnen(
            &hw(Some(10_000)),
            &modell(0, 36, 5.0),
            &ein(32768, "q8_0", "q8_0"),
        )
        .unwrap();
        assert_eq!(r.fit, Passung::FullGpu);
        assert_eq!(r.gpu_layers, serde_json::json!("auto"));
        assert_eq!((r.cpu_moe, r.ram_mib, r.ctx), (0, 0, 32768));
        assert_eq!(r.budget_mib, Some(10_000 - PUFFER_MIB));
        assert_eq!(r.basis, "estimate");
        assert!(r.vram_mib <= r.budget_mib.unwrap());
        assert!(r.reasons.iter().any(|z| z.starts_with("Other programs")));
    }

    #[test]
    fn zielkontext_bestimmt_den_bedarf_und_wird_gekappt() {
        let h = hw(Some(10_000));
        let m = modell(0, 36, 5.0);
        let klein = rechnen(&h, &m, &ein(4096, "f16", "f16")).unwrap();
        let gross = rechnen(&h, &m, &ein(65536, "f16", "f16")).unwrap();
        assert!(klein.kv_mib < gross.kv_mib);
        assert_eq!(gross.kv_mib, klein.kv_mib * 16);
        let mut kurz = modell(0, 36, 5.0);
        kurz.kontext = 8192;
        let r = rechnen(&h, &kurz, &ein(32768, "f16", "f16")).unwrap();
        assert_eq!(r.ctx, 8192);
        assert!(r.reasons.iter().any(|z| z.contains("capped")));
    }

    #[test]
    fn getrennte_cache_typen_aendern_den_bedarf() {
        let h = hw(Some(10_000));
        let m = modell(0, 36, 5.0);
        let f16 = rechnen(&h, &m, &ein(32768, "f16", "f16")).unwrap();
        let gemischt = rechnen(&h, &m, &ein(32768, "f16", "q8_0")).unwrap();
        let q8 = rechnen(&h, &m, &ein(32768, "q8_0", "q8_0")).unwrap();
        assert!(q8.kv_mib < gemischt.kv_mib && gemischt.kv_mib < f16.kv_mib);
        // Ohne Angabe gilt der Standard f16.
        let standard = rechnen(
            &h,
            &m,
            &Eingabe {
                cache_k: None,
                cache_v: None,
                ..ein(32768, "f16", "f16")
            },
        )
        .unwrap();
        assert_eq!(standard.kv_mib, f16.kv_mib);
    }

    #[test]
    fn unbekannte_cache_typen_sind_nicht_bewertbar() {
        let h = hw(Some(10_000));
        let m = modell(0, 36, 5.0);
        for (k, v, feld) in [
            ("q4_0", "f16", "cache_type_k"),
            ("f16", "bf16", "cache_type_v"),
            ("f32", "f32", "cache_type_k"),
        ] {
            let e = rechnen(&h, &m, &ein(8192, k, v)).unwrap_err();
            assert_eq!(e.code, "cache_type_unrated", "{k}/{v}");
            assert_eq!(e.options, [feld]);
        }
        // Quantisierter V-Cache ohne Flash-Attention.
        let e = rechnen(
            &h,
            &m,
            &Eingabe {
                flash_attn: false,
                ..ein(8192, "q8_0", "q8_0")
            },
        )
        .unwrap_err();
        assert_eq!(e.code, "cache_type_unrated");
        assert!(e.options.contains(&"flash_attn".to_owned()));
        // f16 braucht kein Flash-Attention.
        assert!(
            rechnen(
                &h,
                &m,
                &Eingabe {
                    flash_attn: false,
                    ..ein(8192, "f16", "f16")
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn jede_speicherwirksame_option_ist_nicht_bewertbar() {
        let h = hw(Some(10_000));
        let m = modell(0, 36, 5.0);
        for args in [
            vec!["--cpu-moe"],
            vec!["--no-kv-offload"],
            vec!["-nkvo"],
            vec!["-b", "512"],
            vec!["--batch-size", "512"],
            vec!["-ub", "256"],
            vec!["--ubatch-size", "256"],
            vec!["--swa-full"],
            vec!["-sm", "layer"],
            vec!["--split-mode", "row"],
            vec!["-mg", "1"],
            vec!["--main-gpu", "1"],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            let e = rechnen(
                &h,
                &m,
                &Eingabe {
                    extra_args: &args,
                    ..ein(8192, "f16", "f16")
                },
            )
            .unwrap_err();
            assert_eq!(e.code, "extra_args_unrated", "{args:?}");
            assert_eq!(e.options.len(), 1, "{args:?}");
            assert!(e.text.contains(&e.options[0]));
        }
        // Mehrere, eine Doppelschreibweise zaehlt einmal.
        let args: Vec<String> = ["-b", "512", "--batch-size", "256", "--swa-full"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(speicherwirksame_optionen(&args), ["-b", "--swa-full"]);
        // Unkritische Optionen aus der Erlaubtliste aendern nichts.
        let args: Vec<String> = ["--no-warmup", "-tb", "8", "--cache-reuse", "256"]
            .map(str::to_owned)
            .to_vec();
        assert!(speicherwirksame_optionen(&args).is_empty());
        assert!(
            rechnen(
                &h,
                &m,
                &Eingabe {
                    extra_args: &args,
                    ..ein(8192, "f16", "f16")
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn grosses_moe_modell_nutzt_cpu_moe_je_weniger_vram_desto_mehr() {
        let m = modell(128, 48, 18.0);
        let r = rechnen(&hw(Some(10_000)), &m, &ein(32768, "q8_0", "q8_0")).unwrap();
        assert_eq!(r.fit, Passung::Partial);
        assert_eq!(r.gpu_layers, serde_json::json!("auto"));
        assert!(r.cpu_moe > 0 && r.cpu_moe <= 48, "{}", r.cpu_moe);
        assert!(r.ram_mib > 0);
        let weniger = rechnen(&hw(Some(6_000)), &m, &ein(32768, "q8_0", "q8_0")).unwrap();
        assert!(weniger.cpu_moe > r.cpu_moe);
        assert!(weniger.ram_mib > r.ram_mib);
        // VRAM-Bedarf bleibt im Budget.
        assert!(r.vram_mib <= r.budget_mib.unwrap() + 1, "{r:?}");
    }

    #[test]
    fn grosses_dichtes_modell_teilt_schichten_und_rechnet_den_ram() {
        let m = modell(0, 60, 40.0);
        let r = rechnen(&hw(Some(10_000)), &m, &ein(32768, "f16", "f16")).unwrap();
        let n = r.gpu_layers.as_u64().unwrap();
        assert!(n > 0 && n < 60, "{n}");
        assert_eq!(r.fit, Passung::Partial);
        assert_eq!(r.cpu_moe, 0);
        // Der RAM enthaelt Gewichte und KV-Cache der Schichten auf der CPU.
        let je_schicht = r.weights_mib as f64 / 61.0;
        let kv_je = r.kv_mib as f64 / 60.0;
        let erwartet = (r.weights_mib as f64 - n as f64 * je_schicht) + kv_je * (60 - n) as f64;
        assert!(
            (r.ram_mib as f64 - erwartet).abs() < 70.0,
            "{} {erwartet}",
            r.ram_mib
        );
        assert!(r.reasons.iter().any(|z| z.contains("layers on GPU")));
    }

    #[test]
    fn ohne_gpu_alles_cpu_und_ram_grenze_gilt() {
        let m = modell(0, 32, 8.0);
        let r = rechnen(&hw(None), &m, &ein(16384, "f16", "f16")).unwrap();
        assert_eq!(r.fit, Passung::CpuOnly);
        assert_eq!(r.gpu_layers, serde_json::json!(0));
        assert_eq!(r.budget_mib, None);
        assert!(r.ram_mib >= r.weights_mib + r.kv_mib);
        assert!(r.reasons.iter().any(|z| z.contains("No GPU")));
        // 80 % von 9000 sind 7200: 8 GiB Gewichte passen nicht mehr.
        let mut knapp = hw(None);
        knapp.ram_verfuegbar_mib = 9_000;
        let r = rechnen(&knapp, &m, &ein(16384, "f16", "f16")).unwrap();
        assert_eq!(r.fit, Passung::TooLarge);
        assert!(r.reasons.iter().any(|z| z.starts_with("Warning")));
    }

    #[test]
    fn ram_warnung_macht_partial_zu_too_large() {
        let mut knapp = hw(Some(1_000));
        knapp.ram_verfuegbar_mib = 1_000;
        let r = rechnen(&knapp, &modell(0, 60, 40.0), &ein(32768, "f16", "f16")).unwrap();
        assert_eq!(r.fit, Passung::TooLarge);
        assert!(r.reasons.iter().any(|z| z.starts_with("Warning")));
    }

    #[test]
    fn puffer_zaehlt_einmal_grenzfall_einfach_voll_doppelt_partial() {
        let m = modell(0, 36, 5.0);
        let e = ein(8192, "q8_0", "q8_0");
        // Bedarf ohne Puffer ermitteln, dann das VRAM so legen, dass genau der einfache Puffer
        // reicht.
        let probe = rechnen(&hw(Some(40_000)), &m, &e).unwrap();
        let bedarf = probe.weights_mib + probe.kv_mib;
        let frei = bedarf + PUFFER_MIB + 2;
        let r = rechnen(&hw(Some(frei)), &m, &e).unwrap();
        assert_eq!(r.fit, Passung::FullGpu, "bedarf {bedarf} frei {frei}");
        assert_eq!(r.budget_mib, Some(bedarf + 2));
        // Mit doppeltem Puffer (2 * 1536 MiB abgezogen) waere dasselbe VRAM zu knapp.
        assert!(frei < bedarf + 2 * PUFFER_MIB);
        let knapp = rechnen(&hw(Some(bedarf + PUFFER_MIB - 10)), &m, &e).unwrap();
        assert_eq!(knapp.fit, Passung::Partial);
        // Der Puffer steht nur im Budget: der Bedarf selbst (M1) enthaelt ihn nicht.
        assert_eq!(r.vram_mib, bedarf);
    }

    #[test]
    fn entwurfsmodell_belegt_vram_und_kann_das_hauptmodell_verdraengen() {
        let h = hw(Some(10_000));
        let m = modell(0, 36, 5.0);
        let draft = modell(0, 24, 1.0);
        let ohne = rechnen(&h, &m, &ein(16384, "q8_0", "q8_0")).unwrap();
        let mit = rechnen(
            &h,
            &m,
            &Eingabe {
                entwurf: Some(&draft),
                ..ein(16384, "q8_0", "q8_0")
            },
        )
        .unwrap();
        assert_eq!(ohne.draft_mib, 0);
        // 1 GiB Gewichte plus f16-KV des Entwurfs (24 Schichten, 4 Koepfe, 128 Dim).
        let kv_draft = (4.0_f64 * 128.0 * 4.0 * 16384.0 * 24.0 / MIB).round() as u64;
        assert_eq!(mit.draft_mib, 1024 + kv_draft);
        assert_eq!(mit.vram_mib, ohne.vram_mib + mit.draft_mib);
        // Ein Entwurf, der das Budget sprengt, laesst nichts fuer das Hauptmodell.
        let riesig = modell(0, 40, 30.0);
        let r = rechnen(
            &h,
            &m,
            &Eingabe {
                entwurf: Some(&riesig),
                ..ein(16384, "q8_0", "q8_0")
            },
        )
        .unwrap();
        assert_ne!(r.fit, Passung::FullGpu);
        assert!(r.reasons.iter().any(|z| z.contains("draft model alone")));
    }

    #[test]
    fn fremdbelegung_im_klartext() {
        let h = hw(Some(9_954));
        let t = fremdbelegung_text(&h).unwrap();
        assert_eq!(
            t,
            "Other programs are currently using 2,3 GiB, leaving about 8,2 GiB for models."
        );
        assert_eq!(fremdbelegung_text(&hw(None)), None);
    }

    #[test]
    fn nvidia_messwerte_aus_der_spec_als_vorlage() {
        // qwen3-coder 30B-A3B (MoE, 48 Schichten, 4 KV-Koepfe, Kopf 128), Q4_K_M etwa 17,3 GiB,
        // RTX 4070 mit 12 GiB: bei 32k Kontext und q8_0 muessen Experten in den RAM.
        let m = modell(128, 48, 17.3);
        let r = rechnen(&hw(Some(10_300)), &m, &ein(32768, "q8_0", "q8_0")).unwrap();
        assert_eq!(r.fit, Passung::Partial);
        assert!((10..=48).contains(&r.cpu_moe), "{}", r.cpu_moe);
    }

    #[test]
    fn sehr_grosses_moe_modell_nutzt_dreistufiges_schichten_und_experten_offload() {
        // 120B+ MoE Q4_K_M (75 GiB, 48 Schichten, 128 Experten) auf RTX 4070 (12 GiB VRAM, 125 GiB RAM):
        // selbst mit allen Experten im RAM (cpu_moe == 48) uebersteigen restliche Schichten + KV
        // den freien VRAM -> Stufe 3 teilt verbleibende Schichten zwischen GPU und RAM auf.
        let mut h = hw(Some(10_300));
        h.ram_verfuegbar_mib = 120_000;
        let m = modell(128, 48, 75.0);
        let r = rechnen(&h, &m, &ein(32768, "q8_0", "q8_0")).unwrap();
        assert_eq!(r.fit, Passung::Partial, "{r:?}");
        assert_eq!(r.cpu_moe, 48);
        let gpu_n = r.gpu_layers.as_u64().expect("gpu_layers muss Zahl sein");
        assert!(gpu_n > 0 && gpu_n < 48, "gpu_layers={gpu_n}");
        assert!(r.vram_mib <= r.budget_mib.unwrap() + 1, "{r:?}");
        assert!(
            r.reasons
                .iter()
                .any(|z| z.contains("--n-cpu-moe") && z.contains("strata")),
            "{:?}",
            r.reasons
        );
        assert_eq!(r.traffic_light, Ampel::Yellow);
        assert!(r.is_moe);
    }

    #[test]
    fn berechne_ampel_stuft_vram_moe_und_dicht_korrekt_ein() {
        assert_eq!(
            berechne_ampel(Passung::FullGpu, 0, &serde_json::json!("auto"), 32),
            Ampel::Green
        );
        assert_eq!(
            berechne_ampel(Passung::Partial, 12, &serde_json::json!("auto"), 48),
            Ampel::Yellow
        );
        assert_eq!(
            berechne_ampel(Passung::Partial, 0, &serde_json::json!(30), 40),
            Ampel::Yellow
        );
        assert_eq!(
            berechne_ampel(Passung::Partial, 0, &serde_json::json!(20), 40),
            Ampel::Red
        );
        assert_eq!(
            berechne_ampel(Passung::CpuOnly, 0, &serde_json::json!(0), 32),
            Ampel::Red
        );
        assert_eq!(
            berechne_ampel(Passung::TooLarge, 0, &serde_json::json!(0), 32),
            Ampel::Red
        );
    }
}
