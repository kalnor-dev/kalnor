//! Projektion: aus den Ereignissen eines Laufs je physischem Request einen
//! `request`- und einen `billing`-Datensatz ableiten. Die Funktionen sind
//! deterministisch; ein Neuaufbau aus denselben Eingaben ergibt dasselbe
//! Ergebnis. Die eigentliche Deduplikation ueber `dedupe_key` passiert beim
//! Bericht, damit Live- und Import-Sicht getrennt projiziert und spaeter
//! zusammengefuehrt werden koennen.

use std::collections::BTreeMap;

use kalnor_protocol::ereignis::LaufEndStatus;
use kalnor_protocol::kanonisch::{hash_wert, sha256_hex};
use kalnor_protocol::{Ereignis, Payload, Wert};
use serde::Serialize;
use serde_json::Value;

use crate::preise::{PreisTabelle, TokenZaehler, listenpreis, waehle_fenster};

/// Quelle eines Laufes (Live-Strom oder spaeterer Import).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quelle {
    /// Live waehrend eines laufenden Auftrags erfasste Ereignisse.
    Live,
    /// Nachtraeglich aus einer externen Quelle importierte Ereignisse.
    Import,
}

impl Quelle {
    /// Liefert die stabile Protokoll-Bezeichnung (`"live"` oder `"import"`).
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Quelle::Live => "live",
            Quelle::Import => "import",
        }
    }
}

/// Abrechnungsmodus eines Laufs. Er haengt an Projekt/Auftrag bzw. Backend und
/// wird der Projektion von aussen mitgegeben, weil die Ereignisse ihn nicht
/// tragen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BillingModus {
    /// Nutzung ueber ein festes Abo/Seat-Kontingent.
    SubscriptionSeat,
    /// Verbrauchsgenaue Abrechnung direkt ueber eine Anbieter-API.
    ApiMetered,
    /// Abrechnung ueber Guthaben bei einem Gateway/Aggregator.
    GatewayCredit,
    /// Lokale Ausfuehrung ohne Anbieterkosten.
    Local,
    /// Gemischter Abrechnungsmodus innerhalb eines Laufs.
    Mixed,
    /// Nicht bekannter Abrechnungsmodus.
    Unbekannt,
}

impl BillingModus {
    /// Liefert den kanonischen Protokoll-String des Abrechnungsmodus.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            BillingModus::SubscriptionSeat => "subscription_seat",
            BillingModus::ApiMetered => "api_metered",
            BillingModus::GatewayCredit => "gateway_credit",
            BillingModus::Local => "local",
            BillingModus::Mixed => "mixed",
            BillingModus::Unbekannt => "unknown",
        }
    }
}

/// Zusatz-Eingaben der Projektion. `rechnungen` traegt echte Rechnungsbetraege
/// je `provider_request_id` (Import-Pfad); `quota_fenster` ist das bekannte
/// Quota-Fenster eines Abos, sofern bekannt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BillingEingaben {
    /// Tatsaechlich abgerechnete Mikro-USD je `provider_request_id`.
    pub rechnungen: BTreeMap<String, u64>,
    /// Optionales Quota-Fenster bei `SubscriptionSeat`-Laeufen.
    pub quota_fenster: Option<Wert<String>>,
}

/// Ein projizierter `request`-Datensatz nach `schemas/request.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Request {
    /// Version des `request`-Schemas.
    pub schema_version: u64,
    /// Kennung des zugehoerigen Laufs.
    pub run_id: String,
    /// Lauf-lokale Anfragekennung (`req-<index>`).
    pub request_id: String,
    /// Optionale Kennung der uebergeordneten Anfrage.
    pub parent: Option<String>,
    /// Anbietername der Nutzungsmeldung.
    pub provider: String,
    /// Vom Lauf angefordertes Modell.
    pub model_requested: Wert<String>,
    /// Tatsaechlich bedienendes Modell, sofern eindeutig bekannt.
    pub model_served: Wert<String>,
    /// Genutzter API-Endpunkt.
    pub endpoint: Wert<String>,
    /// Dienst-/Preisstufe beim Anbieter.
    pub tier: Wert<String>,
    /// Optionale Schluesselkennung des Anbieters.
    pub request_key: Wert<String>,
    /// Ungecachte Eingabe-Tokens dieser Anfrage.
    pub tokens_input_uncached: Wert<u64>,
    /// Aus dem Cache gelesene Eingabe-Tokens dieser Anfrage.
    pub tokens_cache_read: Wert<u64>,
    /// In den Cache geschriebene Eingabe-Tokens dieser Anfrage.
    pub tokens_cache_write: Wert<u64>,
    /// Gesamte Ausgabe-Tokens inklusive Reasoning-Anteil.
    pub tokens_output: Wert<u64>,
    /// Davon-Anteil der Reasoning-Tokens an `tokens_output`.
    pub tokens_reasoning: Wert<u64>,
    /// Einheit fuer nicht-Token-basierte Abrechnung (`"none"` wenn unbenutzt).
    pub units_kind: String,
    /// Anzahl der Einheiten gemaess `units_kind`.
    pub units: Wert<u64>,
    /// Unveraendertes Roh-Usage-Objekt des Anbieters.
    pub raw_usage_json: Value,
    /// Wanduhrzeit der Anfrage in Millisekunden.
    pub wall_ms: Wert<u64>,
    /// Aktive Laufzeit der Anfrage in Millisekunden.
    pub active_ms: Wert<u64>,
    /// Stabiler SHA-256-Deduplizierungsschluessel der Anfrage.
    pub dedupe_key: String,
    /// Herkunft (`"live"` oder `"import"`).
    pub source: String,
}

/// Ein projizierter `billing`-Datensatz nach `schemas/billing.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Billing {
    /// Version des `billing`-Schemas.
    pub schema_version: u64,
    /// Kennung des zugehoerigen Laufs.
    pub run_id: String,
    /// Lauf-lokale Anfragekennung (`req-<index>`).
    pub request_id: String,
    /// Abrechnungsmodus als Protokoll-String.
    pub billing_mode: String,
    /// Kostengrundlage (`"actual_bill"`, `"estimate"` oder `"unknown"`).
    pub cost_basis: String,
    /// Vom Anbieter/CLI direkt gemeldete Kosten in Mikro-USD.
    pub cost_reported_micro_usd: Wert<u64>,
    /// Aus Preistabelle und Tokens berechnete Listenpreiskosten in Mikro-USD.
    pub cost_computed_micro_usd: Wert<u64>,
    /// Durch echte Rechnung belegte Kosten in Mikro-USD.
    pub cost_billed_micro_usd: Wert<u64>,
    /// Abrechnungsstatus (`"billed"`, `"estimated"` oder `"unknown"`).
    pub cost_status: String,
    /// Verwendete Version der Preistabelle, falls ein Eintrag gefunden wurde.
    pub price_table_version: Wert<String>,
    /// Zugeordnetes Quota-Fenster bei Abo-Laeufen.
    pub quota_window_id: Option<Wert<String>>,
}

/// Gesamte Projektion eines Laufs.
#[derive(Debug, Clone, PartialEq)]
pub struct Projektion {
    /// Kennung des Laufs, falls mindestens ein Ereignis vorhanden war.
    pub run_id: Option<String>,
    /// Projizierte physische Anfragen in Ereignis-Reihenfolge.
    pub requests: Vec<Request>,
    /// Zugehoerige Abrechnungsdatensaetze in derselben Reihenfolge.
    pub billings: Vec<Billing>,
    /// Endstatus aus dem letzten `run_finished`-Ereignis dieses Laufs, falls vorhanden.
    pub end_status: Option<LaufEndStatus>,
}

/// Aus dem Ereignisstrom abgeleiteter Lauf-Kontext.
struct LaufKontext {
    session_id: Option<String>,
    model_requested: Wert<String>,
    run_id: String,
}

/// Per-Request-Zaehler plus Zusatzfelder fuer Dedupe und Rohdaten.
struct NutzungsWerte {
    zaehler: TokenZaehler,
    /// Gespeicherte Zaehler unveraendert; Basis des stabilen Dedupe-Schluessels.
    zaehler_gespeichert: TokenZaehler,
    cost_micro_usd: Wert<u64>,
    model_served: Wert<String>,
    provider: String,
    provider_request_id: Wert<String>,
    roh: Value,
    ts: String,
}

/// Liefert das tatsaechlich bedienende Modell, aber nur, wenn genau ein
/// nicht-`unknown`-Modell gemeldet wurde. Mehrere Modelle lassen sich nicht
/// eindeutig bepreisen.
fn modell_served(modelle: &[String]) -> Wert<String> {
    let bekannte: Vec<&String> = modelle
        .iter()
        .filter(|modell| modell.as_str() != "unknown")
        .collect();
    if bekannte.len() == 1 {
        Wert::Bekannt(bekannte[0].clone())
    } else {
        Wert::Unbekannt
    }
}

fn zaehler_objekt(zaehler: &TokenZaehler) -> serde_json::Map<String, Value> {
    let mut objekt = serde_json::Map::new();
    objekt.insert(
        "input_tokens".to_owned(),
        wert_als_json(&zaehler.input_uncached),
    );
    objekt.insert(
        "cache_read_tokens".to_owned(),
        wert_als_json(&zaehler.cache_read),
    );
    objekt.insert(
        "cache_write_tokens".to_owned(),
        wert_als_json(&zaehler.cache_write),
    );
    objekt.insert("output_tokens".to_owned(), wert_als_json(&zaehler.output));
    objekt.insert(
        "reasoning_tokens".to_owned(),
        wert_als_json(&zaehler.reasoning),
    );
    objekt
}

fn wert_als_json(wert: &Wert<u64>) -> Value {
    match wert {
        Wert::Bekannt(zahl) => Value::from(*zahl),
        Wert::Unbekannt => Value::String("unknown".to_owned()),
    }
}

/// Altereignisse von deepseek/kimi speichern `output_tokens` disjunkt zu
/// `reasoning_tokens` (completion minus reasoning). Die Semantik ist heute
/// "output enthaelt reasoning"; `raw.completion_tokens` ist die Quelle, sofern
/// vorhanden und nicht kleiner als der gespeicherte Wert. Andere Provider und
/// fehlendes/unplausibles `raw` behalten den gespeicherten Wert.
fn output_aus_raw(provider: &str, raw: &Value, gespeichert: &Wert<u64>) -> Wert<u64> {
    if !matches!(provider, "deepseek" | "kimi") {
        return gespeichert.clone();
    }
    match (
        raw.get("completion_tokens").and_then(Value::as_u64),
        gespeichert,
    ) {
        (Some(completion), Wert::Bekannt(alt)) if completion >= *alt => Wert::Bekannt(completion),
        _ => gespeichert.clone(),
    }
}

/// Extrahiert Lauf-Kontext und Per-Request-Werte aus den Ereignissen. Ein
/// `usage`-Ereignis steht fuer genau eine physische Anfrage und traegt bereits
/// Delta-Zaehler; es wird keine kumulative Vorwert-Rechnung mehr gebraucht.
fn nutzungen(ereignisse: &[Ereignis]) -> (LaufKontext, Vec<NutzungsWerte>) {
    let mut kontext = LaufKontext {
        session_id: None,
        model_requested: Wert::Unbekannt,
        run_id: ereignisse
            .first()
            .map(|ereignis| ereignis.run_id.clone())
            .unwrap_or_default(),
    };
    let mut werte = Vec::new();
    for ereignis in ereignisse {
        match &ereignis.payload {
            Payload::RunStarted(gestartet) => {
                kontext.session_id = gestartet.session_id.bekannt().cloned();
                kontext.model_requested = gestartet.model.clone();
                kontext.run_id = ereignis.run_id.clone();
            }
            Payload::Usage(nutzung) => {
                let gespeichert = TokenZaehler {
                    input_uncached: nutzung.input_tokens.clone(),
                    cache_read: nutzung.cache_read_tokens.clone(),
                    cache_write: nutzung.cache_write_tokens.clone(),
                    output: nutzung.output_tokens.clone(),
                    reasoning: nutzung.reasoning_tokens.clone(),
                };
                let mut zaehler = gespeichert.clone();
                zaehler.output =
                    output_aus_raw(&nutzung.provider, &nutzung.raw, &nutzung.output_tokens);
                werte.push(NutzungsWerte {
                    zaehler,
                    zaehler_gespeichert: gespeichert,
                    cost_micro_usd: nutzung.cost_micro_usd.clone(),
                    model_served: modell_served(&nutzung.models),
                    provider: nutzung.provider.clone(),
                    provider_request_id: nutzung.provider_request_id.clone(),
                    roh: nutzung.raw.clone(),
                    ts: ereignis.ts.clone(),
                });
            }
            _ => {}
        }
    }
    (kontext, werte)
}

/// Baut den `dedupe_key` als SHA-256 ueber die kanonische Form des
/// Identitaets-Tupels. Bevorzugt `{provider, provider_request_id}`, sonst
/// Fallback `{provider, run_id, session_id?, laufende_nummer, Zaehler}`.
/// Der Index beginnt pro Lauf neu. Ohne Anbieter-ID lassen sich nur
/// Wiederholungen desselben Laufs zuverlaessig zusammenfuehren.
fn dedupe_schluessel(kontext: &LaufKontext, index: usize, werte: &NutzungsWerte) -> String {
    let mut objekt = serde_json::Map::new();
    objekt.insert("provider".to_owned(), Value::String(werte.provider.clone()));
    if let Some(id) = werte.provider_request_id.bekannt() {
        objekt.insert("provider_request_id".to_owned(), Value::String(id.clone()));
    } else {
        objekt.insert("run_id".to_owned(), Value::String(kontext.run_id.clone()));
        if let Some(session) = &kontext.session_id {
            objekt.insert("session_id".to_owned(), Value::String(session.clone()));
        }
        objekt.insert("laufende_nummer".to_owned(), Value::from(index as u64));
        for (name, wert) in zaehler_objekt(&werte.zaehler_gespeichert) {
            objekt.insert(name, wert);
        }
    }
    hash_wert(&Value::Object(objekt)).unwrap_or_else(|_| sha256_hex(b""))
}

/// Projiziert die `request`-Datensaetze eines Laufs. Es wird nicht
/// dedupliziert; das uebernimmt der Bericht ueber die `dedupe_key`s.
pub fn projiziere_requests(ereignisse: &[Ereignis], quelle: Quelle) -> Vec<Request> {
    let (kontext, werte) = nutzungen(ereignisse);
    werte
        .into_iter()
        .enumerate()
        .map(|(index, nutzung)| {
            let request_id = format!("req-{index}");
            let dedupe_key = dedupe_schluessel(&kontext, index, &nutzung);
            Request {
                schema_version: 0,
                run_id: kontext.run_id.clone(),
                request_id,
                parent: None,
                provider: nutzung.provider.clone(),
                model_requested: kontext.model_requested.clone(),
                model_served: nutzung.model_served.clone(),
                endpoint: Wert::Unbekannt,
                tier: Wert::Unbekannt,
                request_key: Wert::Unbekannt,
                tokens_input_uncached: nutzung.zaehler.input_uncached.clone(),
                tokens_cache_read: nutzung.zaehler.cache_read.clone(),
                tokens_cache_write: nutzung.zaehler.cache_write.clone(),
                tokens_output: nutzung.zaehler.output.clone(),
                tokens_reasoning: nutzung.zaehler.reasoning.clone(),
                units_kind: "none".to_owned(),
                units: Wert::Bekannt(0),
                raw_usage_json: nutzung.roh.clone(),
                wall_ms: Wert::Unbekannt,
                active_ms: Wert::Unbekannt,
                dedupe_key,
                source: quelle.as_str().to_owned(),
            }
        })
        .collect()
}

/// Projiziert die `billing`-Datensaetze eines Laufs. `actual_bill` wird nur
/// gesetzt, wenn eine Rechnung aus den Eingaben zur `provider_request_id`
/// passt; CLI-gemeldete Kosten bleiben `estimate`.
pub fn projiziere_billing(
    ereignisse: &[Ereignis],
    modus: BillingModus,
    preise: &PreisTabelle,
    eingaben: &BillingEingaben,
) -> Vec<Billing> {
    let (kontext, werte) = nutzungen(ereignisse);
    werte
        .into_iter()
        .enumerate()
        .map(|(index, nutzung)| {
            let request_id = format!("req-{index}");
            let eintrag = nutzung
                .model_served
                .bekannt()
                .and_then(|modell| preise.finde_eintrag(&nutzung.provider, modell));
            let fenster = eintrag.and_then(|eintrag| {
                waehle_fenster(eintrag, &nutzung.provider, &nutzung.ts, &nutzung.zaehler)
            });
            let computed = match modus {
                // Lokale Ausfuehrung verursacht keine Anbieterkosten. Das ist
                // bekannt und unabhaengig von Preistabelle oder gemeldeten Tokens.
                BillingModus::Local => Wert::Bekannt(0),
                _ => match fenster {
                    Some(fenster) => listenpreis(fenster, &nutzung.zaehler),
                    None => Wert::Unbekannt,
                },
            };
            let reported = nutzung.cost_micro_usd.clone();
            let rechnung = nutzung
                .provider_request_id
                .bekannt()
                .and_then(|id| eingaben.rechnungen.get(id).copied());
            let (cost_basis, cost_billed, cost_status) = match rechnung {
                Some(betrag) => (
                    "actual_bill".to_owned(),
                    Wert::Bekannt(betrag),
                    "billed".to_owned(),
                ),
                None => match modus {
                    BillingModus::ApiMetered
                    | BillingModus::GatewayCredit
                    | BillingModus::SubscriptionSeat => (
                        "estimate".to_owned(),
                        Wert::Unbekannt,
                        "estimated".to_owned(),
                    ),
                    BillingModus::Local | BillingModus::Mixed | BillingModus::Unbekannt => {
                        ("unknown".to_owned(), Wert::Unbekannt, "unknown".to_owned())
                    }
                },
            };
            let quota_window_id = match modus {
                BillingModus::SubscriptionSeat => {
                    Some(eingaben.quota_fenster.clone().unwrap_or(Wert::Unbekannt))
                }
                BillingModus::ApiMetered | BillingModus::Local => None,
                BillingModus::GatewayCredit | BillingModus::Mixed | BillingModus::Unbekannt => None,
            };
            Billing {
                schema_version: 0,
                run_id: kontext.run_id.clone(),
                request_id,
                billing_mode: modus.as_str().to_owned(),
                cost_basis,
                cost_reported_micro_usd: reported,
                cost_computed_micro_usd: computed,
                cost_billed_micro_usd: cost_billed,
                cost_status,
                price_table_version: match eintrag {
                    Some(_) => Wert::Bekannt(preise.version.clone()),
                    None => Wert::Unbekannt,
                },
                quota_window_id,
            }
        })
        .collect()
}

/// Projiziert Requests und Billings gemeinsam.
pub fn projiziere(
    ereignisse: &[Ereignis],
    quelle: Quelle,
    modus: BillingModus,
    preise: &PreisTabelle,
    eingaben: &BillingEingaben,
) -> Projektion {
    let requests = projiziere_requests(ereignisse, quelle);
    let billings = projiziere_billing(ereignisse, modus, preise, eingaben);
    let run_id = requests
        .first()
        .map(|request| request.run_id.clone())
        .or_else(|| billings.first().map(|billing| billing.run_id.clone()))
        .or_else(|| ereignisse.first().map(|ereignis| ereignis.run_id.clone()));
    let end_status = ereignisse
        .iter()
        .rev()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => Some(beendet.status),
            _ => None,
        });
    Projektion {
        run_id,
        requests,
        billings,
        end_status,
    }
}

#[cfg(test)]
mod tests {
    use kalnor_protocol::ereignis::{LaufGestartet, Nutzung};
    use kalnor_protocol::{NeuesEreignis, Payload, Wert};

    use super::{
        BillingEingaben, BillingModus, Quelle, dedupe_schluessel, modell_served, projiziere,
        projiziere_billing, projiziere_requests,
    };
    use crate::preise::PreisTabelle;

    const RUN: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RUN_B: &str = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn gestartet(backend: &str, session: Option<&str>) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: "2026-11-08T10:00:00.000Z".to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::RunStarted(LaufGestartet {
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: None,
                reasoning: None,
                backend: backend.to_owned(),
                session_id: session
                    .map(|text| Wert::Bekannt(text.to_owned()))
                    .unwrap_or(Wert::Unbekannt),
                model: Wert::Bekannt("claude-sonnet-5-5".to_owned()),
                cwd: Wert::Bekannt("/work".to_owned()),
                effort: None,
            }),
        }
    }

    fn nutzung(
        provider: &str,
        provider_request_id: Wert<String>,
        input: Wert<u64>,
        output: Wert<u64>,
        modelle: &[&str],
        raw: serde_json::Value,
    ) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: "2026-11-08T10:00:01.000Z".to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::Usage(Nutzung {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: Wert::Bekannt(0),
                cache_write_tokens: Wert::Bekannt(0),
                reasoning_tokens: Wert::Bekannt(0),
                cost_micro_usd: Wert::Unbekannt,
                models: modelle.iter().map(|m| (*m).to_owned()).collect(),
                provider: provider.to_owned(),
                provider_request_id,
                raw,
                duration_ms: None,
            }),
        }
    }

    fn ereignisse(
        run_id: &str,
        provider: &str,
        provider_request_id: Wert<String>,
        input: Wert<u64>,
        output: Wert<u64>,
    ) -> Vec<kalnor_protocol::Ereignis> {
        let mut liste = vec![gestartet(provider, Some("sess-1"))];
        liste.push(nutzung(
            provider,
            provider_request_id,
            input,
            output,
            &["claude-sonnet-5-5"],
            serde_json::json!({"input_tokens": 10}),
        ));
        liste
            .into_iter()
            .enumerate()
            .map(|(seq, neu)| kalnor_protocol::Ereignis {
                schema_version: neu.schema_version,
                run_id: run_id.to_owned(),
                seq: seq as u64,
                ts: neu.ts,
                actor_id: neu.actor_id,
                payload: neu.payload,
                prev_hash: "0".repeat(64),
            })
            .collect()
    }

    fn eingaben() -> BillingEingaben {
        BillingEingaben::default()
    }

    #[test]
    fn nur_genau_ein_bekanntes_modell_wird_bepreist() {
        assert_eq!(
            modell_served(&["claude-sonnet-5-5".to_owned()]),
            Wert::Bekannt("claude-sonnet-5-5".to_owned())
        );
        assert_eq!(modell_served(&["unknown".to_owned()]), Wert::Unbekannt);
        assert_eq!(
            modell_served(&["haiku".to_owned(), "sonnet".to_owned()]),
            Wert::Unbekannt
        );
    }

    #[test]
    fn projektion_ist_beim_neuaufbau_gleich() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let erstens = projiziere(
            &ereignisse(
                RUN,
                "anthropic",
                Wert::Bekannt("msg_1".to_owned()),
                Wert::Bekannt(10),
                Wert::Bekannt(20),
            ),
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &eingaben(),
        );
        let zweitens = projiziere(
            &ereignisse(
                RUN,
                "anthropic",
                Wert::Bekannt("msg_1".to_owned()),
                Wert::Bekannt(10),
                Wert::Bekannt(20),
            ),
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &eingaben(),
        );
        assert_eq!(erstens, zweitens);
        assert_eq!(erstens.requests.len(), 1);
        assert_eq!(erstens.requests[0].provider, "anthropic");
        assert_eq!(erstens.requests[0].tokens_input_uncached, Wert::Bekannt(10));
        assert_eq!(erstens.requests[0].request_key, Wert::Unbekannt);
    }

    #[test]
    fn dedupe_key_ist_hash_des_provider_id_tupels() {
        let live = projiziere_requests(
            &ereignisse(
                RUN,
                "anthropic",
                Wert::Bekannt("msg_1".to_owned()),
                Wert::Bekannt(10),
                Wert::Bekannt(20),
            ),
            Quelle::Live,
        );
        let import = projiziere_requests(
            &ereignisse(
                RUN_B,
                "anthropic",
                Wert::Bekannt("msg_1".to_owned()),
                Wert::Bekannt(999),
                Wert::Bekannt(999),
            ),
            Quelle::Import,
        );
        assert_eq!(live[0].dedupe_key, import[0].dedupe_key);
        assert_eq!(live[0].dedupe_key.len(), 64);
    }

    #[test]
    fn dedupe_fallback_nutzt_session_und_zaehler() {
        let kontext = super::LaufKontext {
            session_id: Some("sess".to_owned()),
            model_requested: Wert::Unbekannt,
            run_id: RUN.to_owned(),
        };
        let zaehler = super::TokenZaehler {
            input_uncached: Wert::Bekannt(1),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(1),
            reasoning: Wert::Unbekannt,
        };
        let werte = super::NutzungsWerte {
            zaehler_gespeichert: zaehler.clone(),
            zaehler,
            cost_micro_usd: Wert::Unbekannt,
            model_served: Wert::Bekannt("m".to_owned()),
            provider: "anthropic".to_owned(),
            provider_request_id: Wert::Unbekannt,
            roh: serde_json::json!({}),
            ts: "2026-11-10T10:00:00.000Z".to_owned(),
        };
        let mit_session = dedupe_schluessel(&kontext, 0, &werte);
        assert_eq!(mit_session.len(), 64);
        let mut kontext_ohne_session = super::LaufKontext {
            session_id: None,
            model_requested: Wert::Unbekannt,
            run_id: RUN.to_owned(),
        };
        kontext_ohne_session.run_id = RUN.to_owned();
        assert_ne!(
            dedupe_schluessel(&kontext_ohne_session, 0, &werte),
            mit_session
        );
    }

    #[test]
    fn billing_ohne_rechnung_bleibt_estimate() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut ereignisse = ereignisse(
            RUN,
            "deepseek",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(1_000_000),
            Wert::Bekannt(1_000_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.cost_micro_usd = Wert::Bekannt(41_200);
            nutzung.models = vec!["deepseek-flash".to_owned()];
            nutzung.provider = "deepseek".to_owned();
        }
        let billings =
            projiziere_billing(&ereignisse, BillingModus::ApiMetered, tabelle, &eingaben());
        assert_eq!(billings[0].cost_basis, "estimate");
        assert_eq!(billings[0].cost_reported_micro_usd, Wert::Bekannt(41_200));
        assert_eq!(billings[0].cost_billed_micro_usd, Wert::Unbekannt);
        assert_eq!(billings[0].quota_window_id, None);
    }

    #[test]
    fn billing_mit_rechnung_ist_actual_bill() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut e = eingaben();
        e.rechnungen.insert("msg_1".to_owned(), 40_000);
        let mut ereignisse = ereignisse(
            RUN,
            "deepseek",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(1_000_000),
            Wert::Bekannt(1_000_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.cost_micro_usd = Wert::Bekannt(41_200);
            nutzung.models = vec!["deepseek-flash".to_owned()];
            nutzung.provider = "deepseek".to_owned();
        }
        let billings = projiziere_billing(&ereignisse, BillingModus::ApiMetered, tabelle, &e);
        assert_eq!(billings[0].cost_basis, "actual_bill");
        assert_eq!(billings[0].cost_billed_micro_usd, Wert::Bekannt(40_000));
        assert_eq!(billings[0].cost_status, "billed");
    }

    #[test]
    fn abo_ohne_fenster_ist_unbekannt() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut ereignisse = ereignisse(
            RUN,
            "deepseek",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(1_000_000),
            Wert::Bekannt(1_000_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.models = vec!["deepseek-flash".to_owned()];
            nutzung.provider = "deepseek".to_owned();
        }
        let billings = projiziere_billing(
            &ereignisse,
            BillingModus::SubscriptionSeat,
            tabelle,
            &eingaben(),
        );
        assert_eq!(billings[0].quota_window_id, Some(Wert::Unbekannt));
    }

    fn computed_fuer(provider: &str, modell: &str) -> Wert<u64> {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut ereignisse = ereignisse(
            RUN,
            provider,
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(1_000_000),
            Wert::Bekannt(1_000_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.models = vec![modell.to_owned()];
        }
        projiziere_billing(&ereignisse, BillingModus::ApiMetered, tabelle, &eingaben())
            .remove(0)
            .cost_computed_micro_usd
    }

    #[test]
    fn anthropic_und_openai_haben_listenpreis_aus_einzelfenster() {
        // opus-5-5: 4 + 20 USD je 1M Tokens; gpt-5.5: 5 + 30 USD.
        assert_eq!(
            computed_fuer("anthropic", "claude-opus-5-5"),
            Wert::Bekannt(24_000_000)
        );
        assert_eq!(
            computed_fuer("openai", "gpt-5.5"),
            Wert::Bekannt(35_000_000)
        );
    }

    /// `cost_computed` einer Haiku-5.5-Anfrage mit gegebenen Eingabezaehlern
    /// (neu, Cache gelesen, Cache geschrieben) und 1000 Output-Tokens.
    fn haiku_computed(neu: Wert<u64>, gelesen: Wert<u64>, geschrieben: Wert<u64>) -> Wert<u64> {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut ereignisse = ereignisse(
            RUN,
            "anthropic",
            Wert::Bekannt("msg_1".to_owned()),
            neu,
            Wert::Bekannt(1_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.models = vec!["claude-haiku-5-5".to_owned()];
            nutzung.cache_read_tokens = gelesen;
            nutzung.cache_write_tokens = geschrieben;
        }
        projiziere_billing(&ereignisse, BillingModus::ApiMetered, tabelle, &eingaben())
            .remove(0)
            .cost_computed_micro_usd
    }

    #[test]
    fn haiku_kosten_folgen_der_promptlaenge() {
        let bekannt = Wert::Bekannt;
        // Unteres Fenster: 100.000 * 0,10 + 1.000 * 0,50 USD je 1M = 10.500 Mikro-USD.
        assert_eq!(
            haiku_computed(bekannt(100_000), bekannt(0), bekannt(0)),
            bekannt(10_500)
        );
        // Oberes Fenster ab 100.001: 100.001 * 0,50 + 1.000 * 2,50 = 52.500,5 -> 52.501.
        assert_eq!(
            haiku_computed(bekannt(100_001), bekannt(0), bekannt(0)),
            bekannt(52_501)
        );
        // Cache zaehlt zur Promptlaenge: 1 neu + 100.000 gelesen -> oberes Fenster
        // (1 * 0,50 + 100.000 * 0,05 + 1.000 * 2,50 = 7.500,5 -> 7.501).
        assert_eq!(
            haiku_computed(bekannt(1), bekannt(100_000), bekannt(0)),
            bekannt(7_501)
        );
    }

    #[test]
    fn haiku_kosten_ohne_vollstaendige_zaehler_sind_unbekannt() {
        let bekannt = Wert::Bekannt;
        assert_eq!(
            haiku_computed(Wert::Unbekannt, bekannt(0), bekannt(0)),
            Wert::Unbekannt
        );
        assert_eq!(
            haiku_computed(bekannt(10), Wert::Unbekannt, bekannt(0)),
            Wert::Unbekannt
        );
        assert_eq!(
            haiku_computed(bekannt(10), bekannt(0), Wert::Unbekannt),
            Wert::Unbekannt
        );
    }

    #[test]
    fn fehlender_preis_bleibt_unbekannt_nie_null() {
        assert_eq!(
            computed_fuer("anthropic", "claude-gibts-nicht"),
            Wert::Unbekannt
        );
        assert_eq!(computed_fuer("sonst", "gpt-5.5"), Wert::Unbekannt);
    }

    #[test]
    fn mehrere_modelle_bleiben_ohne_listenpreis() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut ereignisse = ereignisse(
            RUN,
            "deepseek",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(1_000_000),
            Wert::Bekannt(1_000_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.models = vec!["deepseek-flash".to_owned(), "sonnet".to_owned()];
            nutzung.provider = "deepseek".to_owned();
        }
        let billings = projiziere_billing(
            &ereignisse,
            BillingModus::SubscriptionSeat,
            tabelle,
            &eingaben(),
        );
        assert_eq!(billings[0].cost_computed_micro_usd, Wert::Unbekannt);
    }

    #[test]
    fn lokale_ausfuehrung_hat_bekannte_nullkosten() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut ereignisse = ereignisse(
            RUN,
            "lokal",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(1_000),
            Wert::Bekannt(2_000),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.cost_micro_usd = Wert::Unbekannt;
            nutzung.models = vec!["qwen3-coder".to_owned()];
            nutzung.provider = "lokal".to_owned();
        }
        let billings = projiziere_billing(&ereignisse, BillingModus::Local, tabelle, &eingaben());
        assert_eq!(billings[0].cost_computed_micro_usd, Wert::Bekannt(0));
        assert_eq!(billings[0].cost_reported_micro_usd, Wert::Unbekannt);
        assert_eq!(billings[0].quota_window_id, None);
    }

    #[test]
    fn projektion_erzeugt_gueltige_datensaetze() {
        let mut ereignisse = ereignisse(
            RUN,
            "anthropic",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(10),
            Wert::Bekannt(20),
        );
        if let Payload::Usage(nutzung) = &mut ereignisse[1].payload {
            nutzung.raw =
                serde_json::json!({"input_tokens": 10, "output_tokens": 20, "ratio": 0.5});
        }
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let projektion = projiziere(
            &ereignisse,
            Quelle::Live,
            BillingModus::ApiMetered,
            tabelle,
            &eingaben(),
        );
        assert_eq!(projektion.run_id.as_deref(), Some(RUN));
        assert_eq!(projektion.requests.len(), 1);
        assert_eq!(projektion.billings.len(), 1);
        let request_wert = serde_json::to_value(&projektion.requests[0]).unwrap();
        kalnor_protocol::vertrag::pruefe_vertrag("request", &request_wert).unwrap();
        let billing_wert = serde_json::to_value(&projektion.billings[0]).unwrap();
        kalnor_protocol::vertrag::pruefe_vertrag("billing", &billing_wert).unwrap();
        assert_eq!(
            projektion.requests[0].raw_usage_json,
            serde_json::json!({"input_tokens": 10, "output_tokens": 20, "ratio": 0.5})
        );
    }

    fn deepseek_computed(
        output: u64,
        reasoning: u64,
        raw: serde_json::Value,
    ) -> (Wert<u64>, Wert<u64>) {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let mut liste = ereignisse(
            RUN,
            "deepseek",
            Wert::Bekannt("msg_1".to_owned()),
            Wert::Bekannt(0),
            Wert::Bekannt(output),
        );
        if let Payload::Usage(nutzung) = &mut liste[1].payload {
            nutzung.models = vec!["deepseek-flash".to_owned()];
            nutzung.reasoning_tokens = Wert::Bekannt(reasoning);
            nutzung.raw = raw;
        }
        let b =
            projiziere_billing(&liste, BillingModus::ApiMetered, tabelle, &eingaben()).remove(0);
        let r = projiziere_requests(&liste, Quelle::Live).remove(0);
        (b.cost_computed_micro_usd, r.tokens_output)
    }

    #[test]
    fn altereignis_deepseek_disjunkt_wird_aus_raw_gleich_bepreist() {
        let alt = deepseek_computed(47, 139, serde_json::json!({"completion_tokens": 186}));
        let neu = deepseek_computed(186, 139, serde_json::json!({"completion_tokens": 186}));
        assert_eq!(alt, neu);
        assert_eq!(alt.1, Wert::Bekannt(186));
        assert!(matches!(alt.0, Wert::Bekannt(kosten) if kosten > 0));
    }

    #[test]
    fn ohne_oder_unplausibles_raw_bleibt_gespeicherter_output() {
        assert_eq!(
            deepseek_computed(47, 139, serde_json::json!({})).1,
            Wert::Bekannt(47)
        );
        assert_eq!(
            deepseek_computed(47, 139, serde_json::json!({"completion_tokens": 10})).1,
            Wert::Bekannt(47)
        );
    }
}
