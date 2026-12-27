//! Ansicht, Umfeld-Abfrage und Hinweis-Formatierung fuer `kalnor provider`.

use std::collections::BTreeSet;

use kalnor_ledger::preise::PreisTabelle;
use serde_json::{Value, json};

use crate::kette::router::{LeiterRolle, Politik};

use super::pruefung::preis_ist_null;
use super::{
    ABO_CLI_VARIABLEN, Abrechnung, Anbieter, AuthArt, BASIS_URL_VARIABLE_ALLE, Eintrag, Herkunft,
    Modell, Registry,
};

/// Was die Hinweise ueber die Umgebung wissen muessen. Nur Namen und Vorhandensein, nie
/// ein Wert.
#[derive(Debug, Clone, Default)]
pub struct Umfeld {
    /// Gesetzte (nicht leere) Umgebungsvariablen unter den relevanten Namen.
    pub gesetzt: BTreeSet<String>,
}

impl Umfeld {
    /// Liest aus der Prozessumgebung, welche der relevanten Variablen gesetzt sind
    /// (Schluesselvariablen der Registry, Abo-CLI-Variablen, Basis-URL-Ueberschreibungen).
    #[must_use]
    pub fn aus_prozess(registry: &Registry) -> Umfeld {
        let mut prozess_namen: BTreeSet<String> =
            ABO_CLI_VARIABLEN.iter().map(|s| (*s).to_owned()).collect();
        prozess_namen.insert(BASIS_URL_VARIABLE_ALLE.to_owned());
        let mut schluessel_namen: BTreeSet<String> = BTreeSet::new();
        for e in registry.eintraege() {
            for v in e.anbieter.schluessel_kandidaten(e.herkunft) {
                schluessel_namen.insert(v.to_owned());
            }
            if e.herkunft == Herkunft::Eingebettet && eingebaute_basis_variable(&e.anbieter.id) {
                prozess_namen.insert(basis_variable(&e.anbieter.id));
            }
        }
        let mut gesetzt: BTreeSet<String> = prozess_namen
            .into_iter()
            .filter(|n| std::env::var_os(n).is_some_and(|w| !w.is_empty()))
            .collect();
        for v in schluessel_namen {
            if crate::konfig::anbieter_schluessel(&v).is_some() {
                gesetzt.insert(v);
            }
        }
        Umfeld { gesetzt }
    }
}

/// `DEEPSEEK_BASE_URL` und `KIMI_BASE_URL` gelten nur fuer die eingebauten Eintraege (K-C).
pub(super) fn eingebaute_basis_variable(id: &str) -> bool {
    matches!(id, "deepseek" | "kimi")
}

pub(super) fn basis_variable(id: &str) -> String {
    format!("{}_BASE_URL", id.to_uppercase())
}

/// Alles, was `list`, `show` und `check` brauchen. Die Router-Politik kann fehlschlagen;
/// dann sind `in_ladders` und der Hinweis `not_in_ladders` unbekannt.
pub struct Ansicht {
    /// Geladene Anbieter-Registry (eingebettet plus ggf. Konfigurationsdatei).
    pub registry: Registry,
    /// Geladene Preistabelle, falls `prices.v3.json` lesbar war.
    pub preise: Option<PreisTabelle>,
    /// Geladene Router-Politik oder Ladefehlertext.
    pub politik: Result<Politik, String>,
    /// Erfasste relevante Umgebungsvariablen (nur Namen, nie Werte).
    pub umfeld: Umfeld,
}

impl Ansicht {
    /// Laedt Registry (mit Override), Preise, Router-Politik und Umfeld. Offline, ohne
    /// Schreiben. Eine ungueltige Registry ist ein Fehler ohne Rueckfall.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn die Anbieter-Registry nicht geladen oder validiert werden kann.
    pub fn laden() -> Result<Ansicht, String> {
        Ok(Ansicht::mit(Registry::aus_konfig()?))
    }

    /// Wie [`Ansicht::laden`] mit gegebener Registry; Preise, Politik und Umfeld aus der
    /// Konfiguration und der Prozessumgebung.
    #[must_use]
    pub fn mit(registry: Registry) -> Ansicht {
        let preise = kalnor_ledger::preise::laden(&crate::konfig::preise()).ok();
        let politik = crate::kette::router_kontext::politik_laden();
        let umfeld = Umfeld::aus_prozess(&registry);
        Ansicht {
            registry,
            preise,
            politik,
            umfeld,
        }
    }

    /// Hinweise zu einem Eintrag nach `id` (leer bei unbekannter `id`); Quelle des
    /// Einstellungs-Lagebilds, damit die Registry-Ansicht nicht doppelt gebaut wird.
    pub(crate) fn hinweise_von(&self, id: &str) -> Vec<&'static str> {
        self.registry
            .finde(id)
            .map(|e| self.hinweise(e))
            .unwrap_or_default()
    }

    fn in_leitern(&self, id: &str, modell: Option<&str>) -> Option<bool> {
        let politik = self.politik.as_ref().ok()?;
        Some(LeiterRolle::ALLE.iter().any(|rolle| {
            rolle.klassen().iter().any(|klasse| {
                politik.leiter(*rolle, klasse).is_some_and(|leiter| {
                    leiter
                        .eintraege
                        .iter()
                        .any(|e| e.backend.name() == id && modell.is_none_or(|m| e.model == m))
                })
            })
        }))
    }

    fn bepreist(&self, a: &Anbieter, m: &Modell) -> bool {
        if a.billing_mode == Abrechnung::SelfHosted {
            return false;
        }
        m.price.is_some()
            || a.price_provider
                .as_deref()
                .zip(self.preise.as_ref())
                .is_some_and(|(pp, tabelle)| tabelle.finde_eintrag(pp, &m.id).is_some())
    }

    /// Hinweise zu einem Eintrag (feste Liste, Reihenfolge fest).
    fn hinweise(&self, e: &Eintrag) -> Vec<&'static str> {
        let a = &e.anbieter;
        let mut h = Vec::new();
        let kandidaten = a.schluessel_kandidaten(e.herkunft);
        if let Some(v) = a.schluessel_variable() {
            if !kandidaten.iter().any(|k| self.umfeld.gesetzt.contains(*k)) {
                h.push("key_missing");
            }
            if ABO_CLI_VARIABLEN.contains(&v) {
                h.push("key_env_shadows_cli");
            }
        }
        if self.in_leitern(&a.id, None) == Some(false) {
            h.push("not_in_ladders");
        }
        if a.billing_mode == Abrechnung::ApiMetered
            && (a.models.is_empty() || a.models.iter().any(|m| !self.bepreist(a, m)))
        {
            h.push("no_price");
        }
        if a.billing_mode == Abrechnung::ApiMetered && a.models.iter().any(preis_ist_null) {
            h.push("free_price");
        }
        if a.base_url.starts_with("http://") {
            h.push("insecure_http");
        }
        // Die Ueberschreibungen gelten nur fuer eingebettete Eintraege (K-C); ein Eintrag aus
        // der Datei geht immer nur an seine eigene `base_url`.
        let ueberschrieben = e.herkunft == Herkunft::Eingebettet
            && (self.umfeld.gesetzt.contains(BASIS_URL_VARIABLE_ALLE)
                || (eingebaute_basis_variable(&a.id)
                    && self.umfeld.gesetzt.contains(&basis_variable(&a.id))));
        if ueberschrieben {
            h.push("override_active");
        }
        h
    }

    fn eintrag_json(&self, e: &Eintrag, ausfuehrlich: bool) -> Value {
        let a = &e.anbieter;
        let kandidaten = a.schluessel_kandidaten(e.herkunft);
        let gesetzt_var = kandidaten
            .iter()
            .copied()
            .find(|k| self.umfeld.gesetzt.contains(*k));
        let schluessel = a.schluessel_variable().map_or(Value::Null, |v| {
            json!({
                "variable": gesetzt_var.unwrap_or(v),
                "set": gesetzt_var.is_some(),
            })
        });
        let modelle: Vec<Value> = a
            .models
            .iter()
            .map(|m| {
                let mut wert = json!({
                    "id": m.id,
                    "family": m.family,
                    "tools": m.tools,
                    "vision": m.vision,
                    "context_tokens": m.context_tokens.map_or(json!("unknown"), |n| json!(n)),
                    "priced": self.bepreist(a, m),
                    "in_ladders": self.in_leitern(&a.id, Some(&m.id)),
                });
                if ausfuehrlich {
                    wert["default"] = json!(m.default);
                    wert["max_output_tokens"] =
                        m.max_output_tokens.map_or(json!("unknown"), |n| json!(n));
                    wert["reasoning"] = m.reasoning.as_ref().map_or(
                        Value::Null,
                        |r| json!({ "param": r.param, "levels": r.levels }),
                    );
                    wert["price_source"] =
                        m.price.as_ref().map_or(Value::Null, |p| json!(p.source));
                }
                wert
            })
            .collect();
        let mut wert = json!({
            "id": a.id,
            "origin": e.herkunft.name(),
            "protocol": a.protocol.name(),
            "host": a.host(),
            "class": a.class,
            "billing_mode": a.billing_mode.name(),
            "key": schluessel,
            "models": modelle,
            "hints": self.hinweise(e),
        });
        if ausfuehrlich {
            wert["display_name"] = json!(a.display_name);
            wert["price_provider"] = json!(a.price_provider);
            wert["allow_unlisted_models"] = json!(a.allow_unlisted_models);
            wert["auth_kind"] = json!(match a.auth.kind {
                AuthArt::Bearer => "bearer",
                AuthArt::XApiKey => "x_api_key",
                AuthArt::Keine => "none",
            });
            wert["dialect"] = json!({
                "reasoning_replay": a.dialect.reasoning_replay,
                "tool_message": a.dialect.tool_message,
                "max_tokens_field": a.dialect.max_tokens_field,
                "usage": a.dialect.usage,
                "extra_headers": a.dialect.extra_headers.keys().collect::<Vec<_>>(),
                "anthropic_version": a.dialect.anthropic_version,
                "cache_ttl": a.dialect.cache_ttl,
            });
            wert["errors"] = json!({
                "billing_status": a.errors.billing_status,
                "billing_codes": a.errors.billing_codes,
                "overload_codes": a.errors.overload_codes,
                "rate_limit_codes": a.errors.rate_limit_codes,
                "context_codes": a.errors.context_codes,
                "policy_codes": a.errors.policy_codes,
            });
            wert["retry"] = json!({
                "attempts": a.retry.attempts,
                "max_retry_after_ms": a.retry.max_retry_after_ms,
            });
            wert["balance"] = a.balance.as_ref().map_or(Value::Null, |g| json!(g.kind));
        }
        wert
    }

    /// `provider.list`: dieselbe Form in CLI (`--json`) und Web. Nie Pfade, nie Schluessel,
    /// nie die volle `base_url`: nur der Host.
    #[must_use]
    pub fn liste_json(&self) -> Value {
        json!({
            "registry_sha256": self.registry.sha256(),
            "sources": {
                "embedded": self.registry.zahl(Herkunft::Eingebettet),
                "config": self.registry.zahl(Herkunft::Konfig),
            },
            "providers": self.registry.eintraege().iter()
                .map(|e| self.eintrag_json(e, false)).collect::<Vec<_>>(),
        })
    }

    /// `provider.show`: ein Eintrag mit Dialekt, Fehlercodes und Modelldetails.
    #[must_use]
    pub fn zeige_json(&self, id: &str) -> Option<Value> {
        self.registry.finde(id).map(|e| self.eintrag_json(e, true))
    }

    /// `provider.check`: Registry, Router-Politik und Preise in einem Bericht. Offline,
    /// ohne Schreiben. `ok` ist falsch, wenn eine der drei Dateien nicht ladbar ist; die
    /// Hinweise je Eintrag sind Warnungen und machen den Bericht nicht fehlerhaft. (Die
    /// Regel C8 der Router-Politik prueft der Router-Lader gegen die lauffaehigen Backends der
    /// eingebetteten Registry.)
    #[must_use]
    pub fn pruefung_json(&self) -> Value {
        let politik = self.politik.as_ref().map(|_| ()).map_err(Clone::clone);
        let preise_ok = self.preise.is_some();
        let hinweise: Vec<Value> = self
            .registry
            .eintraege()
            .iter()
            .flat_map(|e| {
                self.hinweise(e)
                    .into_iter()
                    .map(|h| json!({ "id": e.anbieter.id, "hint": h }))
                    .collect::<Vec<_>>()
            })
            .collect();
        json!({
            "ok": politik.is_ok() && preise_ok,
            "registry": {
                "ok": true,
                "sha256": self.registry.sha256(),
                "providers": self.registry.eintraege().len(),
                "sources": {
                    "embedded": self.registry.zahl(Herkunft::Eingebettet),
                    "config": self.registry.zahl(Herkunft::Konfig),
                },
            },
            "router": match &politik {
                Ok(()) => json!({ "ok": true }),
                Err(text) => json!({ "ok": false, "error": text }),
            },
            "prices": if preise_ok {
                json!({ "ok": true })
            } else {
                json!({ "ok": false, "error": "prices.v3.json cannot be loaded" })
            },
            "hints": hinweise,
        })
    }
}

/// Fehlerbericht von `provider check`, wenn schon die Registry nicht ladbar ist (kein
/// Rueckfall auf die eingebettete). Gleiche Form wie [`Ansicht::pruefung_json`].
#[must_use]
pub fn pruefung_fehler_json(fehler: &str) -> Value {
    json!({
        "ok": false,
        "registry": { "ok": false, "error": fehler },
    })
}

/// Hinweistexte (deutsch) fuer die CLI-Textausgabe.
#[must_use]
pub fn hinweis_text(code: &str) -> &str {
    match code {
        "key_missing" => "key variable not set",
        "not_in_ladders" => "not in any router policy ladder",
        "no_price" => "at least one model lacks pricing",
        "free_price" => "a model has inline price 0 with api_metered (cost treated as 0)",
        "insecure_http" => "unencrypted http",
        "key_env_shadows_cli" => "variable switches a subscription CLI to API billing",
        "override_active" => "environment base URL override active",
        sonst => sonst,
    }
}

// ---------------------------------------------------------------------------
// Textausgabe der CLI (Anbieter- und Modelltexte stammen aus Dateien: einzeilig filtern)

pub(super) fn z(text: &str) -> String {
    crate::terminal::terminal_sicher_zeile(text).into_owned()
}

pub(super) fn hinweise_text(wert: &Value) -> String {
    let h: Vec<&str> = wert["hints"]
        .as_array()
        .map(|l| l.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if h.is_empty() {
        String::new()
    } else {
        format!(
            "  [{}]",
            h.iter()
                .map(|c| hinweis_text(c))
                .collect::<Vec<_>>()
                .join("; ")
        )
    }
}

pub(super) fn schluessel_text(wert: &Value) -> String {
    match wert["key"]["variable"].as_str() {
        None => "no key".to_owned(),
        Some(v) => format!(
            "{v} ({})",
            if wert["key"]["set"] == true {
                "gesetzt"
            } else {
                "not set"
            }
        ),
    }
}

impl Ansicht {
    /// Textausgabe von `kalnor provider list`: je Anbieter eine Zeile mit der vollen URL.
    #[must_use]
    pub fn liste_text(&self) -> String {
        let wert = self.liste_json();
        let mut aus = String::new();
        for (e, p) in self
            .registry
            .eintraege()
            .iter()
            .zip(wert["providers"].as_array().into_iter().flatten())
        {
            aus.push_str(&format!(
                "{:<14} {:<9} {:<19} {}  {}  {} Modelle, {}{}\n",
                z(&e.anbieter.id),
                e.herkunft.name(),
                e.anbieter.protocol.name(),
                z(&e.anbieter.base_url),
                e.anbieter.billing_mode.name(),
                e.anbieter.models.len(),
                schluessel_text(p),
                hinweise_text(p)
            ));
        }
        aus
    }

    /// Textausgabe von `kalnor provider show ID`; `None` bei unbekannter `id`.
    #[must_use]
    pub fn zeige_text(&self, id: &str) -> Option<String> {
        let e = self.registry.finde(id)?;
        let a = &e.anbieter;
        let w = self.zeige_json(id)?;
        let mut aus = format!(
            "{} ({}), source {}\n  Protocol     {}\n  Base URL     {}\n  Class        {}, billing {}\n  Key          {}\n  Dialect      usage {}",
            z(&a.id),
            z(&a.display_name),
            e.herkunft.name(),
            a.protocol.name(),
            z(&a.base_url),
            a.class,
            a.billing_mode.name(),
            schluessel_text(&w),
            z(&a.dialect.usage),
        );
        for (name, wert) in [
            ("reasoning_replay", &a.dialect.reasoning_replay),
            ("tool_message", &a.dialect.tool_message),
            ("max_tokens_field", &a.dialect.max_tokens_field),
            ("anthropic_version", &a.dialect.anthropic_version),
            ("cache_ttl", &a.dialect.cache_ttl),
        ] {
            if let Some(wert) = wert {
                aus.push_str(&format!(", {name} {}", z(wert)));
            }
        }
        aus.push_str(&format!(
            "\n  Retries {} attempts, Retry-After up to {} ms\n  Unlisted models {}\n  Models",
            a.retry.attempts,
            a.retry.max_retry_after_ms,
            if a.allow_unlisted_models {
                "erlaubt"
            } else {
                "not allowed"
            }
        ));
        if a.models.is_empty() {
            aus.push_str(": none");
        }
        for (m, mw) in a
            .models
            .iter()
            .zip(w["models"].as_array().into_iter().flatten())
        {
            let zahl = |n: Option<u64>| n.map_or("unbekannt".to_owned(), |n| n.to_string());
            aus.push_str(&format!(
                "\n    {}{}  Familie {}, Werkzeuge {}, Kontext {}, max. Ausgabe {}, {}",
                z(&m.id),
                if m.default { " (Standard)" } else { "" },
                z(&m.family),
                if m.tools { "ja" } else { "nein" },
                zahl(m.context_tokens),
                zahl(m.max_output_tokens),
                if mw["priced"] == true {
                    "priced"
                } else {
                    "unpriced"
                },
            ));
        }
        let h = hinweise_text(&w);
        if !h.is_empty() {
            aus.push_str(&format!("\n  Hinweise{h}"));
        }
        aus.push('\n');
        Some(aus)
    }

    /// Textausgabe von `kalnor provider check`.
    #[must_use]
    pub fn pruefung_text(&self) -> String {
        let w = self.pruefung_json();
        let teil = |name: &str, wert: &Value, extra: &str| -> String {
            if wert["ok"] == true {
                format!("{name}: ok{extra}\n")
            } else {
                format!(
                    "{name}: ERROR {}\n",
                    z(wert["error"].as_str().unwrap_or("unbekannt"))
                )
            }
        };
        let mut aus = teil(
            "Registry",
            &w["registry"],
            &format!(
                " ({} providers, {} embedded, {} custom, sha256 {})",
                w["registry"]["providers"],
                w["registry"]["sources"]["embedded"],
                w["registry"]["sources"]["config"],
                &self.registry.sha256()[..12]
            ),
        );
        aus.push_str(&teil("Router-Politik", &w["router"], ""));
        aus.push_str(&teil("Preise", &w["prices"], ""));
        for h in w["hints"].as_array().into_iter().flatten() {
            aus.push_str(&format!(
                "Note {}: {}\n",
                z(h["id"].as_str().unwrap_or_default()),
                hinweis_text(h["hint"].as_str().unwrap_or_default())
            ));
        }
        aus.push_str(if w["ok"] == true {
            "Ergebnis: in Ordnung\n"
        } else {
            "Result: not ok\n"
        });
        aus
    }
}
