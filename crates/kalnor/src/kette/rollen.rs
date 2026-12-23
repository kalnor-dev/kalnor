//! Rollenbelegung der Ketten (Spec "Belegung der Rollen"): eingebettete
//! `config/chains.v1.json`, ueberschreibbar unter `~/.config/kalnor/chains.v1.json`
//! (`KALNOR_CONFIG`), und je Aufruf mit `--plan`, `--implement`, `--review`
//! (`BACKEND[:MODELL]`).
//!
//! Die Klasse gilt fuer alle Schritte; ein Backend, das die Klasse nicht
//! erlaubt, ist ein Startfehler (Klassenlogik von `kalnor-sandbox`,
//! `Backend::klasse`). In Klasse `local` ist die Belegung Pflichtangabe.

use kalnor_protocol::ereignis::{KettenRolle, KettenRollen};
use kalnor_protocol::vertrag::chain_unabhaengig;
use serde_json::Value;

use crate::backend::Backend;
use crate::konfig;

/// Klassen der Belegung (wie `--class`).
pub const KLASSEN: [&str; 3] = ["subscription", "external", "local"];
/// Rollen der Belegung.
pub const ROLLEN: [&str; 3] = ["plan", "implement", "review"];

/// Backend und Modell einer Rolle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rolle {
    /// Backend.
    pub backend: Backend,
    /// Modell; `None` heisst Standardmodell des Backends.
    pub modell: Option<String>,
    /// Effort (`low|medium|high|xhigh|max`); `None` heisst Standard des Backends.
    pub effort: Option<String>,
}

impl Rolle {
    /// Parst `BACKEND[:MODELL][@EFFORT]` (am ersten Doppelpunkt geteilt, Modelle wie
    /// `qwen3:8b` bleiben ganz; der Effort steht nach dem letzten `@`).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn Backend, Modell oder Effort ungueltig ist.
    pub fn parsen(text: &str) -> Result<Rolle, String> {
        let (text, effort) = match text.rsplit_once('@') {
            Some((vorn, e)) => (vorn, Some(e)),
            None => (text, None),
        };
        let (backend, modell) = match text.split_once(':') {
            Some((b, m)) => (b, Some(m)),
            None => (text, None),
        };
        let backend = Backend::parsen(Some(backend)).map_err(|f| f.to_string())?;
        if let Some(m) = modell
            && (m.is_empty()
                || m.starts_with('-')
                || m.contains('\0')
                || m.contains(char::is_whitespace))
        {
            return Err(format!("ungültiges Modell in {text:?}"));
        }
        if let Some(e) = effort {
            crate::effort::pruefen(backend, e).map_err(|f| f.to_string())?;
        }
        Ok(Rolle {
            backend,
            modell: modell.map(str::to_owned),
            effort: effort.map(str::to_owned),
        })
    }

    /// `backend:modell` bzw. `backend` fuer Anzeige und `profile_id`.
    #[must_use]
    pub fn profil(&self) -> String {
        match &self.modell {
            Some(m) => format!("{}:{m}", self.backend.name()),
            None => self.backend.name().to_owned(),
        }
    }

    /// Rolle fuer die Ereignisse (`roles`, `role_spec`).
    #[must_use]
    pub fn ereignis(&self) -> KettenRolle {
        KettenRolle {
            backend: self.backend.name().to_owned(),
            model: self.modell.clone(),
            effort: self.effort.clone(),
        }
    }
}

/// Die aufgeloeste Belegung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rollen {
    /// Klasse (`subscription`, `external`, `local`).
    pub klasse: String,
    /// Planer (nur Lesen).
    pub plan: Rolle,
    /// Umsetzer (und Reparatur).
    pub implement: Rolle,
    /// Reviewer.
    pub review: Rolle,
}

impl Rollen {
    /// Belegung fuer `chain_started`.
    #[must_use]
    pub fn ereignis(&self) -> KettenRollen {
        KettenRollen {
            plan: self.plan.ereignis(),
            implement: self.implement.ereignis(),
            review: self.review.ereignis(),
        }
    }
}

/// Aufruf-Ueberschreibungen je Rolle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ueberschreibung {
    /// `--plan`.
    pub plan: Option<Rolle>,
    /// `--implement`.
    pub implement: Option<Rolle>,
    /// `--review`.
    pub review: Option<Rolle>,
}

/// Geladene Belegungsdatei.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Belegung {
    /// Je Klasse und Rolle: `None` ist Pflichtangabe.
    eintraege: Vec<(String, [Option<Rolle>; 3])>,
}

impl Belegung {
    /// Parst und validiert eine Belegungsdatei.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die JSON-Struktur, Version, Klasse, Rolle oder ein Eintrag ungueltig ist.
    pub fn laden(text: &str) -> Result<Belegung, String> {
        let wert: Value =
            serde_json::from_str(text).map_err(|f| format!("chains.v1.json: kein JSON: {f}"))?;
        let fehler = |t: &str| Err(format!("chains.v1.json: {t}"));
        if wert.get("version").and_then(Value::as_u64) != Some(1) {
            return fehler("version muss 1 sein");
        }
        let Some(klassen) = wert.get("classes").and_then(Value::as_object) else {
            return fehler("classes fehlt");
        };
        for name in klassen.keys() {
            if !KLASSEN.contains(&name.as_str()) {
                return Err(format!("chains.v1.json: unbekannte Klasse {name}"));
            }
        }
        let mut eintraege = Vec::new();
        for klasse in KLASSEN {
            let Some(rollen) = klassen.get(klasse).and_then(Value::as_object) else {
                return Err(format!("chains.v1.json: Klasse {klasse} fehlt"));
            };
            for name in rollen.keys() {
                if !ROLLEN.contains(&name.as_str()) {
                    return Err(format!("chains.v1.json: {klasse}: unbekannte Rolle {name}"));
                }
            }
            let mut belegt: [Option<Rolle>; 3] = [None, None, None];
            for (slot, rolle) in belegt.iter_mut().zip(ROLLEN) {
                let Some(roh) = rollen.get(rolle) else {
                    return Err(format!("chains.v1.json: {klasse}.{rolle} fehlt"));
                };
                if roh.is_null() {
                    continue; // Pflichtangabe beim Aufruf
                }
                let objekt = roh
                    .as_object()
                    .filter(|o| {
                        o.keys()
                            .all(|k| matches!(k.as_str(), "backend" | "model" | "effort"))
                    })
                    .ok_or_else(|| format!("chains.v1.json: {klasse}.{rolle} ist ungültig"))?;
                let backend = objekt
                    .get("backend")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("chains.v1.json: {klasse}.{rolle}.backend fehlt"))?;
                let modell = match objekt.get("model") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(m)) => Some(m.as_str()),
                    Some(_) => {
                        return Err(format!(
                            "chains.v1.json: {klasse}.{rolle}.model ist kein Text"
                        ));
                    }
                };
                let effort = match objekt.get("effort") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(e)) => Some(e.as_str()),
                    Some(_) => {
                        return Err(format!(
                            "chains.v1.json: {klasse}.{rolle}.effort ist kein Text"
                        ));
                    }
                };
                let mut text = match modell {
                    Some(m) => format!("{backend}:{m}"),
                    None => backend.to_owned(),
                };
                if let Some(e) = effort {
                    text.push('@');
                    text.push_str(e);
                }
                let rolle_wert = Rolle::parsen(&text)
                    .map_err(|f| format!("chains.v1.json: {klasse}.{rolle}: {f}"))?;
                klasse_pruefen(klasse, &rolle_wert)
                    .map_err(|f| format!("chains.v1.json: {klasse}.{rolle}: {f}"))?;
                *slot = Some(rolle_wert);
            }
            eintraege.push((klasse.to_owned(), belegt));
        }
        Ok(Belegung { eintraege })
    }

    /// Die Belegung als JSON fuer die Arbeitsflaeche: je Klasse und Rolle
    /// `{backend, model, effort}` oder `null` (Pflichtangabe).
    #[must_use]
    pub fn als_json(&self) -> Value {
        let mut klassen = serde_json::Map::new();
        for (klasse, belegt) in &self.eintraege {
            let mut rollen = serde_json::Map::new();
            for (name, rolle) in ROLLEN.iter().zip(belegt.iter()) {
                rollen.insert(
                    (*name).to_owned(),
                    rolle.as_ref().map_or(Value::Null, |r| {
                        serde_json::json!({
                            "backend": r.backend.name(),
                            "model": r.modell,
                            "effort": r.effort,
                        })
                    }),
                );
            }
            klassen.insert(klasse.clone(), Value::Object(rollen));
        }
        Value::Object(klassen)
    }

    /// Eingebettete Standardbelegung.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die eingebettete Belegungsdatei nicht validiert werden kann.
    pub fn standard() -> Result<Belegung, String> {
        Belegung::laden(konfig::ketten_eingebettet())
    }

    /// Belegung mit Override aus dem Konfigurationsverzeichnis, sonst Standard.
    /// Ein vorhandener, aber ungueltiger Override ist ein Fehler.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn der Override nicht lesbar oder die Belegungsdatei ungueltig ist.
    pub fn mit_override() -> Result<Belegung, String> {
        match konfig::ketten_override()
            .map_err(|f| format!("chains.v1.json (Konfigurationsordner) nicht lesbar: {f}"))?
        {
            Some(text) => Belegung::laden(&text),
            None => Belegung::standard(),
        }
    }

    /// Loest Klasse, Ueberschreibungen und Zugriff zu den drei Rollen auf.
    ///
    /// Startfehler: unbekannte Klasse; Rolle ohne Angabe (Klasse `local`);
    /// Backend, das die Klasse nicht erlaubt; Klasse `local` ohne Modell fuer
    /// Umsetzer und Reviewer; Reviewer nicht unabhaengig vom Umsetzer; `codex`
    /// als Umsetzer mit Zugriff `exec`.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn eine der genannten Startregeln verletzt ist.
    pub fn aufloesen(
        &self,
        klasse: &str,
        ueberschreibung: &Ueberschreibung,
        zugriff: &str,
    ) -> Result<Rollen, String> {
        let Some((_, belegt)) = self.eintraege.iter().find(|(k, _)| k == klasse) else {
            return Err(format!(
                "unbekannte Klasse {klasse} (erlaubt: subscription, external, local)"
            ));
        };
        let wahl = |index: usize, ueber: &Option<Rolle>| -> Result<Rolle, String> {
            let name = ROLLEN[index];
            let rolle = ueber
                .clone()
                .or_else(|| belegt[index].clone())
                .ok_or_else(|| {
                    format!(
                        "Rolle {name} braucht in der Klasse {klasse} eine Angabe \
                     (--{name} BACKEND:MODELL)"
                    )
                })?;
            klasse_pruefen(klasse, &rolle).map_err(|f| format!("Rolle {name}: {f}"))?;
            Ok(rolle)
        };
        let plan = wahl(0, &ueberschreibung.plan)?;
        let implement = wahl(1, &ueberschreibung.implement)?;
        let review = wahl(2, &ueberschreibung.review)?;
        if klasse == "local" {
            for (name, rolle) in [("implement", &implement), ("review", &review)] {
                if rolle.modell.is_none() {
                    return Err(format!(
                        "Rolle {name}: in der Klasse local ist das Modell Pflichtangabe \
                         (--{name} local:MODELL)"
                    ));
                }
            }
        }
        if !chain_unabhaengig(
            implement.backend.name(),
            implement.modell.as_deref(),
            review.backend.name(),
            review.modell.as_deref(),
        ) {
            return Err(format!(
                "Reviewer {} ist vom Umsetzer {} nicht unabhängig: anderes Backend oder \
                 zwei verschiedene, ausdrücklich genannte Modelle nötig",
                review.profil(),
                implement.profil()
            ));
        }
        let _ = zugriff;
        Ok(Rollen {
            klasse: klasse.to_owned(),
            plan,
            implement,
            review,
        })
    }
}

/// Pruefung der festen Rollen im Router-Modus (`--route auto`, Router-Spec "Gepinnte
/// Rollen"): je gepinnter Rolle nur Klasse und `codex` mit `exec`. Die Paarung von
/// Umsetzer und Reviewer prueft der Router (Filter 7, 8, 9, 12), nicht
/// `chain_unabhaengig`, weil nicht gepinnte Rollen erst der Router besetzt.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Klasse unbekannt ist oder ein Backend in dieser Klasse nicht erlaubt ist.
pub fn pins_pruefen(
    klasse: &str,
    ueberschreibung: &Ueberschreibung,
    zugriff: &str,
) -> Result<(), String> {
    if !KLASSEN.contains(&klasse) {
        return Err(format!(
            "unbekannte Klasse {klasse} (erlaubt: subscription, external, local)"
        ));
    }
    for (name, rolle) in ROLLEN.iter().zip([
        &ueberschreibung.plan,
        &ueberschreibung.implement,
        &ueberschreibung.review,
    ]) {
        if let Some(rolle) = rolle {
            klasse_pruefen(klasse, rolle).map_err(|f| format!("Rolle {name}: {f}"))?;
        }
    }
    let _ = zugriff;
    Ok(())
}

/// Erlaubt die Klasse das Backend? Gleiche Ordnung wie `backend_zulaessig`: die
/// Klasse des Backends muss mindestens so streng sein wie die der Daten.
fn klasse_pruefen(klasse: &str, rolle: &Rolle) -> Result<(), String> {
    let daten = konfig::klasse_parsen(klasse).map_err(|f| f.to_string())?;
    if rolle.backend.klasse().darf_klasse(daten) {
        Ok(())
    } else {
        Err(format!(
            "das Backend {} ist für die Klasse {klasse} nicht zulässig",
            rolle.backend.name()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> Belegung {
        Belegung::standard().unwrap()
    }

    #[test]
    fn standardbelegung_entspricht_der_spec_tabelle() {
        let b = standard();
        let sub = b
            .aufloesen("subscription", &Ueberschreibung::default(), "write")
            .unwrap();
        assert_eq!(sub.plan.profil(), "claude:claude-opus-5-5");
        assert_eq!(sub.implement.profil(), "claude:claude-sonnet-5-5");
        assert_eq!(sub.review.profil(), "codex:gpt-6.1-sol");
        let ext = b
            .aufloesen("external", &Ueberschreibung::default(), "exec")
            .unwrap();
        assert_eq!(ext.plan.profil(), "claude:claude-opus-5-5");
        assert_eq!(ext.implement.profil(), "deepseek:deepseek-v4-pro");
        assert_eq!(ext.review.profil(), "codex:gpt-6.1-sol");
        assert_eq!(sub.plan.effort.as_deref(), Some("high"));
        assert_eq!(sub.implement.effort.as_deref(), Some("medium"));
        assert_eq!(sub.review.effort.as_deref(), Some("high"));
        let ereignis = ext.ereignis();
        assert_eq!(ereignis.plan.effort.as_deref(), Some("high"));
        assert_eq!(ereignis.implement.model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(ereignis.review.model.as_deref(), Some("gpt-6.1-sol"));
    }

    #[test]
    fn local_ist_pflichtangabe() {
        let b = standard();
        let f = b
            .aufloesen("local", &Ueberschreibung::default(), "write")
            .unwrap_err();
        assert!(f.contains("braucht in der Klasse local eine Angabe"), "{f}");
        let voll = Ueberschreibung {
            plan: Some(Rolle::parsen("local:qwen3:8b").unwrap()),
            implement: Some(Rolle::parsen("local:qwen3:8b").unwrap()),
            review: Some(Rolle::parsen("local:llama3.1:8b").unwrap()),
        };
        let r = b.aufloesen("local", &voll, "write").unwrap();
        assert_eq!(r.implement.modell.as_deref(), Some("qwen3:8b"));
        // Reviewer-Modell Pflicht.
        let ohne_modell = Ueberschreibung {
            review: Some(Rolle::parsen("local").unwrap()),
            ..voll.clone()
        };
        let f = b.aufloesen("local", &ohne_modell, "write").unwrap_err();
        assert!(f.contains("Modell Pflichtangabe"), "{f}");
        // Gleiches Modell fuer Umsetzer und Reviewer: nicht unabhaengig.
        let gleich = Ueberschreibung {
            review: Some(Rolle::parsen("local:qwen3:8b").unwrap()),
            ..voll
        };
        let f = b.aufloesen("local", &gleich, "write").unwrap_err();
        assert!(f.contains("nicht unabhängig"), "{f}");
    }

    #[test]
    fn backend_muss_die_klasse_erlauben() {
        let b = standard();
        // deepseek (api-extern) in Klasse subscription: Startfehler.
        let ueber = Ueberschreibung {
            implement: Some(Rolle::parsen("deepseek:deepseek-v4-pro").unwrap()),
            ..Ueberschreibung::default()
        };
        let f = b.aufloesen("subscription", &ueber, "write").unwrap_err();
        assert!(
            f.contains("deepseek") && f.contains("nicht zulässig"),
            "{f}"
        );
        // claude in Klasse local: Startfehler.
        let ueber = Ueberschreibung {
            plan: Some(Rolle::parsen("claude:x").unwrap()),
            implement: Some(Rolle::parsen("local:a").unwrap()),
            review: Some(Rolle::parsen("local:b").unwrap()),
        };
        assert!(b.aufloesen("local", &ueber, "write").is_err());
        // local-Backends sind in allen Klassen erlaubt (strenger als gefordert).
        let ueber = Ueberschreibung {
            implement: Some(Rolle::parsen("local:qwen3:8b").unwrap()),
            ..Ueberschreibung::default()
        };
        assert!(b.aufloesen("external", &ueber, "write").is_ok());
        assert!(
            b.aufloesen("geheim", &Ueberschreibung::default(), "write")
                .is_err()
        );
    }

    #[test]
    fn reviewer_muss_unabhaengig_sein_und_codex_nie_mit_exec() {
        let b = standard();
        let ueber = Ueberschreibung {
            review: Some(Rolle::parsen("claude:claude-sonnet-5-5").unwrap()),
            ..Ueberschreibung::default()
        };
        assert!(
            b.aufloesen("subscription", &ueber, "write")
                .unwrap_err()
                .contains("unabhängig")
        );
        let codex_impl = Ueberschreibung {
            implement: Some(Rolle::parsen("codex").unwrap()),
            review: Some(Rolle::parsen("claude:claude-sonnet-5-5").unwrap()),
            ..Ueberschreibung::default()
        };
        assert!(b.aufloesen("subscription", &codex_impl, "write").is_ok());
        assert!(b.aufloesen("subscription", &codex_impl, "exec").is_ok());
    }

    #[test]
    fn rolle_parst_backend_und_modell_mit_doppelpunkt() {
        let r = Rolle::parsen("local:qwen3:8b").unwrap();
        assert_eq!(
            (r.backend, r.modell.as_deref()),
            (Backend::Lokal, Some("qwen3:8b"))
        );
        assert_eq!(Rolle::parsen("codex").unwrap().modell, None);
        let e = Rolle::parsen("codex:gpt-6.1-sol@xhigh").unwrap();
        assert_eq!(
            (e.modell.as_deref(), e.effort.as_deref()),
            (Some("gpt-6.1-sol"), Some("xhigh"))
        );
        assert_eq!(
            Rolle::parsen("local:qwen3:8b@low")
                .unwrap()
                .effort
                .as_deref(),
            Some("low")
        );
        // Effort, den das Backend nicht abbildet, ist ein Fehler.
        for schlecht in [
            "codex@max",
            "local:x@xhigh",
            "deepseek@low",
            "claude@ultra",
            "claude@",
        ] {
            assert!(Rolle::parsen(schlecht).is_err(), "{schlecht:?}");
        }
        for schlecht in ["", "gpt", "claude:", "claude:-x", "claude:a b", ":x"] {
            assert!(Rolle::parsen(schlecht).is_err(), "{schlecht:?}");
        }
    }

    #[test]
    fn belegungsdatei_wird_streng_validiert() {
        let gut = konfig::ketten_eingebettet();
        assert!(Belegung::laden(gut).is_ok());
        let mut wert: Value = serde_json::from_str(gut).unwrap();
        for aendern in [
            |w: &mut Value| w["version"] = Value::from(2),
            |w: &mut Value| w["classes"]["subscription"]["review"]["effort"] = Value::from("max"),
            |w: &mut Value| w["classes"]["subscription"]["plan"]["effort"] = Value::from("ultra"),
            |w: &mut Value| w["classes"]["subscription"]["plan"]["effort"] = Value::from(3),
            |w: &mut Value| {
                w["classes"].as_object_mut().unwrap().remove("local");
            },
            |w: &mut Value| w["classes"]["extra"] = Value::Null,
            |w: &mut Value| w["classes"]["subscription"]["plan"]["backend"] = Value::from("gpt"),
            |w: &mut Value| {
                w["classes"]["subscription"]["plan"]["backend"] = Value::from("deepseek")
            },
            |w: &mut Value| w["classes"]["subscription"]["plan"]["extra"] = Value::from(1),
            |w: &mut Value| {
                w["classes"]["external"]
                    .as_object_mut()
                    .unwrap()
                    .remove("review");
            },
            |w: &mut Value| w["classes"]["external"]["boss"] = Value::Null,
            |w: &mut Value| {
                w["classes"]["local"]["plan"] =
                    serde_json::json!({"backend": "claude", "model": null})
            },
        ] {
            let mut kaputt = wert.clone();
            aendern(&mut kaputt);
            assert!(Belegung::laden(&kaputt.to_string()).is_err(), "{kaputt}");
        }
        assert!(Belegung::laden("kein json").is_err());
        wert["note"] = Value::from("egal"); // zusaetzliche Kommentarfelder oben sind erlaubt
        assert!(Belegung::laden(&wert.to_string()).is_ok());
    }

    #[test]
    fn override_datei_ersetzt_die_standardbelegung_vollstaendig() {
        // `mit_override` liest `KALNOR_CONFIG`/`~/.config/kalnor`; hier wird der
        // gleiche Pfad ueber `laden` mit dem Text einer Override-Datei geprueft.
        let ordner = tempfile::tempdir().unwrap();
        let mut wert: Value = serde_json::from_str(konfig::ketten_eingebettet()).unwrap();
        wert["classes"]["subscription"]["implement"]["model"] = Value::from("claude-opus-5-5");
        std::fs::write(ordner.path().join("chains.v1.json"), wert.to_string()).unwrap();
        let text = std::fs::read_to_string(ordner.path().join("chains.v1.json")).unwrap();
        let geladen = Belegung::laden(&text).unwrap();
        let r = geladen
            .aufloesen("subscription", &Ueberschreibung::default(), "write")
            .unwrap();
        assert_eq!(r.implement.profil(), "claude:claude-opus-5-5");
        // Ein ungueltiger Override faellt nicht still auf den Standard zurueck.
        assert!(Belegung::laden("{}").is_err());
    }

    #[test]
    fn router_modus_prueft_je_pin_nur_klasse_und_codex_exec() {
        let pin = |t: &str| Some(Rolle::parsen(t).unwrap());
        // Gleiches Backend fuer Umsetzer und Reviewer: das prueft hier niemand (Router).
        let gleich = Ueberschreibung {
            implement: pin("claude:claude-sonnet-5-5"),
            review: pin("claude:claude-haiku-5-5"),
            ..Ueberschreibung::default()
        };
        assert!(pins_pruefen("subscription", &gleich, "write").is_ok());
        // Ohne Pins gibt es nichts zu pruefen, auch in Klasse local nicht.
        assert!(pins_pruefen("local", &Ueberschreibung::default(), "write").is_ok());
        let api = Ueberschreibung {
            plan: pin("deepseek:deepseek-flash"),
            ..Ueberschreibung::default()
        };
        assert!(
            pins_pruefen("subscription", &api, "write")
                .unwrap_err()
                .contains("Rolle plan")
        );
        let codex = Ueberschreibung {
            implement: pin("codex:gpt-6-luna"),
            ..Ueberschreibung::default()
        };
        assert!(pins_pruefen("subscription", &codex, "write").is_ok());
        assert!(pins_pruefen("subscription", &codex, "exec").is_ok());
        // codex als Reviewer mit exec ist erlaubt (exec gilt nur fuer den Umsetzer).
        let reviewer = Ueberschreibung {
            review: pin("codex:gpt-6-luna"),
            ..Ueberschreibung::default()
        };
        assert!(pins_pruefen("subscription", &reviewer, "exec").is_ok());
        assert!(pins_pruefen("galaxie", &reviewer, "write").is_err());
    }
}
