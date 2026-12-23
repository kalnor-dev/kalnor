//! Gemeinsame Effort-Stufen (`--effort`) und ihre Abbildung je Backend.
//!
//! Stufen fuer alle Backends: `low`, `medium`, `high`, `xhigh`, `max`. Was ein
//! Backend nicht abbilden kann, ist ein Bedienfehler (kein stilles Ignorieren):
//!
//! | Backend | Abbildung |
//! |---|---|
//! | claude | `claude --effort low\|medium\|high\|xhigh\|max` |
//! | codex | `-c model_reasoning_effort="..."` fuer `low\|medium\|high\|xhigh`; `max` nicht |
//! | agy | `agy --effort low\|medium\|high\|xhigh\|max` |
//! | local | `reasoning_effort` (wie `--reasoning`) fuer `low\|medium\|high`, nur wenn der Server es kennt |
//! | deepseek, kimi | keine Stufe: der Provider-Adapter sendet bisher kein `reasoning_effort` (`models[].reasoning` ist `null`) |
//! | anthropic-api | `output_config.effort` mit den Stufen aus `models[].reasoning.levels` des Modells |
//!
//! Codex laeuft mit `--ignore-user-config`: `~/.codex/config.toml`
//! (`model_reasoning_effort`) greift in der Huelle nicht. Nur dieser Schalter wirkt.

use crate::backend::Backend;
use crate::fehler::Fehler;

/// Alle gemeinsamen Stufen.
pub const STUFEN: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Stufen, die ein Backend abbilden kann. Bei Registry-Anbietern vom Protokoll
/// `anthropic_messages` ist es die Vereinigung der `models[].reasoning.levels` des Eintrags.
#[must_use]
pub fn stufen_fuer(backend: Backend) -> &'static [&'static str] {
    static ANBIETER: std::sync::Mutex<Vec<(&'static str, &'static [&'static str])>> =
        std::sync::Mutex::new(Vec::new());
    match backend {
        Backend::Claude => &["low", "medium", "high", "xhigh", "max"],
        Backend::Codex => &["low", "medium", "high", "xhigh"],
        Backend::Agy => &["low", "medium", "high", "xhigh", "max"],
        Backend::Lokal => &["low", "medium", "high"],
        Backend::Anbieter(_) => {
            // Je Backend einmal berechnet und fuer den Prozess gehalten (hoechstens 64 Anbieter,
            // R11); der Router erwartet eine `'static`-Liste.
            let mut cache = ANBIETER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, liste)) = cache.iter().find(|(name, _)| *name == backend.name()) {
                return liste;
            }
            let liste: &'static [&'static str] =
                Box::leak(stufen_fuer_modell(backend, None).into_boxed_slice());
            cache.push((backend.name(), liste));
            liste
        }
    }
}

/// Wie [`stufen_fuer`], bei einem gelisteten Modell nur dessen `reasoning.levels`.
#[must_use]
pub fn stufen_fuer_modell(backend: Backend, modell: Option<&str>) -> Vec<&'static str> {
    match backend {
        Backend::Claude | Backend::Agy => STUFEN.to_vec(),
        Backend::Codex => vec!["low", "medium", "high", "xhigh"],
        Backend::Lokal => vec!["low", "medium", "high"],
        // `openai_chat`-Anbieter: der Adapter sendet kein `reasoning_effort`, `models[].reasoning`
        // ist dort `null` (Test unten). `anthropic_messages` sendet `output_config.effort` aus
        // den Stufen des Modells.
        Backend::Anbieter(_) => {
            let Some(eintrag) = backend
                .eintrag()
                .filter(|a| a.protocol == crate::anbieter::Protokoll::AnthropicMessages)
            else {
                return Vec::new();
            };
            let gewaehlt = modell.and_then(|id| eintrag.models.iter().find(|m| m.id == id));
            let levels: Vec<&str> = match gewaehlt {
                Some(m) => m
                    .reasoning
                    .iter()
                    .flat_map(|r| r.levels.iter().map(String::as_str))
                    .collect(),
                None => eintrag
                    .models
                    .iter()
                    .filter_map(|m| m.reasoning.as_ref())
                    .flat_map(|r| r.levels.iter().map(String::as_str))
                    .collect(),
            };
            STUFEN
                .iter()
                .copied()
                .filter(|stufe| levels.contains(stufe))
                .collect()
        }
    }
}

/// Prueft eine Stufe fuer ein Backend und liefert sie unveraendert zurueck.
/// Ob ein lokaler Server `reasoning_effort` kennt, prueft `run` zusaetzlich.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn die Stufe ungültig ist oder vom Backend nicht unterstützt wird.
pub fn pruefen(backend: Backend, stufe: &str) -> Result<(), Fehler> {
    pruefen_modell(backend, None, stufe)
}

/// Wie [`pruefen`] mit dem gewaehlten Modell (`run --model`): bei einem Registry-Anbieter
/// gelten die Stufen dieses Modells.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn `stufe` unbekannt ist, das Backend keinen
/// Effort unterstützt oder das Modell diese Stufe nicht anbietet.
pub fn pruefen_modell(backend: Backend, modell: Option<&str>, stufe: &str) -> Result<(), Fehler> {
    if !STUFEN.contains(&stufe) {
        return Err(Fehler::Bedienung(format!(
            "run: ungültiger Effort {stufe} (erlaubt: {})",
            STUFEN.join(", ")
        )));
    }
    let erlaubt = stufen_fuer_modell(backend, modell);
    if erlaubt.is_empty() {
        return Err(Fehler::Bedienung(format!(
            "run: {} kennt keinen Effort; --effort gibt es nur mit claude, codex, agy, local und anthropic-api",
            backend.name()
        )));
    }
    if !erlaubt.contains(&stufe) {
        return Err(Fehler::Bedienung(format!(
            "run: {} kennt den Effort {stufe} nicht (erlaubt: {})",
            backend.name(),
            erlaubt.join(", ")
        )));
    }
    Ok(())
}

/// Fuehrt `--effort` und das Alias `--reasoning` zusammen. Beide gesetzt und
/// verschieden ist ein Fehler; `--reasoning off` bleibt `--reasoning` allein.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn `--effort` und `--reasoning` beide gesetzt
/// sind und sich widersprechen (außer `--reasoning off`).
pub fn zusammenfuehren(
    effort: Option<&str>,
    reasoning: Option<&str>,
) -> Result<Option<String>, Fehler> {
    match (effort, reasoning) {
        (Some(e), Some(r)) if r != "off" && e != r => Err(Fehler::Bedienung(format!(
            "run: --effort {e} und --reasoning {r} widersprechen sich (--reasoning ist ein Alias für --effort bei local)"
        ))),
        (Some(e), _) => Ok(Some(e.to_owned())),
        (None, Some(r)) if r != "off" => Ok(Some(r.to_owned())),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbildung_je_backend() {
        for s in STUFEN {
            assert!(pruefen(Backend::Claude, s).is_ok(), "claude {s}");
            assert!(pruefen(Backend::Agy, s).is_ok(), "agy {s}");
        }
        for s in ["low", "medium", "high", "xhigh"] {
            assert!(pruefen(Backend::Codex, s).is_ok(), "codex {s}");
        }
        for s in ["low", "medium", "high"] {
            assert!(pruefen(Backend::Lokal, s).is_ok(), "local {s}");
        }
    }

    #[test]
    fn lauffaehige_anbieter_haben_kein_reasoning_im_eintrag() {
        for b in Backend::alle() {
            if let Some(a) = b
                .eintrag()
                .filter(|a| a.protocol == crate::anbieter::Protokoll::OpenaiChat)
            {
                assert!(
                    a.models.iter().all(|m| m.reasoning.is_none()),
                    "{}: Effort braucht Adapter-Support",
                    a.id
                );
                assert!(stufen_fuer(*b).is_empty());
            }
        }
    }

    #[test]
    fn anthropic_stufen_kommen_aus_den_levels_der_registry() {
        let api = Backend::anbieter("anthropic-api").unwrap();
        let eintrag = api.eintrag().unwrap();
        for modell in &eintrag.models {
            let levels: Vec<&str> = modell
                .reasoning
                .as_ref()
                .unwrap()
                .levels
                .iter()
                .map(String::as_str)
                .collect();
            assert_eq!(stufen_fuer_modell(api, Some(&modell.id)), levels);
            for stufe in STUFEN {
                assert_eq!(
                    pruefen_modell(api, Some(&modell.id), stufe).is_ok(),
                    levels.contains(&stufe)
                );
            }
        }
        // Ohne (oder mit unbekanntem) Modell: die Vereinigung aller Modelle des Eintrags.
        assert_eq!(
            stufen_fuer(api),
            stufen_fuer_modell(api, Some("gibtsnicht"))
        );
        assert!(!stufen_fuer(api).is_empty());
        assert!(pruefen(api, "ultra").is_err());
    }

    #[test]
    fn nicht_abbildbare_stufen_sind_bedienfehler_mit_deutscher_meldung() {
        let f = pruefen(Backend::Codex, "max").unwrap_err();
        assert_eq!(f.exit_code(), 2);
        assert!(
            f.to_string().contains("codex kennt den Effort max nicht"),
            "{f}"
        );
        assert!(pruefen(Backend::Lokal, "xhigh").is_err());
        assert!(pruefen(Backend::Lokal, "max").is_err());
        for b in ["deepseek", "kimi"].map(|n| Backend::anbieter(n).unwrap()) {
            let f = pruefen(b, "low").unwrap_err();
            assert_eq!(f.exit_code(), 2);
            assert!(f.to_string().contains("kennt keinen Effort"), "{f}");
        }
        assert!(
            pruefen(Backend::Claude, "ultra")
                .unwrap_err()
                .to_string()
                .contains("ungültiger Effort")
        );
    }

    #[test]
    fn effort_und_reasoning_alias() {
        assert_eq!(zusammenfuehren(None, None).unwrap(), None);
        assert_eq!(
            zusammenfuehren(Some("high"), None).unwrap().as_deref(),
            Some("high")
        );
        assert_eq!(
            zusammenfuehren(None, Some("low")).unwrap().as_deref(),
            Some("low")
        );
        assert_eq!(
            zusammenfuehren(Some("low"), Some("low"))
                .unwrap()
                .as_deref(),
            Some("low")
        );
        assert!(zusammenfuehren(Some("low"), Some("high")).is_err());
        // `--reasoning off` schaltet nur die geerbte Stufe ab, setzt aber keinen Effort.
        assert_eq!(zusammenfuehren(None, Some("off")).unwrap(), None);
        assert_eq!(
            zusammenfuehren(Some("high"), Some("off"))
                .unwrap()
                .as_deref(),
            Some("high")
        );
    }
}
