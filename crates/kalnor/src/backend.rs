//! Auswahl des Backends fuer `run` und `selbsttest`.

use kalnor_sandbox::Vertraulichkeitsklasse;

use crate::fehler::Fehler;

use std::sync::OnceLock;

use kalnor_ledger::preise::PreisTabelle;

use crate::anbieter::{Anbieter, Eintrag, Herkunft, Registry};

/// Kennung eines Registry-Anbieters. Der Name gehoert der einmal je Prozess geladenen
/// Registry (`'static`), damit [`Backend`] `Copy` bleibt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnbieterId(&'static str);

impl AnbieterId {
    /// Die `id` des Registry-Eintrags.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.0
    }
}

/// Backend eines Laufs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// `claude -p` im Abo-Betrieb (Standard).
    Claude,
    /// `codex exec --json` im Abo-Betrieb.
    Codex,
    /// `agy -p --output-format stream-json` im Abo-Betrieb (Antigravity / Google).
    Agy,
    /// OpenAI-kompatibler Provider-Adapter fuer lokale OpenAI-kompatible Server (Ollama, Strata, LM Studio, llama.cpp).
    Lokal,
    /// Externer OpenAI-kompatibler Anbieter aus der Registry (`config/providers.v1.json`):
    /// heute `deepseek` und `kimi`.
    Anbieter(AnbieterId),
}

/// Die Registry eines Prozesses samt dem Grund, falls die Datei im Konfigordner unbrauchbar
/// war. Geladen wird einmal je Prozess.
struct Geladen {
    registry: Registry,
    /// Ladefehler der eigenen Datei (`providers.v1.json`, `prices.v3.json`); dann gilt nur die
    /// eingebettete Registry und eigene Anbieter sind nicht lauffaehig.
    fehler: Option<String>,
}

fn geladen() -> &'static Geladen {
    static GELADEN: OnceLock<Geladen> = OnceLock::new();
    GELADEN.get_or_init(|| {
        let (eingebettet, eingebettet_fehler) = match Registry::eingebettet_ungeprueft() {
            Ok(registry) => (registry, None),
            Err(fehler) => (
                Registry::leer(),
                Some(format!("embedded providers.v1.json invalid: {fehler}")),
            ),
        };
        let eingebettet = || eingebettet.clone();
        // Unit-Tests der Bibliothek lesen nie die echte Datei des Entwicklers; die eigene Datei
        // pruefen die Binary-Tests (`tests/anbieter.rs`, `tests/eigene_anbieter.rs`).
        let aus_datei = if cfg!(test) {
            Ok(None)
        } else {
            Registry::fuer_lauf()
        };
        match aus_datei {
            Ok(Some(registry)) => Geladen {
                registry,
                fehler: None,
            },
            // Keine eigene Datei: die eingebettete Registry ohne Schemapruefung (Startzeit).
            Ok(None) => Geladen {
                registry: eingebettet(),
                fehler: eingebettet_fehler,
            },
            // Eine kaputte Datei trifft nur eigene Anbieter: eingebettete laufen weiter.
            Err(fehler) => Geladen {
                registry: eingebettet(),
                fehler: Some(fehler),
            },
        }
    })
}

fn registry() -> &'static Registry {
    &geladen().registry
}

/// Ladefehler der eigenen Anbieterdatei, falls sie unbrauchbar ist (ohne Werte aus der Datei).
#[must_use]
pub fn registry_fehler() -> Option<&'static str> {
    geladen().fehler.as_deref()
}

/// Eintrag der Registry nach `id`; fuer das Lesen gespeicherter Laeufe.
#[must_use]
pub fn registry_anbieter(id: &str) -> Option<&'static Anbieter> {
    registry().finde(id).map(|e| &e.anbieter)
}

/// Inline-Preise und Preis-Aliase eigener Anbieter in eine Preistabelle uebernehmen
/// (`konfig::preise_geladen`).
pub fn eigene_preise_ergaenzen(tabelle: &mut PreisTabelle) {
    registry().preise_ergaenzen(tabelle);
}

/// Lauffaehige Anbieter in Registry-Reihenfolge: `openai_chat` und `anthropic_messages` aus
/// der eingebetteten Registry und aus der eigenen Datei.
fn lauffaehige() -> impl Iterator<Item = &'static Eintrag> {
    registry().eintraege().iter()
}

/// Optionale direkte API-Eintraege (`anthropic-api`, `openrouter`, `openai` sowie jeder
/// `anthropic_messages`-Eintrag) sind nur Routing-Kandidaten und Kontingentzeilen, wenn ihr
/// Schluessel konfiguriert ist: ohne Schluessel bleibt die Standard-Kandidatenliste
/// `claude, codex, agy, deepseek, kimi, local`. `--backend`, `Backend::parsen` und die
/// Pruefung der Leitern kennen sie immer.
fn konfiguriert(eintrag: &Eintrag) -> bool {
    let optional_eingebettet = eintrag.herkunft == Herkunft::Eingebettet
        && matches!(
            eintrag.anbieter.id.as_str(),
            "anthropic-api" | "openrouter" | "openai"
        );
    if !optional_eingebettet
        && eintrag.anbieter.protocol != crate::anbieter::Protokoll::AnthropicMessages
    {
        return true;
    }
    eintrag
        .anbieter
        .schluessel_aufloesen(eintrag.herkunft)
        .is_some()
}

impl Backend {
    /// Alle Backends in fester Reihenfolge (`claude`, `codex`, `agy`, Registry-Anbieter, `local`);
    /// die Kandidatenliste des Routings.
    #[must_use]
    pub fn alle() -> &'static [Backend] {
        static ALLE: OnceLock<Vec<Backend>> = OnceLock::new();
        ALLE.get_or_init(|| {
            let mut alle = vec![Backend::Claude, Backend::Codex, Backend::Agy];
            alle.extend(
                lauffaehige()
                    .filter(|e| konfiguriert(e))
                    .map(|e| Backend::Anbieter(AnbieterId(e.anbieter.id.as_str()))),
            );
            alle.push(Backend::Lokal);
            alle
        })
    }

    /// Namen aller waehlbaren Backends (Reihenfolge wie [`Backend::alle`], aber mit allen
    /// lauffaehigen Anbietern, auch dem unkonfigurierten `anthropic-api`); Quelle der festen
    /// Wertelisten in CLI und Slash-Befehlen und der Pruefung von Backend-Namen.
    #[must_use]
    pub fn namen() -> Vec<&'static str> {
        let mut namen = vec!["claude", "codex", "agy"];
        namen.extend(lauffaehige().map(|e| e.anbieter.id.as_str()));
        namen.push("local");
        namen
    }

    /// Backend eines Registry-Anbieters nach `id`; `None`, wenn die `id` nicht lauffaehig ist.
    #[must_use]
    pub fn anbieter(id: &str) -> Option<Backend> {
        lauffaehige()
            .find(|e| e.anbieter.id == id)
            .map(|e| Backend::Anbieter(AnbieterId(e.anbieter.id.as_str())))
    }

    /// Registry-Eintrag des Backends; `None` fuer claude, codex und local.
    #[must_use]
    pub fn eintrag(self) -> Option<&'static Anbieter> {
        self.registry_eintrag().map(|e| &e.anbieter)
    }

    fn registry_eintrag(self) -> Option<&'static Eintrag> {
        match self {
            Backend::Anbieter(id) => lauffaehige().find(|e| e.anbieter.id == id.0),
            _ => None,
        }
    }

    /// Herkunft des Registry-Eintrags (`embedded` oder eigene Datei); `None` fuer claude,
    /// codex und local.
    #[must_use]
    pub fn herkunft(self) -> Option<Herkunft> {
        self.registry_eintrag().map(|e| e.herkunft)
    }

    /// Provider-Profil des Backends fuer einen Lauf: Basis-URL und Schluesselvariable nach
    /// Herkunft des Eintrags (eingebettet: Ueberschreibungen nach K-C; eigene Datei: nur die
    /// eigene `base_url`, nach den Regeln des Laders).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn der Registry-Eintrag fehlt oder das Profil nicht erstellt werden kann.
    pub fn anbieter_profil(
        self,
        modell: String,
    ) -> Result<kalnor_provider::AnbieterProfil, String> {
        let eintrag = self
            .registry_eintrag()
            .ok_or_else(|| format!("provider {} missing", self.name()))?;
        eintrag.anbieter.profil(eintrag.herkunft, modell)
    }

    /// Standardmodell: `models[].default` des Registry-Eintrags, bei `agy` `gemini-pro-orchestrator-neon`, bei `local` der Ollama-Standard.
    #[must_use]
    pub fn standard_modell(self) -> Option<String> {
        match self {
            Backend::Claude | Backend::Codex => None,
            Backend::Agy => Some("gemini-pro-orchestrator-neon".to_owned()),
            Backend::Lokal => kalnor_provider::standard_modell_fuer("local"),
            Backend::Anbieter(_) => self
                .eintrag()
                .and_then(Anbieter::standard_modell)
                .map(str::to_owned),
        }
    }

    /// Name, wie er in CLI, Web und Ereignissen steht. Fruehere Laeufe
    /// stehen im Ledger noch als `lokal`; [`Backend::name_normalisiert`]
    /// bildet das beim Lesen auf `local` ab.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Backend::Claude => "claude",
            Backend::Codex => "codex",
            Backend::Agy => "agy",
            Backend::Lokal => "local",
            Backend::Anbieter(id) => id.0,
        }
    }

    /// Bildet einen gespeicherten Backend-Namen auf den heutigen ab
    /// (`lokal` -> `local`).
    #[must_use]
    pub fn name_normalisiert(name: &str) -> &str {
        if name == "lokal" { "local" } else { name }
    }

    /// Gibt an, ob das Backend den Provider-Adapter nutzt.
    #[must_use]
    pub fn ist_provider(self) -> bool {
        matches!(self, Backend::Lokal | Backend::Anbieter(_))
    }

    /// Vertraulichkeitsklasse des Backends. Registry-Anbieter sind `external` (`ApiExtern`);
    /// `subscription` ist erst nach F4 zugelassen.
    #[must_use]
    pub fn klasse(self) -> Vertraulichkeitsklasse {
        match self {
            Backend::Claude | Backend::Codex | Backend::Agy => Vertraulichkeitsklasse::AboCli,
            Backend::Anbieter(_) => Vertraulichkeitsklasse::ApiExtern,
            Backend::Lokal => Vertraulichkeitsklasse::LocalOnly,
        }
    }

    /// Parst `--backend`; ohne Angabe gilt claude.
    ///
    /// # Errors
    ///
    /// Gibt [`Fehler::Bedienung`] zurück, wenn ein unbekanntes Backend angegeben wurde.
    pub fn parsen(wert: Option<&str>) -> Result<Backend, Fehler> {
        match wert {
            None | Some("claude") => Ok(Backend::Claude),
            Some("codex") => Ok(Backend::Codex),
            Some("agy") => Ok(Backend::Agy),
            Some("local") => Ok(Backend::Lokal),
            Some(anderes) => Backend::anbieter(anderes).ok_or_else(|| {
                let namen = Backend::namen();
                let grund = registry_fehler().map_or_else(String::new, |f| {
                    format!("; custom providers are not usable: {f}")
                });
                Fehler::Bedienung(format!(
                    "unknown backend: {anderes} (allowed: {}){grund}",
                    namen.join(", ")
                ))
            }),
        }
    }

    /// Bestimmt das Backend eines CLI-/Chat-Aufrufs: explizites `--backend` gewinnt,
    /// sonst `default_backend` aus der aktiven `router.v1.json` (Rueckfall `claude`).
    /// In Bibliotheks-Unit-Tests ohne gesetztes `KALNOR_CONFIG` gilt immer die
    /// eingebettete Politik.
    ///
    /// # Errors
    ///
    /// Gibt [`Fehler::Bedienung`] zurück, wenn ein explizit angegebenes Backend unbekannt ist.
    pub fn fuer_aufruf(wert: Option<&str>) -> Result<Backend, Fehler> {
        if wert.is_some() {
            return Self::parsen(wert);
        }
        if cfg!(test) && std::env::var_os("KALNOR_CONFIG").is_none_or(|v| v.is_empty()) {
            return Ok(Backend::Claude);
        }
        Ok(standard_backend_aus_router().unwrap_or(Backend::Claude))
    }
}

fn standard_backend_aus_router_text(text: &str) -> Option<Backend> {
    let wert: serde_json::Value = serde_json::from_str(text).ok()?;
    let name = wert.get("default_backend")?.as_str()?;
    Backend::parsen(Some(name)).ok()
}

fn standard_backend_aus_router() -> Option<Backend> {
    let ueberschrieben = crate::konfig::router_override().ok().flatten();
    let text = ueberschrieben
        .as_deref()
        .unwrap_or(crate::konfig::router_eingebettet());
    standard_backend_aus_router_text(text)
}

#[cfg(test)]
mod tests {
    use super::Backend;
    use kalnor_sandbox::Vertraulichkeitsklasse;

    #[test]
    fn standard_ist_claude_und_codex_wird_erkannt() {
        assert_eq!(Backend::parsen(None).unwrap(), Backend::Claude);
        assert_eq!(Backend::parsen(Some("claude")).unwrap(), Backend::Claude);
        assert_eq!(Backend::parsen(Some("codex")).unwrap(), Backend::Codex);
        assert_eq!(Backend::parsen(Some("agy")).unwrap(), Backend::Agy);
        assert_eq!(Backend::parsen(Some("local")).unwrap(), Backend::Lokal);
        assert_eq!(
            Backend::Agy.standard_modell().as_deref(),
            Some("gemini-pro-orchestrator-neon")
        );
        assert_eq!(Backend::Agy.klasse(), Vertraulichkeitsklasse::AboCli);
        assert!(Backend::parsen(Some("gpt")).is_err());
    }

    #[test]
    fn eingebettete_anbieter_sind_lauffaehig() {
        for id in ["anthropic-api", "openrouter", "openai"] {
            assert!(super::registry_anbieter(id).is_some(), "{id}");
            assert!(Backend::anbieter(id).is_some(), "{id}");
            assert!(Backend::parsen(Some(id)).is_ok(), "{id}");
        }
        let f = Backend::parsen(Some("unknown-xyz"))
            .unwrap_err()
            .to_string();
        assert!(
            f.contains(
                "allowed: claude, codex, agy, deepseek, kimi, anthropic-api, openrouter, openai, local"
            ),
            "{f}"
        );
        let kimi = Backend::anbieter("kimi").unwrap();
        assert_eq!(kimi.name(), "kimi");
        assert_eq!(kimi.standard_modell().as_deref(), Some("kimi-k3.1-pro"));
        assert_eq!(Backend::parsen(Some("kimi")).unwrap(), kimi);
        assert_eq!(
            Backend::anbieter("openai")
                .unwrap()
                .standard_modell()
                .as_deref(),
            Some("gpt-5.4")
        );
        assert!(Backend::Claude.eintrag().is_none() && Backend::Lokal.eintrag().is_none());
    }

    #[test]
    fn herkunft_der_lauffaehigen_anbieter() {
        use crate::anbieter::Herkunft;
        assert_eq!(
            Backend::anbieter("deepseek").unwrap().herkunft(),
            Some(Herkunft::Eingebettet)
        );
        assert_eq!(Backend::Claude.herkunft(), None);
        assert_eq!(Backend::Lokal.herkunft(), None);
    }

    #[test]
    fn alle_backends_haben_stabile_namen() {
        // Ohne gesetzte Schluesselvariable ist `anthropic-api` kein Kandidat (die Testlaeufer
        // entfernen sie, S9), aber ein bekannter Name.
        let namen: Vec<&str> = Backend::alle().iter().map(|b| b.name()).collect();
        assert_eq!(
            namen,
            vec!["claude", "codex", "agy", "deepseek", "kimi", "local"]
        );
        assert_eq!(
            Backend::namen(),
            vec![
                "claude",
                "codex",
                "agy",
                "deepseek",
                "kimi",
                "anthropic-api",
                "openrouter",
                "openai",
                "local"
            ]
        );
        assert_eq!(Backend::name_normalisiert("lokal"), "local");
        assert_eq!(Backend::name_normalisiert("claude"), "claude");
    }

    #[test]
    fn lokal_ist_provider_und_klasse_local_only() {
        assert!(Backend::Lokal.ist_provider());
        assert_eq!(Backend::Lokal.klasse(), Vertraulichkeitsklasse::LocalOnly);
        assert_eq!(
            Backend::anbieter("deepseek").unwrap().klasse(),
            Vertraulichkeitsklasse::ApiExtern
        );
        assert_eq!(Backend::Claude.klasse(), Vertraulichkeitsklasse::AboCli);
    }

    #[test]
    fn standard_backend_aus_router_text_liest_nur_default_backend() {
        assert_eq!(
            super::standard_backend_aus_router_text(r#"{"default_backend":"agy"}"#),
            Some(Backend::Agy)
        );
        assert_eq!(
            super::standard_backend_aus_router_text(r#"{"default_backend":"local"}"#),
            Some(Backend::Lokal)
        );
        assert_eq!(super::standard_backend_aus_router_text(r#"{}"#), None);
        assert_eq!(
            super::standard_backend_aus_router_text(r#"{"default_backend":"unbekannt"}"#),
            None
        );
        assert_eq!(super::standard_backend_aus_router_text("kein json"), None);
    }
}
