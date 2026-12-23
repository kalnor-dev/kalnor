//! CLI-Anteile von R22L: Argumente und Ausfuehrung von `local start|stop|status|bench|suggest`
//! sowie die verwalteten Optionen von `local add`.

use std::net::TcpListener;

use clap::Args;
use serde_json::json;

use super::Kategorie;
use super::gguf;
use super::hardware;
use super::konfig::{GpuSchichten, Verwaltet};
use super::lauf::{self, Art, StartErgebnis};
use super::messen::{self, Auftrag};
use super::ollama;
use super::vorschlag;
use crate::einstellungen::passung::KvTyp;
use crate::fehler::Fehler;
use crate::lokal::{self, Server};

/// Argumente von `kalnor local start`.
#[derive(Debug, Args)]
pub struct LocalStartArgs {
    /// Name des verwalteten Servers.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Hält einen anderen verwalteten Server auf derselben GPU an.
    #[arg(long)]
    pub replace: bool,
}

/// Argumente von `kalnor local stop`.
#[derive(Debug, Args)]
pub struct LocalStopArgs {
    /// Name des verwalteten Servers.
    #[arg(value_name = "NAME")]
    pub name: String,
}

/// Argumente von `kalnor local status`.
#[derive(Debug, Args)]
pub struct LocalStatusArgs {
    /// Name des verwalteten Servers; ohne Angabe alle.
    #[arg(value_name = "NAME")]
    pub name: Option<String>,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor local bench`.
#[derive(Debug, Args)]
pub struct LocalBenchArgs {
    /// Server, kommagetrennt; Standard: Ollama und alle verwalteten Server.
    #[arg(long, value_name = "NAMEN")]
    pub servers: Option<String>,
    /// Modell, z. B. qwen3:8b (bei Ollama der Name, bei verwalteten Servern der passende Eintrag).
    #[arg(long, value_name = "ID")]
    pub model: String,
    /// Länge des Prompts in Tokens (ungefähr).
    #[arg(long, value_name = "N", default_value_t = 1000)]
    pub prompt_tokens: u32,
    /// Zu erzeugende Tokens je Lauf.
    #[arg(long, value_name = "N", default_value_t = 128)]
    pub gen_tokens: u32,
    /// Anzahl der Läufe je Server.
    #[arg(long, value_name = "N", default_value_t = 3)]
    pub runs: u32,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor local suggest`.
#[derive(Debug, Args)]
pub struct LocalSuggestArgs {
    /// Modell: ollama:NAME:TAG, NAME:TAG oder absoluter Pfad zu einer .gguf-Datei.
    #[arg(long, value_name = "ID")]
    pub model: String,
    /// Cache-Typ für K und V (f16 oder q8_0), beeinflusst den Platzbedarf des Kontexts.
    #[arg(long, value_name = "TYP", default_value = "q8_0", value_parser = ["f16", "q8_0"])]
    pub cache_type: String,
    /// GPU-Index.
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub gpu: u32,
    /// Zielkontext in Tokens (256 bis 4194304); ohne Angabe der größte Kontext, der ganz in den VRAM passt.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(256..=4_194_304))]
    pub ctx: Option<u32>,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Optionen von `local add` fuer einen verwalteten llama.cpp-Server.
#[derive(Debug, Args, Default)]
pub struct VerwaltetArgs {
    /// Verwalteter llama.cpp-Server: ollama:NAME:TAG oder absoluter Pfad zu einer .gguf-Datei.
    #[arg(long, value_name = "MODELL")]
    pub model: Option<String>,
    /// Modellname, den der Server meldet (Standard: der Servername).
    #[arg(long, value_name = "NAME", requires = "model")]
    pub alias: Option<String>,
    /// Kontextlänge in Tokens (Standard 32768).
    #[arg(long, value_name = "N", requires = "model")]
    pub ctx: Option<u32>,
    /// Schichten auf der GPU: Zahl oder auto.
    #[arg(long, value_name = "N|auto", requires = "model")]
    pub gpu_layers: Option<String>,
    /// MoE-Experten der ersten N Schichten im RAM (--n-cpu-moe).
    #[arg(long, value_name = "N", requires = "model")]
    pub cpu_moe: Option<u32>,
    /// Flash Attention: on oder off (Standard on).
    #[arg(long, value_name = "on|off", value_parser = ["on", "off"], requires = "model")]
    pub flash_attn: Option<String>,
    /// Cache-Typ für K (z. B. q8_0).
    #[arg(long, value_name = "TYP", requires = "model")]
    pub cache_type_k: Option<String>,
    /// Cache-Typ für V (z. B. q8_0).
    #[arg(long, value_name = "TYP", requires = "model")]
    pub cache_type_v: Option<String>,
    /// CPU-Threads.
    #[arg(long, value_name = "N", requires = "model")]
    pub threads: Option<u32>,
    /// Entwurfsmodell für spekulatives Decoding (ollama:NAME:TAG oder Pfad).
    #[arg(long, value_name = "MODELL", requires = "model")]
    pub draft_model: Option<String>,
    /// Entwurfstokens je Schritt (Standard 16).
    #[arg(long, value_name = "N", requires = "model")]
    pub draft_max: Option<u32>,
    /// Minuten ohne Anfrage bis zum Anhalten, 0 = nie (Standard 15).
    #[arg(long, value_name = "MIN", requires = "model")]
    pub idle_stop_min: Option<u32>,
    /// GPU-Index (Standard 0).
    #[arg(long, value_name = "N", requires = "model")]
    pub gpu: Option<u32>,
    /// Zusätzliche llama-server-Option aus der Erlaubtliste (wiederholbar, Wert als eigenes --extra-arg).
    #[arg(
        long = "extra-arg",
        value_name = "ARG",
        allow_hyphen_values = true,
        requires = "model"
    )]
    pub extra_arg: Vec<String>,
}

impl VerwaltetArgs {
    /// Baut die Konfiguration; `None`, wenn kein `--model` gegeben ist.
    ///
    /// # Errors
    /// Gibt `Fehler::Bedienung` zurueck, wenn `--gpu-layers` weder `auto` noch eine Zahl ist.
    pub fn verwaltet(&self) -> Result<Option<Verwaltet>, Fehler> {
        let Some(modell) = &self.model else {
            return Ok(None);
        };
        let mut v = Verwaltet::neu(modell);
        v.alias.clone_from(&self.alias);
        if let Some(c) = self.ctx {
            v.ctx = c;
        }
        if let Some(g) = &self.gpu_layers {
            v.gpu_layers = if g == "auto" {
                GpuSchichten::Auto
            } else {
                GpuSchichten::Zahl(g.parse().map_err(|_| {
                    Fehler::Bedienung(format!(
                        "local add: --gpu-layers {g:?}: Zahl oder auto erwartet"
                    ))
                })?)
            };
        }
        v.cpu_moe = self.cpu_moe.unwrap_or(0);
        v.flash_attn = self.flash_attn.as_deref() != Some("off");
        v.cache_type_k.clone_from(&self.cache_type_k);
        v.cache_type_v.clone_from(&self.cache_type_v);
        v.threads = self.threads;
        v.draft_model.clone_from(&self.draft_model);
        if let Some(d) = self.draft_max {
            v.draft_max = d;
        }
        if let Some(i) = self.idle_stop_min {
            v.idle_stop_min = i;
        }
        v.gpu = self.gpu.unwrap_or(0);
        v.extra_args.clone_from(&self.extra_arg);
        Ok(Some(v))
    }
}

/// Erster freier Port ab 8091, den noch kein konfigurierter Server nutzt.
///
/// # Errors
/// Gibt `Fehler::Llama(Kategorie::Belegt, ...)` zurueck, wenn kein Port in `8091..8191` frei ist.
pub fn freier_port(vorhanden: &[Server]) -> Result<u16, Fehler> {
    let belegt: Vec<u16> = vorhanden
        .iter()
        .filter_map(|s| super::konfig::port_aus_url(&s.base_url).ok())
        .collect();
    (8091..8191)
        .find(|p| !belegt.contains(p) && TcpListener::bind(("127.0.0.1", *p)).is_ok())
        .ok_or_else(|| {
            Fehler::Llama(
                Kategorie::Belegt,
                "local: kein freier Port 8091..8190".to_owned(),
            )
        })
}

/// Baut den Eintrag eines verwalteten Servers; ohne Adresse mit dem ersten freien Port.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn keine URL angegeben ist und kein freier Port verfuegbar ist.
pub fn verwalteten_server(
    name: &str,
    url: Option<String>,
    v: Verwaltet,
    gespeichert: &[Server],
) -> Result<Server, Fehler> {
    let base_url = match url {
        Some(u) => u,
        None => format!("http://127.0.0.1:{}/v1", freier_port(gespeichert)?),
    };
    Ok(Server {
        name: name.to_owned(),
        kind: "llamacpp".to_owned(),
        base_url,
        managed: Some(v),
    })
}

/// Legt einen verwalteten Server in der Konfiguration an (Adresse optional). Ein gleichnamiger
/// Eintrag wird nur mit `ersetzen` ersetzt (E12).
///
/// # Errors
/// Gibt [`lokal::HinzuFehler`] zurueck, wenn die Portwahl, Validierung oder das Speichern
/// fehlschlaegt oder der Servername ohne `ersetzen` schon existiert.
pub fn verwalteten_anlegen(
    name: &str,
    url: Option<String>,
    v: Verwaltet,
    ersetzen: bool,
) -> Result<(Server, lokal::Hinzu), lokal::HinzuFehler> {
    // Der Port wird unter der Listen-Sperre gewaehlt, die auch das Speichern umfasst: zwei
    // parallele Aufrufe ohne URL bekommen so nie denselben Port.
    lokal::hinzufuegen_mit(
        |gespeichert| verwalteten_server(name, url, v, gespeichert),
        ersetzen,
    )
}

fn zustand_zeile(z: &lauf::Zustand) -> String {
    format!(
        "{}  {}{}{}",
        sicher(&z.name),
        z.state.text(),
        z.pid.map_or(String::new(), |p| format!("  PID {p}")),
        z.port.map_or(String::new(), |p| format!("  Port {p}"))
    )
}

/// Zeilen der Textausgabe von `local status` fuer einen Server. Das Log stammt von
/// `llama-server` (Fremdprogramm), jede Logzeile bleibt eine Zeile.
fn status_zeilen(z: &lauf::Zustand, mit_log: bool) -> Vec<String> {
    let mut zeilen = vec![zustand_zeile(z)];
    if mit_log && z.state != Art::Bereit {
        zeilen.extend(
            z.log_tail
                .iter()
                .map(|zeile| format!("  {}", sicher(zeile))),
        );
    }
    zeilen
}

/// Fremdtext (Server, GGUF-Metadaten, `nvidia-smi`, Log von `llama-server`) fuer die
/// Terminalausgabe: keine Steuerzeichen, keine vorgetaeuschten Zeilen.
fn sicher(text: &str) -> std::borrow::Cow<'_, str> {
    crate::terminal::terminal_sicher_zeile(text)
}

/// Normalisiert eine Modellangabe fuer `suggest`: unpraefixiert heisst Ollama.
#[must_use]
pub fn modell_normalisieren(id: &str) -> String {
    if id.starts_with("ollama:") || id.starts_with('/') {
        id.to_owned()
    } else {
        format!("ollama:{id}")
    }
}

/// Ergebnis von `suggest`.
pub struct Empfehlung {
    /// Gemessene Hardware-Eckdaten.
    pub hardware: hardware::Hardware,
    /// Aus der GGUF-Datei gelesene Modell-Metadaten.
    pub modell: gguf::GgufInfo,
    /// Berechneter Konfigurationsvorschlag.
    pub vorschlag: vorschlag::Vorschlag,
    /// Aufgeloester Pfad der GGUF-Modelldatei.
    pub modell_datei: std::path::PathBuf,
    /// Verwendeter KV-Cache-Typ.
    pub cache_type: String,
}

/// Hoechstens so viele Auswertungen zugleich je Prozess.
const MAX_AUSWERTUNGEN: usize = 2;
static AUSWERTUNGEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Zaehlt eine laufende Auswertung; `None`, wenn das Limit erreicht ist.
struct Auswertung;

impl Auswertung {
    fn nehmen() -> Option<Self> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        #[allow(deprecated)] // MSRV 1.95: try_update erst ab Rust 1.100 stabil.
        AUSWERTUNGEN
            .fetch_update(AcqRel, Acquire, |n| (n < MAX_AUSWERTUNGEN).then_some(n + 1))
            .ok()
            .map(|_| Self)
    }
}

impl Drop for Auswertung {
    fn drop(&mut self) {
        AUSWERTUNGEN.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Liest GGUF-Kopf und Hardware und berechnet die Empfehlung.
///
/// # Errors
/// Gibt `Fehler::Llama` zurueck, wenn das Parallelitaetslimit erreicht ist, die Modell-Datei
/// nicht aufgeloest werden kann oder der GGUF-Kopf ungueltig ist.
pub fn empfehlen(
    modell: &str,
    cache_type: &str,
    gpu: u32,
    ctx: Option<u32>,
) -> Result<Empfehlung, Fehler> {
    let _zaehler = Auswertung::nehmen().ok_or_else(|| {
        Fehler::Llama(
            Kategorie::Belegt,
            "local suggest: zu viele gleichzeitige Auswertungen, später erneut versuchen"
                .to_owned(),
        )
    })?;
    let angabe = modell_normalisieren(modell);
    let datei = ollama::modell_datei_kategorisiert(&angabe)
        .map(|g| g.pfad)
        .map_err(|(k, f)| Fehler::Llama(k, format!("local suggest: {f}")))?;
    let info = gguf::datei_lesen(&datei).map_err(|f| {
        Fehler::Llama(
            Kategorie::ModellUngueltig,
            format!("local suggest: GGUF: {f}"),
        )
    })?;
    let hw = hardware::erkennen(gpu);
    let cache = KvTyp::parse(cache_type).unwrap_or(KvTyp::Q8_0);
    let v = vorschlag::berechnen(&hw, &info, cache, ctx);
    Ok(Empfehlung {
        hardware: hw,
        modell: info,
        vorschlag: v,
        modell_datei: datei,
        cache_type: cache_type.to_owned(),
    })
}

/// JSON der Empfehlung (CLI und Web).
#[must_use]
pub fn empfehlung_json(e: &Empfehlung) -> serde_json::Value {
    json!({"hardware": e.hardware, "model": e.modell, "suggestion": e.vorschlag,
           "cache_type": e.cache_type})
}

/// Textausgabe von `local suggest`. `general.name` stammt aus der (oft heruntergeladenen)
/// GGUF-Datei, der GPU-Name von `nvidia-smi`; beide sind Fremdtext. Architektur (nur
/// `[A-Za-z0-9_-]`, `gguf::lesen`), Quantisierung (feste Tabelle) und die Begruendungen
/// (nur Zahlen und feste Saetze) sind validiert.
fn empfehlung_text(e: &Empfehlung) -> String {
    let mut t = format!("Hardware: {}\n", sicher(&e.hardware.kennung()));
    t.push_str(&format!(
        "Modell: {} ({} Schichten, {} Experten, {}, {:.1} GiB)\n\nVorschlag:\n  gpu_layers {}\n  cpu_moe {}\n  ctx {}\n  cache_type_k/v {}\n\nBegründung:\n",
        sicher(e.modell.name.as_deref().unwrap_or(&e.modell.architektur)),
        e.modell.schichten,
        e.modell.experten,
        e.modell.quant,
        e.modell.datei_bytes as f64 / 1024.0_f64.powi(3),
        e.vorschlag.gpu_layers.to_string().trim_matches('"'),
        e.vorschlag.cpu_moe,
        e.vorschlag.ctx,
        e.cache_type
    ));
    for z in &e.vorschlag.begruendung {
        t.push_str(&format!("  - {z}\n"));
    }
    t
}

/// Fuehrt die neuen `local`-Unterbefehle aus.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der ausgewaehlte Unterbefehl (Start, Stop, Status, Suggest,
/// Bench usw.) fehlschlaegt.
pub fn ausfuehren(befehl: crate::cli::LocalBefehl) -> Result<i32, Fehler> {
    use crate::cli::LocalBefehl;
    match befehl {
        LocalBefehl::Start(a) => {
            let (server, _) = lauf::verwalteten_laden(&a.name)?;
            match lauf::start(&server, a.replace, lauf::START_FRIST)? {
                StartErgebnis::Gestartet { sekunden } => {
                    println!("local: {} bereit nach {sekunden:.1} s", a.name);
                }
                StartErgebnis::SchonAktiv => println!("local: {} läuft bereits", a.name),
            }
        }
        LocalBefehl::Stop(a) => {
            lauf::verwalteten_laden(&a.name)?;
            if lauf::stop(&a.name)? {
                println!("local: {} angehalten", a.name);
            } else {
                println!("local: {} läuft nicht", a.name);
            }
        }
        LocalBefehl::Status(a) => {
            let liste: Vec<Server> = match &a.name {
                Some(n) => vec![lauf::verwalteten_laden(n)?.0],
                None => lokal::gespeichert()?
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|s| s.managed.is_some())
                    .collect(),
            };
            let zustaende = liste
                .iter()
                .map(lauf::status)
                .collect::<Result<Vec<_>, _>>()?;
            if a.json {
                println!(
                    "{}",
                    crate::terminal::json_zeile(&json!({"servers": zustaende}))?
                );
            } else if zustaende.is_empty() {
                println!("Keine verwalteten Server konfiguriert.");
            }
            if !a.json {
                for z in &zustaende {
                    for zeile in status_zeilen(z, a.name.is_some()) {
                        println!("{zeile}");
                    }
                }
            }
        }
        LocalBefehl::Bench(a) => {
            let auftrag = Auftrag {
                servers: crate::konfig::komma_liste(a.servers.as_deref()),
                model: a.model,
                prompt_tokens: a.prompt_tokens,
                gen_tokens: a.gen_tokens,
                runs: a.runs,
            };
            // Ctrl-C bricht die Messung ab (Aufraeumen inklusive).
            let abbruch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
                signal_hook::flag::register(signal, std::sync::Arc::clone(&abbruch))?;
            }
            let steuerung = messen::Steuerung::neu(abbruch, messen::GESAMTFRIST);
            let (hw, ergebnisse) = messen::messen(&auftrag, &steuerung)?;
            if a.json {
                println!(
                    "{}",
                    crate::terminal::json_zeile(&json!({"hardware": hw, "results": ergebnisse}))?
                );
            } else {
                print!("{}", messen::tabelle(&hw, &ergebnisse));
            }
            if ergebnisse.iter().all(|e| e.runs.is_empty()) {
                return Ok(1);
            }
        }
        LocalBefehl::Suggest(a) => {
            let e = empfehlen(&a.model, &a.cache_type, a.gpu, a.ctx)?;
            if a.json {
                println!("{}", crate::terminal::json_zeile(&empfehlung_json(&e))?);
            } else {
                print!("{}", empfehlung_text(&e));
            }
        }
        LocalBefehl::List(_) | LocalBefehl::Add(_) | LocalBefehl::Remove(_) => unreachable!(),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOESE: &str =
        "x\x1b[2J\x1b]52;c;ZXZpbA==\x07\u{9b}31m\u{202e}y\nlocal: fake  bereit\r\u{7f}";

    fn ohne_steuerzeichen(text: &str) {
        assert!(
            !text.chars().any(|c| c != '\n' && c.is_control()),
            "Steuerzeichen: {text:?}"
        );
        assert!(!text.contains('\u{202e}'), "Bidi: {text:?}");
    }

    #[test]
    fn status_filtert_das_log_des_fremdprogramms() {
        let z = lauf::Zustand {
            name: "llama".to_owned(),
            state: Art::Startet,
            pid: Some(1),
            port: Some(8091),
            model: None,
            log_tail: vec![BOESE.to_owned(), "zweite".to_owned()],
        };
        let zeilen = status_zeilen(&z, true);
        // Keine vorgetaeuschte Zeile: genau Kopf plus je eine Zeile je Logzeile.
        assert_eq!(zeilen.len(), 3, "{zeilen:?}");
        for zeile in &zeilen {
            assert!(!zeile.contains('\n'), "{zeile:?}");
            ohne_steuerzeichen(zeile);
        }
        assert!(zeilen[1].starts_with("  x"), "{zeilen:?}");
        // Ohne Namen kein Log.
        assert_eq!(status_zeilen(&z, false).len(), 1);
    }

    #[test]
    fn suggest_filtert_gguf_name_und_gpu_name() {
        let hw = hardware::Hardware {
            gpu_name: Some(BOESE.to_owned()),
            vram_gesamt_mib: Some(12000),
            vram_belegt_mib: Some(1),
            vram_frei_mib: Some(11999),
            ram_gesamt_mib: 32000,
            ram_verfuegbar_mib: 20000,
            threads: 8,
        };
        let modell = gguf::GgufInfo {
            version: 3,
            architektur: "llama".to_owned(),
            name: Some(BOESE.to_owned()),
            schichten: 32,
            experten: 0,
            experten_aktiv: 0,
            kontext: 4096,
            embedding: 4096,
            koepfe: 32,
            kv_koepfe: 8,
            kopf_dim: 128,
            quant: "Q4_K_M".to_owned(),
            datei_bytes: 4 << 30,
            tensoren: 10,
        };
        let vorschlag = vorschlag::berechnen(&hw, &modell, KvTyp::Q8_0, None);
        let e = Empfehlung {
            hardware: hw,
            modell,
            vorschlag,
            modell_datei: std::path::PathBuf::from("/x.gguf"),
            cache_type: "q8_0".to_owned(),
        };
        let text = empfehlung_text(&e);
        ohne_steuerzeichen(&text);
        let kopf: Vec<&str> = text.lines().take(2).collect();
        assert!(kopf[0].starts_with("Hardware: "), "{kopf:?}");
        assert!(kopf[1].starts_with("Modell: "), "{kopf:?}");
        // Der eingeschleuste Zeilenumbruch ist als `\n` sichtbar, keine echte Zeile.
        assert!(
            !text.lines().any(|z| z.starts_with("local: fake")),
            "{text}"
        );
        assert!(text.contains("\\n"));
    }

    #[test]
    fn auswertungen_sind_begrenzt() {
        let a = Auswertung::nehmen().unwrap();
        let b = Auswertung::nehmen().unwrap();
        assert!(Auswertung::nehmen().is_none());
        drop(a);
        let c = Auswertung::nehmen().unwrap();
        drop((b, c));
        assert_eq!(AUSWERTUNGEN.load(std::sync::atomic::Ordering::Acquire), 0);
    }
}
