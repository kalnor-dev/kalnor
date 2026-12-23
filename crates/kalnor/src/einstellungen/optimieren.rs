//! Optimieren verwalteter llama.cpp-Server (P6, Regeln O1 bis O3 und O5 bis O8 des Entwurfs).
//!
//! Reine Rechnung auf dem Rechenkern (`passung.rs`): aus Hardware, GGUF-Koepfen und der
//! aktuellen Einstellung eines verwalteten Servers entsteht eine Empfehlung fuer `ctx`,
//! `cache_type_k/v`, `flash_attn`, `gpu_layers` und `cpu_moe`, je Feld mit Begruendung. Nie
//! angefasst werden `threads`, `draft_model`, `extra_args`, `model`, `alias`, `gpu` und
//! `idle_stop_min` (O6); Entwurfsmodell und `extra_args` wirken nur auf die Rechnung. Alle Zahlen
//! sind Schaetzungen. Die Empfehlung bleibt immer im VRAM-Budget (nie `too_large`), und eine
//! Aenderung unter einer Kontextstufe oder zwei Schichten wird nur vorgeschlagen, wenn der alte
//! Wert mehr Speicher braucht als die Empfehlung (O5: kein Pendeln, nie ueber dem Budget).

use serde_json::{Value, json};

use super::passung::{self, Eingabe, NichtBewertbar, Passung, Rechnung, gib_text};
use super::plan::Hinweis;
use crate::llama::gguf::GgufInfo;
use crate::llama::hardware::Hardware;
use crate::llama::konfig::{GpuSchichten, Verwaltet};

/// Kontextstufen, absteigend (wie `llama/vorschlag.rs`).
pub const LEITER: [u32; 5] = [65536, 32768, 16384, 8192, 4096];

/// Optimierungsziel (O1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ziel {
    /// Kurze Antwortzeiten und hoher Durchsatz (Wunschkontext 16384).
    Speed,
    /// Ausgleich zwischen Tempo und Kontextlaenge (Wunschkontext 32768).
    Balanced,
    /// Groesstmoeglicher nutzbarer Kontext innerhalb des Budgets.
    Context,
}

impl Ziel {
    /// Liest `speed`, `balanced` oder `context`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "speed" => Some(Self::Speed),
            "balanced" => Some(Self::Balanced),
            "context" => Some(Self::Context),
            _ => None,
        }
    }

    /// Stabiler Name fuer JSON, CLI und Web.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Speed => "speed",
            Self::Balanced => "balanced",
            Self::Context => "context",
        }
    }

    /// Anzeigename.
    #[must_use]
    pub fn titel(self) -> &'static str {
        match self {
            Self::Speed => "Tempo",
            Self::Balanced => "Ausgewogen",
            Self::Context => "Langer Kontext",
        }
    }

    /// Wunschkontext (O1): `speed` 16384, `balanced` 32768, `context` der groesste Kandidat.
    #[must_use]
    pub fn wunsch_ctx(self) -> u32 {
        match self {
            Self::Speed => 16384,
            Self::Balanced => 32768,
            Self::Context => LEITER[0],
        }
    }
}

/// Eine empfohlene Aenderung eines Feldes im Verwaltet-Objekt.
#[derive(Debug, Clone, PartialEq)]
pub struct Feld {
    /// Punktpfad im Serverobjekt, etwa `managed.ctx`.
    pub field: &'static str,
    /// Bisheriger Feldwert.
    pub old: Value,
    /// Empfohlener neuer Feldwert.
    pub new: Value,
    /// Kurzbeschreibung der Begruendung.
    pub reason: String,
}

/// Ergebnis der Empfehlung.
#[derive(Debug, Clone, PartialEq)]
pub enum Ausgang {
    /// Mindestens eine Aenderung.
    Aenderungen(Vec<Feld>),
    /// Alles passt schon fuer das Ziel (L5: kein leerer Plan).
    Passt,
    /// Der Rechenkern kennt die Einstellung nicht (R2, R3) oder die Hardware ist nicht lesbar.
    NichtBewertbar {
        /// Stabiler Grundcode fuer CLI und Web.
        code: &'static str,
        /// Erklaerungstext fuer den Anwender.
        text: String,
    },
    /// Auch mit Auslagerung und kleinstem Kontext zu gross.
    ZuGross {
        /// Erklaerungstext fuer den Anwender.
        text: String,
    },
}

/// Empfehlung mit den Hinweisen unter „Nicht geaendert“.
#[derive(Debug, Clone, PartialEq)]
pub struct Empfehlung {
    /// Eigentlicher Ausgang der Optimierungsrechnung.
    pub ausgang: Ausgang,
    /// Hinweise zu Feldern, die bewusst unveraendert blieben.
    pub unchanged: Vec<Hinweis>,
}

fn rang(fit: Passung) -> u8 {
    match fit {
        Passung::FullGpu => 0,
        Passung::Partial => 1,
        Passung::CpuOnly => 2,
        Passung::TooLarge => 3,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cache {
    /// Vom Anwender gesetzte Typen bleiben, wie sie sind.
    Behalten,
    F16,
    Q8,
}

struct Wahl {
    r: Rechnung,
    cache: Cache,
    /// Die Rechnung mit f16-Cache (nur wenn die Typen frei waren), fuer die Begruendung.
    f16: Option<Rechnung>,
}

fn typ_frei(wert: Option<&str>) -> bool {
    matches!(wert, None | Some("f16"))
}

fn bewerten(
    hw: &Hardware,
    modell: &GgufInfo,
    v: &Verwaltet,
    entwurf: Option<&GgufInfo>,
    ctx: u32,
) -> Result<Wahl, NichtBewertbar> {
    let k = v.cache_type_k.as_deref();
    let t = v.cache_type_v.as_deref();
    let ein = |k: Option<&'static str>, t: Option<&'static str>, fa: bool| Eingabe {
        ziel_ctx: ctx,
        cache_k: k,
        cache_v: t,
        flash_attn: fa,
        entwurf,
        extra_args: &v.extra_args,
    };
    if !(typ_frei(k) && typ_frei(t)) {
        // Gesetzte Typen (auch q8_0 fuer beide) bleiben; sie gehen mit ihrem Preis ein (R1).
        let eingabe = Eingabe {
            ziel_ctx: ctx,
            cache_k: k,
            cache_v: t,
            flash_attn: v.flash_attn,
            entwurf,
            extra_args: &v.extra_args,
        };
        let r = passung::rechnen(hw, modell, &eingabe)?;
        return Ok(Wahl {
            r,
            cache: Cache::Behalten,
            f16: None,
        });
    }
    let r16 = passung::rechnen(hw, modell, &ein(Some("f16"), Some("f16"), v.flash_attn))?;
    let r8 = passung::rechnen(hw, modell, &ein(Some("q8_0"), Some("q8_0"), true))?;
    // q8_0 nur, wenn die Platzierung damit besser wird (O2): bessere Passung oder weniger im RAM.
    if (rang(r8.fit), r8.ram_mib) < (rang(r16.fit), r16.ram_mib) {
        Ok(Wahl {
            r: r8,
            cache: Cache::Q8,
            f16: Some(r16),
        })
    } else {
        Ok(Wahl {
            r: r16.clone(),
            cache: Cache::F16,
            f16: Some(r16),
        })
    }
}

fn hinweis(name: &str, code: &str, text: impl Into<String>) -> Hinweis {
    Hinweis {
        scope: format!("server:{name}"),
        code: code.to_owned(),
        text: text.into(),
    }
}

/// Die Begruendungszeile des Rechenkerns zur Platzierung (Schichten, Experten, alles im VRAM).
fn platzierung_satz(r: &Rechnung) -> String {
    r.reasons
        .iter()
        .find(|z| {
            z.starts_with("MoE-Modell passt nicht")
                || z.starts_with("Dichtes Modell passt nicht")
                || z.starts_with("Gewichte (")
        })
        .cloned()
        .unwrap_or_default()
}

/// Rechnet die Empfehlung fuer einen verwalteten Server.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn empfehlen(
    name: &str,
    v: &Verwaltet,
    hw: &Hardware,
    modell: &GgufInfo,
    entwurf: Option<&GgufInfo>,
    ziel: Ziel,
) -> Empfehlung {
    let mut unchanged = vec![hinweis(
        name,
        "parallelism_fixed",
        "llama.cpp läuft mit einem Slot (-np 1). Mehrere Slots vervielfachen den Kontextspeicher.",
    )];
    if v.draft_model.is_some() {
        unchanged.push(hinweis(
            name,
            "draft_model_kept",
            "Das Entwurfsmodell bleibt unverändert, zählt aber mit Gewichten und eigenem KV-Cache in die Rechnung.",
        ));
    }
    if hw.vram_frei_mib.is_none() {
        return Empfehlung {
            ausgang: Ausgang::NichtBewertbar {
                code: "gpu_unavailable",
                text: "Der Grafikspeicher ist nicht lesbar; ohne ihn schlägt Kalnor nichts vor."
                    .to_owned(),
            },
            unchanged,
        };
    }
    let k_alt = v.cache_type_k.as_deref();
    let v_alt = v.cache_type_v.as_deref();
    let beide_q8 = k_alt == Some("q8_0") && v_alt == Some("q8_0");
    let beide_frei = typ_frei(k_alt) && typ_frei(v_alt);
    if !beide_frei && !beide_q8 {
        unchanged.push(hinweis(
            name,
            "user_cache_type",
            format!(
                "Cache-Typ K {} und V {} bleiben, wie du sie gesetzt hast; sie zählen mit ihrem Preis in die Rechnung.",
                k_alt.unwrap_or("f16"),
                v_alt.unwrap_or("f16")
            ),
        ));
    }

    let kern = |unchanged: &mut Vec<Hinweis>| -> Result<Ausgang, NichtBewertbar> {
        // Stufen vom Wunsch abwaerts, die erste ohne Ueberlauf gilt.
        let wunsch = ziel.wunsch_ctx();
        let mut gewaehlt: Option<(u32, Wahl)> = None;
        for stufe in LEITER.iter().copied().filter(|c| *c <= wunsch) {
            let w = bewerten(hw, modell, v, entwurf, stufe)?;
            if w.r.fit != Passung::TooLarge {
                gewaehlt = Some((stufe, w));
                break;
            }
        }
        let Some((stufe, mut wahl)) = gewaehlt else {
            // Auch die kleinste Stufe passt nicht; der Text kommt aus der Rechnung der kleinsten.
            let klein = LEITER[LEITER.len() - 1];
            let w = bewerten(hw, modell, v, entwurf, klein)?;
            return Ok(Ausgang::ZuGross {
                text: format!(
                    "Das Modell passt auch mit Auslagerung und {klein} Tokens Kontext nicht in VRAM und RAM (etwa {} GiB im RAM nötig).",
                    gib_text(w.r.ram_mib as f64)
                ),
            });
        };
        // O5: ein nur wenig kleinerer Kontext bleibt (weniger Speicher als die Empfehlung).
        if v.ctx < wahl.r.ctx && f64::from(wahl.r.ctx) / f64::from(v.ctx.max(1)) < 2.0 {
            let alt = bewerten(hw, modell, v, entwurf, v.ctx)?;
            if alt.r.fit != Passung::TooLarge {
                unchanged.push(hinweis(
                    name,
                    "fits",
                    format!(
                        "ctx {} passt schon (weniger als eine Kontextstufe unter der Empfehlung {}).",
                        v.ctx, wahl.r.ctx
                    ),
                ));
                wahl = alt;
            }
        }
        let r = &wahl.r;
        let k_neu = match wahl.cache {
            Cache::Q8 => "q8_0",
            Cache::F16 => "f16",
            Cache::Behalten => k_alt.unwrap_or("f16"),
        };
        let v_neu = match wahl.cache {
            Cache::Q8 => "q8_0",
            Cache::F16 => "f16",
            Cache::Behalten => v_alt.unwrap_or("f16"),
        };
        let mut felder: Vec<Feld> = Vec::new();

        if r.ctx != v.ctx {
            let mut t = format!(
                "Ziel „{}“: {} Tokens Kontext, KV-Cache dort etwa {} GiB (K {k_neu}, V {v_neu}).",
                ziel.titel(),
                r.ctx,
                gib_text(r.kv_mib as f64)
            );
            if stufe < wunsch {
                t.push_str(&format!(
                    " Der Wunschkontext {wunsch} passt nicht; {stufe} ist die größte Stufe, die noch passt."
                ));
            }
            if modell.kontext > 0 && u64::from(wunsch) > modell.kontext {
                t.push_str(&format!(
                    " Das Modell unterstützt höchstens {} Tokens.",
                    modell.kontext
                ));
            }
            felder.push(Feld {
                field: "managed.ctx",
                old: json!(v.ctx),
                new: json!(r.ctx),
                reason: t,
            });
        }
        if wahl.cache == Cache::Q8 {
            let f16 = wahl.f16.as_ref();
            let grund = f16.map_or_else(String::new, |a| {
                format!(
                    "q8_0 braucht etwa halb so viel Speicher wie f16: KV-Cache etwa {} statt {} GiB bei Kontext {}; im RAM landen etwa {} statt {} MiB.",
                    gib_text(r.kv_mib as f64),
                    gib_text(a.kv_mib as f64),
                    r.ctx,
                    r.ram_mib,
                    a.ram_mib
                )
            });
            for (feld, alt) in [
                ("managed.cache_type_k", &v.cache_type_k),
                ("managed.cache_type_v", &v.cache_type_v),
            ] {
                if alt.as_deref() != Some("q8_0") {
                    felder.push(Feld {
                        field: feld,
                        old: alt.as_ref().map_or(Value::Null, |a| json!(a)),
                        new: json!("q8_0"),
                        reason: grund.clone(),
                    });
                }
            }
            if !v.flash_attn {
                felder.push(Feld {
                    field: "managed.flash_attn",
                    old: json!(false),
                    new: json!(true),
                    reason: "Der quantisierte V-Cache braucht Flash-Attention.".to_owned(),
                });
            }
        }
        let platzierung = {
            let satz = platzierung_satz(r);
            match passung::fremdbelegung_text(hw) {
                Some(f) => format!("{satz} {f}"),
                None => satz,
            }
        };
        // gpu_layers: "auto" (alle Schichten) gilt auch fuer eine Zahl ab der Schichtenzahl.
        let alt_alle = match v.gpu_layers {
            GpuSchichten::Auto => true,
            GpuSchichten::Zahl(n) => u64::from(n) >= modell.schichten,
        };
        let gpu_alt = serde_json::to_value(v.gpu_layers).unwrap_or(Value::Null);
        match (&r.gpu_layers, v.gpu_layers) {
            (Value::Number(n), alt) => {
                let neu = n.as_u64().unwrap_or(0) as u32;
                match alt {
                    GpuSchichten::Zahl(o) if o == neu => {}
                    GpuSchichten::Zahl(o) if o < neu && neu - o < 2 => {
                        unchanged.push(hinweis(
                            name,
                            "fits",
                            format!(
                                "gpu_layers {o} passt schon (weniger als zwei Schichten unter der Empfehlung {neu})."
                            ),
                        ));
                    }
                    _ => felder.push(Feld {
                        field: "managed.gpu_layers",
                        old: gpu_alt,
                        new: json!(neu),
                        reason: platzierung.clone(),
                    }),
                }
            }
            (_, _) if alt_alle => {}
            (neu, _) => felder.push(Feld {
                field: "managed.gpu_layers",
                old: gpu_alt,
                new: neu.clone(),
                reason: format!("Alle Schichten passen auf die GPU. {platzierung}"),
            }),
        }
        if r.cpu_moe != v.cpu_moe {
            if v.cpu_moe > r.cpu_moe && v.cpu_moe - r.cpu_moe < 2 {
                unchanged.push(hinweis(
                    name,
                    "fits",
                    format!(
                        "cpu_moe {} passt schon (weniger als zwei Schichten über der Empfehlung {}).",
                        v.cpu_moe, r.cpu_moe
                    ),
                ));
            } else {
                felder.push(Feld {
                    field: "managed.cpu_moe",
                    old: json!(v.cpu_moe),
                    new: json!(r.cpu_moe),
                    reason: platzierung,
                });
            }
        }
        if felder.is_empty() {
            Ok(Ausgang::Passt)
        } else {
            Ok(Ausgang::Aenderungen(felder))
        }
    };
    match kern(&mut unchanged) {
        Ok(ausgang) => Empfehlung { ausgang, unchanged },
        Err(nb) => {
            let code = if nb.code == "extra_args_unrated" {
                "extra_args_unrated"
            } else {
                "user_cache_type"
            };
            unchanged.push(hinweis(name, code, nb.text.clone()));
            Empfehlung {
                ausgang: Ausgang::NichtBewertbar {
                    code: nb.code,
                    text: nb.text,
                },
                unchanged,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(frei: Option<u64>) -> Hardware {
        Hardware {
            gpu_name: Some("RTX 4070".to_owned()),
            vram_gesamt_mib: frei.map(|_| 12282),
            vram_belegt_mib: frei.map(|f| 12282_u64.saturating_sub(f)),
            vram_frei_mib: frei,
            ram_gesamt_mib: 126_000,
            ram_verfuegbar_mib: 100_000,
            threads: 32,
        }
    }

    /// qwen3-coder:30b (MoE, 48 Schichten) wie in der Messreihe der Spec.
    fn moe30() -> GgufInfo {
        GgufInfo {
            version: 3,
            architektur: "qwen3moe".to_owned(),
            name: None,
            schichten: 48,
            experten: 128,
            experten_aktiv: 8,
            kontext: 262_144,
            embedding: 2048,
            koepfe: 32,
            kv_koepfe: 4,
            kopf_dim: 128,
            quant: "Q4_K_M".to_owned(),
            datei_bytes: 18 << 30,
            tensoren: 100,
        }
    }

    fn dicht(gib: u64, schichten: u64) -> GgufInfo {
        GgufInfo {
            experten: 0,
            experten_aktiv: 0,
            schichten,
            datei_bytes: gib << 30,
            ..moe30()
        }
    }

    fn server(ctx: u32, gl: GpuSchichten, moe: u32) -> Verwaltet {
        let mut v = Verwaltet::neu("/m/x.gguf");
        v.ctx = ctx;
        v.gpu_layers = gl;
        v.cpu_moe = moe;
        v
    }

    fn felder(e: &Empfehlung) -> Vec<(&'static str, Value, Value)> {
        match &e.ausgang {
            Ausgang::Aenderungen(f) => f
                .iter()
                .map(|f| (f.field, f.old.clone(), f.new.clone()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn neu<'a>(f: &'a [(&'static str, Value, Value)], feld: &str) -> Option<&'a Value> {
        f.iter().find(|(n, _, _)| *n == feld).map(|(_, _, n)| n)
    }

    /// Wendet die Aenderungen auf eine Kopie des Servers an.
    fn angewandt(v: &Verwaltet, f: &[(&'static str, Value, Value)]) -> Verwaltet {
        let mut w = serde_json::to_value(v).unwrap();
        for (feld, _, n) in f {
            w[feld.strip_prefix("managed.").unwrap()] = n.clone();
        }
        serde_json::from_value(w).unwrap()
    }

    #[test]
    fn ungeschickte_werte_werden_gesetzt_wie_in_der_messreihe() {
        let v = server(131_072, GpuSchichten::Zahl(99), 0);
        let e = empfehlen("q30", &v, &hw(Some(10_311)), &moe30(), None, Ziel::Balanced);
        let f = felder(&e);
        assert_eq!(neu(&f, "managed.ctx"), Some(&json!(32768)));
        assert_eq!(neu(&f, "managed.cache_type_k"), Some(&json!("q8_0")));
        assert_eq!(neu(&f, "managed.cache_type_v"), Some(&json!("q8_0")));
        // 99 Schichten gelten als „alle“: keine Zeile fuer gpu_layers.
        assert!(neu(&f, "managed.gpu_layers").is_none());
        // Messreihe (12 GB, 32k, q8_0): cpu_moe 28 und 33 laufen, 28 nur knapp.
        let moe = neu(&f, "managed.cpu_moe").and_then(Value::as_u64).unwrap();
        assert!((29..=35).contains(&moe), "{moe}");
        assert!(f.iter().all(|(n, _, _)| n.starts_with("managed.")));
    }

    #[test]
    fn die_empfehlung_ist_idempotent_und_nie_ueber_dem_budget() {
        for frei in [3_000, 6_000, 10_311, 20_000, 40_000] {
            for ziel in [Ziel::Speed, Ziel::Balanced, Ziel::Context] {
                let h = hw(Some(frei));
                let v = server(131_072, GpuSchichten::Zahl(99), 0);
                let e = empfehlen("s", &v, &h, &moe30(), None, ziel);
                let ergebnis = match e.ausgang {
                    Ausgang::Aenderungen(_) => angewandt(&v, &felder(&e)),
                    Ausgang::Passt => v.clone(),
                    Ausgang::ZuGross { .. } | Ausgang::NichtBewertbar { .. } => continue,
                };
                // Die uebernommene Einstellung passt: nie too_large, und ein zweiter Lauf aendert nichts.
                let r = passung::rechnen(
                    &h,
                    &moe30(),
                    &Eingabe {
                        ziel_ctx: ergebnis.ctx,
                        cache_k: ergebnis.cache_type_k.as_deref(),
                        cache_v: ergebnis.cache_type_v.as_deref(),
                        flash_attn: ergebnis.flash_attn,
                        entwurf: None,
                        extra_args: &[],
                    },
                )
                .unwrap();
                assert_ne!(r.fit, Passung::TooLarge, "{frei} {ziel:?}");
                assert!(
                    r.cpu_moe <= ergebnis.cpu_moe,
                    "cpu_moe {} unter dem Bedarf {} ({frei}, {ziel:?})",
                    ergebnis.cpu_moe,
                    r.cpu_moe
                );
                let zweite = empfehlen("s", &ergebnis, &h, &moe30(), None, ziel);
                assert_eq!(zweite.ausgang, Ausgang::Passt, "{frei} {ziel:?}");
            }
        }
    }

    #[test]
    fn kleines_modell_bleibt_f16_und_voll_auf_der_gpu() {
        let v = server(8192, GpuSchichten::Auto, 0);
        let e = empfehlen(
            "k",
            &v,
            &hw(Some(10_311)),
            &dicht(4, 36),
            None,
            Ziel::Balanced,
        );
        let f = felder(&e);
        assert_eq!(neu(&f, "managed.ctx"), Some(&json!(32768)));
        // f16 passt schon voll: kein Cache-Wechsel (O2), keine Auslagerung.
        assert!(neu(&f, "managed.cache_type_k").is_none());
        assert!(neu(&f, "managed.cpu_moe").is_none() && neu(&f, "managed.gpu_layers").is_none());
    }

    #[test]
    fn dichtes_grosses_modell_teilt_schichten() {
        let v = server(32_768, GpuSchichten::Auto, 0);
        let e = empfehlen(
            "g",
            &v,
            &hw(Some(10_311)),
            &dicht(30, 60),
            None,
            Ziel::Balanced,
        );
        let f = felder(&e);
        let n = neu(&f, "managed.gpu_layers")
            .and_then(Value::as_u64)
            .unwrap();
        assert!(n > 0 && n < 60, "{n}");
    }

    #[test]
    fn pendeln_wird_vermieden_nur_auf_der_sicheren_seite() {
        let h = hw(Some(10_311));
        // Kontext knapp unter der Empfehlung bleibt (weniger Speicher), eine Stufe drueber nicht.
        let e = empfehlen(
            "p",
            &server(30_000, GpuSchichten::Auto, 40),
            &h,
            &moe30(),
            None,
            Ziel::Balanced,
        );
        assert!(neu(&felder(&e), "managed.ctx").is_none(), "{e:?}");
        assert!(e.unchanged.iter().any(|h| h.code == "fits"));
        let e = empfehlen(
            "p",
            &server(40_000, GpuSchichten::Auto, 40),
            &h,
            &moe30(),
            None,
            Ziel::Balanced,
        );
        assert_eq!(neu(&felder(&e), "managed.ctx"), Some(&json!(32768)));
        // cpu_moe: ein Wert knapp ueber der Empfehlung bleibt, knapp darunter wird angehoben.
        let rec = {
            let e = empfehlen(
                "p",
                &server(32_768, GpuSchichten::Auto, 0),
                &h,
                &moe30(),
                None,
                Ziel::Balanced,
            );
            neu(&felder(&e), "managed.cpu_moe")
                .and_then(Value::as_u64)
                .unwrap() as u32
        };
        let mut v = server(32_768, GpuSchichten::Auto, rec + 1);
        v.cache_type_k = Some("q8_0".to_owned());
        v.cache_type_v = Some("q8_0".to_owned());
        let e = empfehlen("p", &v, &h, &moe30(), None, Ziel::Balanced);
        assert_eq!(e.ausgang, Ausgang::Passt, "{e:?}");
        v.cpu_moe = rec - 1;
        let e = empfehlen("p", &v, &h, &moe30(), None, Ziel::Balanced);
        assert_eq!(neu(&felder(&e), "managed.cpu_moe"), Some(&json!(rec)));
    }

    #[test]
    fn nutzergesetzte_typen_und_extra_args_und_entwurf() {
        let h = hw(Some(10_311));
        // Beide q8_0: bleiben, ohne Hinweis `user_cache_type`.
        let mut v = server(32_768, GpuSchichten::Auto, 0);
        v.cache_type_k = Some("q8_0".to_owned());
        v.cache_type_v = Some("q8_0".to_owned());
        let e = empfehlen("u", &v, &h, &moe30(), None, Ziel::Balanced);
        assert!(!e.unchanged.iter().any(|h| h.code == "user_cache_type"));
        assert!(neu(&felder(&e), "managed.cache_type_k").is_none());
        // Gemischt: bleibt mit Hinweis.
        v.cache_type_k = Some("f16".to_owned());
        let e = empfehlen("u", &v, &h, &moe30(), None, Ziel::Balanced);
        assert!(e.unchanged.iter().any(|h| h.code == "user_cache_type"));
        assert!(neu(&felder(&e), "managed.cache_type_v").is_none());
        // Jede speicherwirksame Option: nicht bewertbar, keine Zeile.
        for opt in [
            "--cpu-moe",
            "--no-kv-offload",
            "-nkvo",
            "-b",
            "-ub",
            "--swa-full",
            "-sm",
            "-mg",
        ] {
            let mut v = server(131_072, GpuSchichten::Zahl(99), 0);
            v.extra_args = vec![opt.to_owned()];
            let e = empfehlen("u", &v, &h, &moe30(), None, Ziel::Balanced);
            assert!(
                matches!(
                    e.ausgang,
                    Ausgang::NichtBewertbar {
                        code: "extra_args_unrated",
                        ..
                    }
                ),
                "{opt}"
            );
            assert!(e.unchanged.iter().any(|h| h.code == "extra_args_unrated"));
        }
        // Entwurfsmodell zaehlt in die Rechnung (mehr Auslagerung), wird aber nie geaendert.
        let ohne = empfehlen(
            "u",
            &server(131_072, GpuSchichten::Auto, 0),
            &h,
            &moe30(),
            None,
            Ziel::Balanced,
        );
        let mut mit_v = server(131_072, GpuSchichten::Auto, 0);
        mit_v.draft_model = Some("/m/d.gguf".to_owned());
        let draft = dicht(2, 28);
        let mit = empfehlen("u", &mit_v, &h, &moe30(), Some(&draft), Ziel::Balanced);
        let moe = |e: &Empfehlung| {
            neu(&felder(e), "managed.cpu_moe")
                .and_then(Value::as_u64)
                .unwrap()
        };
        assert!(moe(&mit) > moe(&ohne));
        assert!(neu(&felder(&mit), "managed.draft_model").is_none());
        assert!(mit.unchanged.iter().any(|h| h.code == "draft_model_kept"));
    }

    #[test]
    fn ohne_gpu_zu_gross_und_modellkontext_gekappt() {
        let v = server(131_072, GpuSchichten::Zahl(99), 0);
        let e = empfehlen("n", &v, &hw(None), &moe30(), None, Ziel::Balanced);
        assert!(matches!(
            e.ausgang,
            Ausgang::NichtBewertbar {
                code: "gpu_unavailable",
                ..
            }
        ));
        let e = empfehlen(
            "n",
            &v,
            &hw(Some(10_311)),
            &dicht(400, 80),
            None,
            Ziel::Balanced,
        );
        assert!(matches!(e.ausgang, Ausgang::ZuGross { .. }), "{e:?}");
        // Modell mit kleinem Kontext: der Wunsch wird gekappt, der Grund nennt es.
        let mut klein = dicht(2, 24);
        klein.kontext = 8192;
        let e = empfehlen(
            "n",
            &server(65_536, GpuSchichten::Auto, 0),
            &hw(Some(10_311)),
            &klein,
            None,
            Ziel::Context,
        );
        let Ausgang::Aenderungen(f) = e.ausgang else {
            panic!("{e:?}")
        };
        assert_eq!(f[0].new, json!(8192));
        assert!(
            f[0].reason.contains("unterstützt höchstens 8192"),
            "{}",
            f[0].reason
        );
    }

    #[test]
    fn ziel_parse_und_wunsch() {
        for (n, c) in [("speed", 16384), ("balanced", 32768), ("context", 65536)] {
            let z = Ziel::parse(n).unwrap();
            assert_eq!((z.name(), z.wunsch_ctx()), (n, c));
        }
        assert!(Ziel::parse("").is_none() && Ziel::parse("Speed").is_none());
    }
}
