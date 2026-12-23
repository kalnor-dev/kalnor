//! Anbieter-Registry, nur lesend. Beschreibt, was ein Anbieter kann und kostet: Protokoll, Basis-URL,
//! Herkunft des Schluessels (Name einer Umgebungsvariable, nie der Schluessel), Dialekt,
//! Fehlercodes, Modelle und Preise. Der Lauf nutzt die Registry aus `crate::backend`: die
//! eingebettete und, seit P4, die Eintraege der eigenen Datei, soweit sie `openai_chat`
//! sprechen. Eine unbrauchbare Datei trifft nur eigene Anbieter; eingebettete laufen weiter.
//!
//! Geladen wird die eingebettete `config/providers.v1.json`; eine Datei gleichen Namens im
//! Konfigurationsordner ergaenzt je `id` (neue `id` kommt hinzu, gleiche `id` ersetzt den
//! eingebetteten Eintrag vollstaendig). Pruefung: JSON, Schema (`schemas/providers.schema.json`,
//! `additionalProperties: false`), Regeln R1 bis R12 und S1 bis S3. Ein vorhandener, aber
//! ungueltiger Override ist ein Fehler ohne Rueckfall. Fehlertexte nennen Ort und Regel, nie
//! Werte aus der Datei.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use kalnor_ledger::preise::{FensterEintrag, PreisEintrag, PreisTabelle, fenster_name};
use kalnor_provider::profil::{
    AnbieterProfil, AuthArt as PAuth, FehlerRegeln, Protokoll as PProtokoll, QuotaFehlerRegel,
    ReasoningRegel, TokenGrenzFeld, ToolMessageForm, UsageArt, externe_url_pruefen,
};
use kalnor_sandbox::Vertraulichkeitsklasse;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::kette::router::{LeiterRolle, Politik};

const SCHEMA: &str = include_str!("../../../schemas/providers.schema.json");

/// Namen, die ein Registry-Eintrag nie tragen darf: feste Backends und Reservierte.
const RESERVIERTE_IDS: [&str; 7] = ["claude", "codex", "agy", "local", "lokal", "chain", "check"];

/// Variablen, die eine Abo-CLI auf API-Abrechnung umschalten (S5).
const ABO_CLI_VARIABLEN: [&str; 3] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "CODEX_API_KEY"];

/// Variablen der Abo-CLIs sind fest an ihren kanonischen Host gebunden (Abweichung von F5/S5:
/// sie bleiben nutzbar, aber nie fuer einen anderen Host).
const KANONISCHE_HOSTS: [(&str, &str); 3] = [
    ("ANTHROPIC_API_KEY", "api.anthropic.com"),
    ("OPENAI_API_KEY", "api.openai.com"),
    ("CODEX_API_KEY", "api.openai.com"),
];

/// Dokumentierte Test-Ueberschreibung der Basis-URL fuer alle Anbieter.
const BASIS_URL_VARIABLE_ALLE: &str = kalnor_provider::profil::BASE_URL_VARIABLE;

/// Woher ein Eintrag stammt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Herkunft {
    /// Eingebettete `config/providers.v1.json`.
    Eingebettet,
    /// Datei im Konfigurationsordner.
    Konfig,
}

impl Herkunft {
    /// Name in CLI und Web (`embedded`, `config`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Herkunft::Eingebettet => "embedded",
            Herkunft::Konfig => "config",
        }
    }
}

/// Protokoll des Endpunkts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Protokoll {
    /// OpenAI-kompatible Chat Completions.
    #[serde(rename = "openai_chat")]
    OpenaiChat,
    /// Anthropic Messages API.
    #[serde(rename = "anthropic_messages")]
    AnthropicMessages,
}

impl Protokoll {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Protokoll::OpenaiChat => "openai_chat",
            Protokoll::AnthropicMessages => "anthropic_messages",
        }
    }
}

/// Art der Authentifizierung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum AuthArt {
    /// `Authorization: Bearer <Schluessel>`.
    #[serde(rename = "bearer")]
    Bearer,
    /// `x-api-key: <Schluessel>` (nur `anthropic_messages`).
    #[serde(rename = "x_api_key")]
    XApiKey,
    /// Keine Authentifizierung.
    #[serde(rename = "none")]
    Keine,
}

/// Herkunft des Schluessels: genau ein Umgebungsvariablenname.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchluesselQuelle {
    pub env: String,
}

/// Authentifizierung eines Anbieters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub kind: AuthArt,
    pub key_source: Option<SchluesselQuelle>,
}

/// Abrechnungsart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Abrechnung {
    /// Echtes Geld nach Verbrauch.
    #[serde(rename = "api_metered")]
    ApiMetered,
    /// Eigener Server, kostet nichts, kein Preis.
    #[serde(rename = "self_hosted")]
    SelfHosted,
}

impl Abrechnung {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Abrechnung::ApiMetered => "api_metered",
            Abrechnung::SelfHosted => "self_hosted",
        }
    }
}

/// Dialekt-Schalter (feste Liste, kein Mapping beliebiger APIs).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dialekt {
    pub reasoning_replay: Option<String>,
    pub tool_message: Option<String>,
    #[serde(default)]
    pub max_tokens_field: Option<String>,
    pub usage: String,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    pub anthropic_version: Option<String>,
    pub cache_ttl: Option<String>,
    /// Antworten als Strom (SSE) holen; ohne Angabe `false` (konservativ, Paket R23).
    #[serde(default)]
    pub stream: Option<bool>,
}

/// Status und Fehlercodes je Fehlerklasse (Daten fuer P6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fehlercodes {
    #[serde(default)]
    pub billing_status: Vec<u16>,
    #[serde(default)]
    pub billing_codes: Vec<String>,
    #[serde(default)]
    pub overload_codes: Vec<String>,
    #[serde(default)]
    pub rate_limit_codes: Vec<String>,
    #[serde(default)]
    pub quota_window_codes: Vec<String>,
    #[serde(default)]
    pub context_codes: Vec<String>,
    #[serde(default)]
    pub policy_codes: Vec<String>,
}

/// Wiederholungsregeln der Ebene 1.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wiederholung {
    #[serde(default = "versuche_standard")]
    pub attempts: u8,
    #[serde(default = "retry_after_standard")]
    pub max_retry_after_ms: u32,
}

fn versuche_standard() -> u8 {
    3
}

fn retry_after_standard() -> u32 {
    30_000
}

impl Default for Wiederholung {
    fn default() -> Self {
        Wiederholung {
            attempts: versuche_standard(),
            max_retry_after_ms: retry_after_standard(),
        }
    }
}

/// Guthabenabfrage (nur feste Arten).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guthaben {
    pub kind: String,
}

/// Reasoning-Faehigkeit eines Modells.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reasoning {
    pub param: String,
    pub levels: Vec<String>,
}

/// Ein Preisfenster eines Inline-Preises.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreisFenster {
    pub name: String,
    pub input_uncached_micro_usd_per_mtok: Value,
    pub cache_read_micro_usd_per_mtok: Value,
    pub cache_write_micro_usd_per_mtok: Value,
    pub output_micro_usd_per_mtok: Value,
    pub reasoning_micro_usd_per_mtok: Value,
}

/// Inline-Preis eines Modells mit Quelle und Abrufdatum.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlinePreis {
    pub source: String,
    pub windows: Vec<PreisFenster>,
}

/// Ein Modell eines Anbieters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Modell {
    pub id: String,
    #[serde(default)]
    pub default: bool,
    pub family: String,
    pub tools: bool,
    #[serde(default)]
    pub vision: bool,
    /// `None` heisst `"unknown"`.
    #[serde(deserialize_with = "zahl_oder_unbekannt")]
    pub context_tokens: Option<u64>,
    #[serde(default, deserialize_with = "zahl_oder_unbekannt")]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning: Option<Reasoning>,
    #[serde(default)]
    pub price: Option<InlinePreis>,
}

fn zahl_oder_unbekannt<'de, D>(d: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Value::deserialize(d)? {
        Value::Number(n) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("keine Ganzzahl")),
        Value::String(s) if s == "unknown" => Ok(None),
        _ => Err(serde::de::Error::custom("weder Zahl noch unknown")),
    }
}

/// Ein Eintrag der Registry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anbieter {
    pub id: String,
    pub display_name: String,
    /// Datenschutzhinweis der Oberflaeche (optional; ohne Angabe ein allgemeiner Hinweis).
    #[serde(default)]
    pub data_note: Option<String>,
    pub protocol: Protokoll,
    pub base_url: String,
    pub auth: Auth,
    /// Immer `external` (R12); das Schema laesst nur diesen Wert zu.
    pub class: String,
    pub billing_mode: Abrechnung,
    pub price_provider: Option<String>,
    pub allow_unlisted_models: bool,
    pub dialect: Dialekt,
    #[serde(default)]
    pub errors: Fehlercodes,
    #[serde(default)]
    pub retry: Wiederholung,
    #[serde(default)]
    pub balance: Option<Guthaben>,
    pub models: Vec<Modell>,
}

impl Anbieter {
    /// Host der Basis-URL (kleingeschrieben, ohne Klammern und Port).
    #[must_use]
    pub fn host(&self) -> String {
        host_von(&self.base_url).unwrap_or_default()
    }

    /// Origin der Basis-URL (Schema, Host, effektiver Port): `https://api.deepseek.com:443`.
    /// Eine Schluesselvariable ist an genau einen Origin gebunden (R5, S3).
    #[must_use]
    pub fn origin(&self) -> String {
        let schema = self.base_url.split("://").next().unwrap_or_default();
        let port = self
            .base_url
            .parse::<ureq::http::Uri>()
            .ok()
            .and_then(|u| u.port_u16())
            .unwrap_or(if schema == "https" { 443 } else { 80 });
        format!("{schema}://{}:{port}", self.host())
    }

    /// Name der Schluessel-Umgebungsvariable; `None` bei `auth.kind: none`.
    #[must_use]
    pub fn schluessel_variable(&self) -> Option<&str> {
        self.auth.key_source.as_ref().map(|q| q.env.as_str())
    }
}

impl Anbieter {
    /// Standardmodell (`models[].default`).
    #[must_use]
    pub fn standard_modell(&self) -> Option<&str> {
        self.models
            .iter()
            .find(|m| m.default)
            .map(|m| m.id.as_str())
    }

    /// Provider-Profil fuer einen Lauf (Registry-Eintrag statt der frueheren Konstruktoren).
    /// Die Basis-URL folgt den Ueberschreibungen fuer eingebettete Eintraege (K-C:
    /// `KALNOR_PROVIDER_BASE_URL` nur Loopback, `<ID>_BASE_URL`); ein Eintrag aus der
    /// Datei geht immer nur an seine eigene `base_url`. Fehler bei Protokoll oder Dialekt,
    /// die der OpenAI-Adapter nicht kennt.
    pub fn profil(&self, herkunft: Herkunft, modell: String) -> Result<AnbieterProfil, String> {
        let base_url = match herkunft {
            Herkunft::Eingebettet => kalnor_provider::basis_url_aufloesen(&self.id, &self.base_url)
                .map_err(|e| e.to_string())?,
            Herkunft::Konfig => {
                // Die Regeln des Laders gelten im Laufpfad ein zweites Mal: ein Eintrag aus
                // der Datei geht nur an seine eigene, geprueft `base_url`.
                self.konfig_laufzeit_pruefen()?;
                self.base_url.clone()
            }
        };
        self.profil_mit_basis(modell, base_url)
    }

    /// Laufzeitpruefung eines Eintrags aus der Datei (Wiederholung von R3 bis R7, S1 bis S3
    /// und S7 des Laders): Schluesselvariable nach Muster und nie `KALNOR_*`, Abo-CLI-
    /// Variablen nur am kanonischen Host, Adresse nach S1 und S2, Kopfzeilen aus der
    /// Erlaubtliste. Die Meldungen nennen nie einen Wert aus der Datei.
    fn konfig_laufzeit_pruefen(&self) -> Result<(), String> {
        if let Some(env) = self.schluessel_variable()
            && (!schluessel_variable_gueltig(env) || env.starts_with("KALNOR_"))
        {
            return Err(format!(
                "Anbieter {}: Schlüsselvariable nicht zulässig (nur GROSSBUCHSTABEN_API_KEY, nie KALNOR_*)",
                self.id
            ));
        }
        anbieter_pruefen(self).map_err(|regel| format!("Anbieter {}: {regel}", self.id))?;
        for wert in self.dialect.extra_headers.values() {
            if wert.len() > 200 || !wert.bytes().all(|b| (0x20..0x7f).contains(&b)) {
                return Err(format!("Anbieter {}: S7 verletzt: Kopfzeilenwert", self.id));
            }
        }
        Ok(())
    }

    /// Wie [`Anbieter::profil`] mit fester Basis-URL (ohne Umgebung).
    pub fn profil_mit_basis(
        &self,
        modell: String,
        base_url: String,
    ) -> Result<AnbieterProfil, String> {
        let anthropic = self.protocol == Protokoll::AnthropicMessages;
        let auth = match self.auth.kind {
            AuthArt::Bearer => PAuth::Bearer,
            AuthArt::Keine => PAuth::Kein,
            AuthArt::XApiKey => PAuth::XApiKey,
        };
        // Der Loader prueft die Paarung (R7); im Laufpfad gilt sie ein zweites Mal.
        if anthropic != (auth == PAuth::XApiKey) {
            return Err(format!(
                "Anbieter {}: x_api_key gehört genau zu anthropic_messages",
                self.id
            ));
        }
        let reasoning = match self.dialect.reasoning_replay.as_deref() {
            // Anthropic: die Inhaltsbloecke (Thinking mit Signatur) bleiben unveraendert in der
            // Nachricht (`anthropic_content`) und gehen so zurueck.
            _ if anthropic => ReasoningRegel::NachrichtUnveraendert,
            Some("reasoning_content") => ReasoningRegel::ReasoningContentMitsenden,
            Some("message_verbatim") => ReasoningRegel::NachrichtUnveraendert,
            Some("drop") | None => ReasoningRegel::NichtAusgeben,
            Some(anderes) => {
                return Err(format!(
                    "Anbieter {}: unbekannter Dialekt reasoning_replay {anderes}",
                    self.id
                ));
            }
        };
        let tool_message_form = match self.dialect.tool_message.as_deref() {
            Some("tool_call_id_and_name") => ToolMessageForm::NameUndToolCallId,
            Some("tool_call_id") | None => ToolMessageForm::NurToolCallId,
            Some(anderes) => {
                return Err(format!(
                    "Anbieter {}: unbekannter Dialekt tool_message {anderes}",
                    self.id
                ));
            }
        };
        let token_grenzfeld = match self.dialect.max_tokens_field.as_deref() {
            Some("max_tokens") => TokenGrenzFeld::MaxTokens,
            Some("max_completion_tokens") => TokenGrenzFeld::MaxCompletionTokens,
            None => TokenGrenzFeld::Kein,
            Some(anderes) => {
                return Err(format!(
                    "Anbieter {}: unbekannter Dialekt max_tokens_field {anderes}",
                    self.id
                ));
            }
        };
        let usage = match self.dialect.usage.as_str() {
            "anthropic" if anthropic => UsageArt::Anthropic,
            "openai" if !anthropic => UsageArt::OpenAi,
            "deepseek" if !anthropic => UsageArt::DeepSeek,
            "kimi" if !anthropic => UsageArt::Kimi,
            anderes => {
                return Err(format!(
                    "Anbieter {}: Dialekt usage {anderes} gibt es für openai_chat nicht",
                    self.id
                ));
            }
        };
        let klasse = match self.class.as_str() {
            "external" => Vertraulichkeitsklasse::ApiExtern,
            anderes => {
                return Err(format!(
                    "Anbieter {}: Klasse {anderes} ist im Lauf noch nicht zugelassen",
                    self.id
                ));
            }
        };
        Ok(AnbieterProfil {
            name: self.id.clone(),
            base_url,
            modell,
            schluessel_variable: self.schluessel_variable().unwrap_or_default().to_owned(),
            klasse,
            reasoning,
            tool_message_form,
            token_grenzfeld,
            quota_fehler: QuotaFehlerRegel {
                status_werte: self.errors.billing_status.clone(),
                fehler_codes: self.errors.billing_codes.clone(),
            },
            fehler: FehlerRegeln {
                overload_codes: self.errors.overload_codes.clone(),
                rate_limit_codes: self.errors.rate_limit_codes.clone(),
                quota_window_codes: self.errors.quota_window_codes.clone(),
                context_codes: self.errors.context_codes.clone(),
                policy_codes: self.errors.policy_codes.clone(),
                max_retry_after_ms: u64::from(self.retry.max_retry_after_ms),
            },
            auth,
            versuche: usize::from(self.retry.attempts),
            server: None,
            server_art: None,
            reasoning_effort: None,
            // Rettung von Textaufrufen ist ein Merkmal von `local` (nicht in der Registry).
            text_toolcall_rettung: false,
            usage,
            extra_headers: self
                .dialect
                .extra_headers
                .iter()
                .map(|(name, wert)| (name.clone(), wert.clone()))
                .collect(),
            // Strom nach `dialect.stream`, auch fuer anthropic_messages (SSE der Messages API).
            strom: self.dialect.stream.unwrap_or(false),
            protokoll: if anthropic {
                PProtokoll::AnthropicMessages
            } else {
                PProtokoll::OpenAiChat
            },
            anthropic_version: self.dialect.anthropic_version.clone().unwrap_or_default(),
            cache_ttl: self.dialect.cache_ttl.clone().filter(|_| anthropic),
        })
    }
}

/// Ein Eintrag samt Herkunft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eintrag {
    pub herkunft: Herkunft,
    pub anbieter: Anbieter,
}

/// Die geladene und geprueften Registry. Nur ueber [`Registry::laden`] und
/// [`Registry::standard`] erzeugbar.
#[derive(Debug, Clone)]
pub struct Registry {
    eintraege: Vec<Eintrag>,
    sha256: String,
}

impl Registry {
    /// Leere Fallback-Registry (nur falls eingebettete Daten wider Erwarten nicht lesbar sind).
    #[must_use]
    pub fn leer() -> Registry {
        Registry {
            eintraege: Vec::new(),
            sha256: String::new(),
        }
    }

    /// Nur die eingebettete Registry.
    pub fn standard() -> Result<Registry, String> {
        Registry::laden(None, None)
    }

    /// Die eingebettete Registry fuer den Laufpfad, ohne Schema- und Regelpruefung. Der
    /// Inhalt ist Teil des Binarys und wird von `standard` im Test (`eingebettet_ungeprueft_
    /// gleicht_standard`) vollstaendig geprueft; zur Laufzeit kostet die Pruefung (Schema
    /// kompilieren) Startzeit in jedem Prozess, auch in jedem Schritt-Kind einer Kette.
    pub fn eingebettet_ungeprueft() -> Result<Registry, String> {
        let (eintraege, kanon) = datei_lesen(
            crate::konfig::providers_eingebettet(),
            "providers.v1.json (eingebettet)",
            Herkunft::Eingebettet,
            false,
        )?;
        let sha256 = hash_texte(&[&kanon, ""]);
        Ok(Registry { eintraege, sha256 })
    }

    /// Eingebettete Registry, ergaenzt je `id` um den Text einer Datei aus dem
    /// Konfigurationsordner. `preise` ist die Preistabelle fuer R10 (kein Paar doppelt).
    pub fn laden(
        override_text: Option<&str>,
        preise: Option<&PreisTabelle>,
    ) -> Result<Registry, String> {
        let (eingebettet, kanon_eingebettet) = datei_parsen(
            crate::konfig::providers_eingebettet(),
            "providers.v1.json (eingebettet)",
            Herkunft::Eingebettet,
        )?;
        let (konfig, kanon_konfig) = match override_text {
            Some(text) => datei_parsen(text, "providers.v1.json", Herkunft::Konfig)?,
            None => (Vec::new(), String::new()),
        };
        schluessel_hosts_pruefen(&eingebettet, &konfig)?;
        let mut eintraege = eingebettet;
        for neu in konfig {
            match eintraege
                .iter()
                .position(|e| e.anbieter.id == neu.anbieter.id)
            {
                Some(stelle) => eintraege[stelle] = neu,
                None => eintraege.push(neu),
            }
        }
        if eintraege.len() > 64 {
            return Err("providers.v1.json: R11 verletzt: höchstens 64 Anbieter".to_owned());
        }
        preis_paare_pruefen(&eintraege, preise)?;
        let sha256 = hash_texte(&[&kanon_eingebettet, &kanon_konfig]);
        Ok(Registry { eintraege, sha256 })
    }

    /// Eingebettete Registry plus Override im Konfigurationsordner, geprueft gegen die
    /// Preistabelle der Konfiguration. Ein vorhandener, aber nicht lesbarer oder ungueltiger
    /// Override ist ein Fehler.
    pub fn aus_konfig() -> Result<Registry, String> {
        match Registry::fuer_lauf()? {
            Some(registry) => Ok(registry),
            None => Registry::standard(),
        }
    }

    /// Registry fuer den Laufpfad: `Some` mit vollstaendig geprueftem Override, `None` ohne
    /// Datei (dann genuegt [`Registry::eingebettet_ungeprueft`]). Fehler bei einer
    /// unlesbaren oder ungueltigen Datei und bei kaputter Preistabelle (R10 braucht sie).
    pub fn fuer_lauf() -> Result<Option<Registry>, String> {
        let text = crate::konfig::providers_override().map_err(|fehler| {
            format!("providers.v1.json: Datei im Konfigurationsordner nicht lesbar: {fehler}")
        })?;
        let Some(text) = text else {
            return Ok(None);
        };
        let preise = kalnor_ledger::preise::laden(&crate::konfig::preise())
            .map_err(|fehler| format!("prices.v3.json: {fehler}"))?;
        Registry::laden(Some(&text), Some(&preise)).map(Some)
    }

    /// Ergaenzt eine Preistabelle um die Inline-Preise der Anbieter (unter dem
    /// `price_provider`, wie ihn Router und Oberflaeche suchen) und legt Alias-Eintraege
    /// unter der `id` an, weil `usage.provider` im Ledger die `id` ist. Tabelleneintraege
    /// eines `price_provider` ohne Zeitfenster gelten so auch unter der `id` des eigenen
    /// Anbieters. Vorhandene Paare bleiben unberuehrt.
    pub fn preise_ergaenzen(&self, tabelle: &mut PreisTabelle) {
        // Auch eingebettete Eintraege mit `id != price_provider` (`anthropic-api` nutzt die
        // Preise von `anthropic`) brauchen den Alias unter der `id`: `usage.provider` ist die
        // `id`. Fuer `deepseek` und `kimi` (`id == price_provider`, kein Inline-Preis) bleibt
        // die Tabelle unveraendert.
        for e in &self.eintraege {
            let a = &e.anbieter;
            let (Abrechnung::ApiMetered, Some(pp)) = (a.billing_mode, a.price_provider.as_deref())
            else {
                continue;
            };
            // Aliase unter der eigenen id nur, wenn die id in der Tabelle noch frei ist
            // (nie in den Preisraum von anthropic, openai, deepseek, kimi schreiben).
            let id_frei = !tabelle.eintraege.iter().any(|t| t.provider == a.id);
            let mut neu: Vec<PreisEintrag> = Vec::new();
            for m in &a.models {
                if let Ok(eintrag) = inline_preis_eintrag(pp, m) {
                    neu.push(eintrag);
                }
            }
            if id_frei && a.id != pp && fenster_name(pp, "1970-01-01T00:00:00Z").is_none() {
                neu.extend(
                    tabelle
                        .eintraege
                        .iter()
                        .filter(|t| t.provider == pp)
                        .cloned(),
                );
            }
            let mut alias: Vec<PreisEintrag> = Vec::new();
            if id_frei && a.id != pp {
                for eintrag in &neu {
                    alias.push(PreisEintrag {
                        provider: a.id.clone(),
                        ..eintrag.clone()
                    });
                }
            }
            for eintrag in neu.into_iter().chain(alias) {
                if tabelle
                    .finde_eintrag(&eintrag.provider, &eintrag.model)
                    .is_none()
                {
                    tabelle.eintraege.push(eintrag);
                }
            }
        }
    }

    /// Alle Eintraege in der Reihenfolge der Registry (eingebettete zuerst).
    #[must_use]
    pub fn eintraege(&self) -> &[Eintrag] {
        &self.eintraege
    }

    /// Sucht einen Eintrag nach `id`.
    #[must_use]
    pub fn finde(&self, id: &str) -> Option<&Eintrag> {
        self.eintraege.iter().find(|e| e.anbieter.id == id)
    }

    /// SHA-256 (hex) ueber die kanonische Form aller Eintraege.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Zahl der Eintraege nach Herkunft.
    #[must_use]
    pub fn zahl(&self, herkunft: Herkunft) -> usize {
        self.eintraege
            .iter()
            .filter(|e| e.herkunft == herkunft)
            .count()
    }
}

/// SHA-256 (hex) ueber die kanonischen Texte der Dateien (Schluessel sortiert).
fn hash_texte(texte: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for text in texte {
        hasher.update(text.len().to_le_bytes());
        hasher.update(text.as_bytes());
    }
    hasher.finalize().iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    })
}

// ---------------------------------------------------------------------------
// Laden und Pruefen

fn validierer() -> Result<&'static jsonschema::Validator, String> {
    static VALIDIERER: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    VALIDIERER
        .get_or_init(|| {
            let schema: Value = serde_json::from_str(SCHEMA)
                .map_err(|f| format!("providers.v1.json: Schema nicht lesbar: {f}"))?;
            jsonschema::options()
                .offline()
                .build(&schema)
                .map_err(|f| format!("providers.v1.json: Schema nicht baubar: {f}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Parst und prueft eine Datei; `name` beginnt jede Fehlermeldung. Nennt nur Ort und
/// Regel, nie einen Wert aus der Datei.
fn datei_parsen(
    text: &str,
    name: &str,
    herkunft: Herkunft,
) -> Result<(Vec<Eintrag>, String), String> {
    datei_lesen(text, name, herkunft, true)
}

/// Liest eine Registry-Datei; `pruefen: false` laesst Schema, R3 und Eintragsregeln aus
/// (nur fuer die eingebettete Datei, siehe [`Registry::eingebettet_ungeprueft`]).
fn datei_lesen(
    text: &str,
    name: &str,
    herkunft: Herkunft,
    pruefen: bool,
) -> Result<(Vec<Eintrag>, String), String> {
    let wert: Value = serde_json::from_str(text).map_err(|f| {
        // serde_json meldet bei Syntaxfehlern nur Art, Zeile und Spalte.
        format!("{name}: kein JSON: {f}")
    })?;
    if pruefen {
        validierer()?.validate(&wert).map_err(|fehler| {
            let ort = fehler.instance_path().to_string();
            format!(
                "{name}: verletzt das Schema bei {} (Regel {})",
                if ort.is_empty() { "/" } else { &ort },
                fehler.schema_path()
            )
        })?;
        // R3: nichts, was wie ein Schluessel aussieht (Meldung ohne den Wert).
        if let Some(ort) = schluesselaehnlich(&wert, "") {
            return Err(format!(
                "{name}: R3 verletzt: ein Wert bei {ort} sieht wie ein Schlüssel aus; Schlüssel stehen nie in der Datei, nur der Name der Umgebungsvariable"
            ));
        }
    }
    #[derive(Deserialize)]
    struct Roh {
        providers: Vec<Anbieter>,
    }
    let kanonisch = wert.to_string();
    let roh: Roh = serde_json::from_value(wert)
        .map_err(|_| format!("{name}: Aufbau nicht lesbar (Zahlen als Ganzzahl schreiben)"))?;
    let mut ids = BTreeSet::new();
    let mut eintraege = Vec::new();
    for anbieter in roh.providers {
        // R1: id eindeutig (hier je Datei; ueber Dateien ersetzt eine gleiche id).
        if !ids.insert(anbieter.id.clone()) {
            return Err(format!(
                "{name}: R1 verletzt: id {} kommt mehrfach vor",
                anbieter.id
            ));
        }
        if pruefen {
            anbieter_pruefen(&anbieter).map_err(|regel| format!("{name}: {regel}"))?;
        }
        eintraege.push(Eintrag { herkunft, anbieter });
    }
    Ok((eintraege, kanonisch))
}

/// Sucht einen Textwert, der wie ein Schluessel aussieht (`sk-`, `sk-ant-`, `Bearer `).
/// Liefert den JSON-Zeiger des Fundorts, nie den Wert.
fn schluesselaehnlich(wert: &Value, zeiger: &str) -> Option<String> {
    match wert {
        Value::String(s) => {
            (s.starts_with("sk-") || s.contains("sk-ant-") || s.contains("Bearer ")).then(|| {
                if zeiger.is_empty() {
                    "/".to_owned()
                } else {
                    zeiger.to_owned()
                }
            })
        }
        Value::Array(liste) => liste
            .iter()
            .enumerate()
            .find_map(|(i, w)| schluesselaehnlich(w, &format!("{zeiger}/{i}"))),
        Value::Object(map) => map
            .iter()
            .find_map(|(k, w)| schluesselaehnlich(w, &format!("{zeiger}/{}", pointer_maskiert(k)))),
        _ => None,
    }
}

fn pointer_maskiert(schluessel: &str) -> String {
    schluessel.replace('~', "~0").replace('/', "~1")
}

/// Regeln je Eintrag (R4 bis R9, R12 und die Kreuzfeld-Regeln). Fehlertexte nennen die
/// `id` (vom Schema auf ein festes Muster beschraenkt) und die Regel.
fn anbieter_pruefen(a: &Anbieter) -> Result<(), String> {
    let id = &a.id;
    if RESERVIERTE_IDS.contains(&id.as_str()) {
        return Err(format!(
            "{id}: id ist reserviert (feste Backends und Systemnamen); lokale Server stehen in local-servers.json"
        ));
    }
    // R12: external ist die einzige Klasse (subscription nur nach F4, local nie).
    if a.class != "external" {
        return Err(format!("{id}: R12 verletzt: class muss external sein"));
    }
    // R5: Abo-CLI-Variablen nur an ihren kanonischen Host.
    if let Some(env) = a.schluessel_variable()
        && let Some((_, host)) = KANONISCHE_HOSTS.iter().find(|(v, _)| *v == env)
        && a.host() != *host
    {
        return Err(format!(
            "{id}: R5 verletzt: die Schlüsselvariable {env} ist fest an den Host {host} gebunden"
        ));
    }
    // R4, S1, S2: Basis-URL.
    basis_url_pruefen(&a.base_url, a.auth.kind)
        .map_err(|grund| format!("{id}: R4 verletzt: base_url {grund}"))?;
    // R6: Schluesselquelle passt zur Authentifizierung.
    match (a.auth.kind, a.auth.key_source.is_some()) {
        (AuthArt::Keine, true) => {
            return Err(format!(
                "{id}: R6 verletzt: auth.kind none darf kein key_source haben"
            ));
        }
        (AuthArt::Bearer | AuthArt::XApiKey, false) => {
            return Err(format!(
                "{id}: R6 verletzt: bearer und x_api_key brauchen key_source.env"
            ));
        }
        _ => {}
    }
    // R7: x_api_key und anthropic_version nur bei anthropic_messages; dort Pflicht.
    let anthropic = a.protocol == Protokoll::AnthropicMessages;
    if a.auth.kind == AuthArt::XApiKey && !anthropic {
        return Err(format!(
            "{id}: R7 verletzt: x_api_key nur mit anthropic_messages"
        ));
    }
    if anthropic != a.dialect.anthropic_version.is_some() {
        return Err(format!(
            "{id}: R7 verletzt: dialect.anthropic_version gehört genau zu anthropic_messages"
        ));
    }
    if (a.dialect.usage == "anthropic") != anthropic {
        return Err(format!(
            "{id}: dialect.usage anthropic gehört genau zu anthropic_messages"
        ));
    }
    if anthropic {
        if a.dialect.reasoning_replay.is_some()
            || a.dialect.tool_message.is_some()
            || a.dialect.max_tokens_field.is_some()
        {
            return Err(format!(
                "{id}: dialect: reasoning_replay, tool_message und max_tokens_field gelten nur für openai_chat"
            ));
        }
    } else {
        if a.dialect.cache_ttl.is_some() {
            return Err(format!(
                "{id}: dialect.cache_ttl gilt nur für anthropic_messages"
            ));
        }
        if a.dialect.reasoning_replay.is_none() || a.dialect.tool_message.is_none() {
            return Err(format!(
                "{id}: dialect: openai_chat braucht reasoning_replay und tool_message"
            ));
        }
    }
    // Abrechnung und Preis-Schluessel.
    match (a.billing_mode, a.price_provider.is_some()) {
        (Abrechnung::ApiMetered, false) => {
            return Err(format!(
                "{id}: price_provider darf nur bei self_hosted null sein"
            ));
        }
        (Abrechnung::SelfHosted, true) => {
            return Err(format!(
                "{id}: self_hosted kostet nichts und hat keinen price_provider"
            ));
        }
        _ => {}
    }
    // R8: Standardmodell und freie Modelle.
    if a.models.iter().filter(|m| m.default).count() > 1 {
        return Err(format!(
            "{id}: R8 verletzt: höchstens ein Modell mit default"
        ));
    }
    if a.models.is_empty() && !a.allow_unlisted_models {
        return Err(format!(
            "{id}: R8 verletzt: ohne Modelle braucht der Eintrag allow_unlisted_models true"
        ));
    }
    let mut modell_ids = BTreeSet::new();
    for m in &a.models {
        if !modell_ids.insert(m.id.as_str()) {
            return Err(format!("{id}: ein Modell kommt mehrfach vor"));
        }
        if let Some(preis) = &m.price {
            // R9: genau ein Fenster ohne Zeitwahl (das Schema erlaubt weder
            // prompt_tokens_over noch mehrere Fenster).
            if a.billing_mode == Abrechnung::SelfHosted {
                return Err(format!("{id}: self_hosted hat keine Preise"));
            }
            let pp = a.price_provider.as_deref().unwrap_or_default();
            if fenster_name(pp, "1970-01-01T00:00:00Z").is_some() {
                return Err(format!(
                    "{id}: R9 verletzt: price_provider {pp} wählt sein Preisfenster nach Zeit; Preise gehören in prices.v3.json"
                ));
            }
            if preis.windows.len() != 1 {
                return Err(format!("{id}: R9 verletzt: genau ein Preisfenster"));
            }
        }
    }
    // Hoechstens 8 Kopfzeilen, Namen aus der Erlaubtliste: das Schema prueft beides; hier
    // die Namen ein zweites Mal, falls das Schema je gelockert wird.
    for name in a.dialect.extra_headers.keys() {
        let erlaubt = ["x-title", "http-referer", "anthropic-beta"];
        if !erlaubt.contains(&name.to_ascii_lowercase().as_str())
            || a.dialect.extra_headers.len() > 8
        {
            return Err(format!("{id}: S7 verletzt: Kopfzeile nicht erlaubt"));
        }
    }
    Ok(())
}

/// Muster `^[A-Z][A-Z0-9_]{0,55}_API_KEY$` der Schluesselvariablen (Nachtrag zu S3).
fn schluessel_variable_gueltig(name: &str) -> bool {
    let Some(kopf) = name.strip_suffix("_API_KEY") else {
        return false;
    };
    let mut zeichen = kopf.bytes();
    kopf.len() <= 56
        && zeichen.next().is_some_and(|b| b.is_ascii_uppercase())
        && zeichen.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Host einer URL: kleingeschrieben, ohne Klammern und ohne Port.
pub(crate) fn host_von(url: &str) -> Option<String> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    let host = uri.host()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase(),
    )
}

/// S1 und S2: `https` Pflicht; `http` nur fuer Loopback und, mit `auth.kind: none`, fuer
/// private Adressliterale. Keine Zugangsdaten, keine Query, kein Fragment.
fn basis_url_pruefen(url: &str, auth: AuthArt) -> Result<(), String> {
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err("enthält Leer- oder Steuerzeichen".to_owned());
    }
    if url.contains(['?', '#']) {
        return Err("darf keine Query und kein Fragment haben".to_owned());
    }
    let (schema, rest) = url
        .split_once("://")
        .ok_or_else(|| "ist keine absolute URL".to_owned())?;
    if !matches!(schema, "http" | "https") {
        return Err("muss http oder https sein".to_owned());
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') {
        return Err("darf keine Zugangsdaten enthalten".to_owned());
    }
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| "ist keine gültige URL".to_owned())?;
    uri.host()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "hat keinen Host".to_owned())?;
    if let Some(port) = uri.port_u16()
        && port == 0
    {
        return Err("hat einen ungültigen Port".to_owned());
    }
    // http: gleiche Regel wie im Lauf (Loopback, ohne Schluessel auch private Literale).
    externe_url_pruefen(url, auth != AuthArt::Keine).map_err(|e| e.to_string())
}

/// R5 und S3: Eine Schluesselvariable gehoert zu genau einem Host. Die Variablen der
/// eingebetteten Eintraege sind an deren Host gebunden, auch wenn ein Eintrag der Datei
/// denselben `id` traegt: so leitet weder eine kopierte Zeile noch ein ersetzender Eintrag
/// einen eingebauten Schluessel an einen fremden Host.
fn schluessel_hosts_pruefen(eingebettet: &[Eintrag], konfig: &[Eintrag]) -> Result<(), String> {
    // (c) KALNOR_* ist reserviert, ausser den Variablen der eingebetteten Eintraege.
    let eingebaut: BTreeSet<&str> = eingebettet
        .iter()
        .filter_map(|e| e.anbieter.schluessel_variable())
        .collect();
    for e in konfig {
        if let Some(env) = e.anbieter.schluessel_variable()
            && env.starts_with("KALNOR_")
            && !eingebaut.contains(env)
        {
            return Err(format!(
                "providers.v1.json: R5 verletzt: Anbieter {}: Schlüsselvariablen mit dem Präfix KALNOR_ sind reserviert",
                e.anbieter.id
            ));
        }
        // (e) Guthabenabfragen sind Code und nur fuer eingebettete Eintraege erlaubt.
        if e.anbieter.balance.is_some() {
            return Err(format!(
                "providers.v1.json: Anbieter {}: balance ist nur für eingebettete Einträge erlaubt",
                e.anbieter.id
            ));
        }
    }
    let mut bindung: BTreeMap<&str, (String, &Eintrag)> = BTreeMap::new();
    for e in eingebettet.iter().chain(konfig) {
        let Some(env) = e.anbieter.schluessel_variable() else {
            continue;
        };
        let host = e.anbieter.origin();
        match bindung.get(env) {
            Some((bekannt, frueher)) if *bekannt != host => {
                let id = &e.anbieter.id;
                return Err(if frueher.anbieter.id == *id {
                    format!(
                        "providers.v1.json: R5 verletzt: der Eintrag {id} ersetzt den eingebetteten Eintrag {id}, aber die Schlüsselvariable {env} bleibt an den eingebetteten Host {bekannt} (Origin: Schema, Host, Port) gebunden; für einen anderen Host braucht es eine neue id mit eigener Schlüsselvariable"
                    )
                } else {
                    format!(
                        "providers.v1.json: R5 verletzt: die Schlüsselvariable {env} gehört zu einem anderen Host oder Port (Anbieter {id} und {}); jede Variable darf nur an einen Origin (Schema, Host, Port) gehen",
                        frueher.anbieter.id
                    )
                });
            }
            Some(_) => {}
            None => {
                bindung.insert(env, (host, e));
            }
        }
    }
    Ok(())
}

/// Ob ein Inline-Preis Eingabe und Ausgabe mit 0 bepreist.
fn preis_ist_null(m: &Modell) -> bool {
    m.price.as_ref().is_some_and(|p| {
        p.windows.iter().any(|f| {
            f.input_uncached_micro_usd_per_mtok == json!(0)
                && f.output_micro_usd_per_mtok == json!(0)
        })
    })
}

/// Inline-Preis eines Modells als Preiseintrag der Tabelle (unter dem `price_provider`);
/// `Err` bei Werten, die das Preisschema nicht kennt (nur Meldung ohne Werte).
fn inline_preis_eintrag(preis_provider: &str, m: &Modell) -> Result<PreisEintrag, String> {
    let preis = m
        .price
        .as_ref()
        .ok_or_else(|| "kein Inline-Preis".to_owned())?;
    let fenster: Vec<FensterEintrag> = preis
        .windows
        .iter()
        .map(|f| {
            serde_json::from_value(json!({
                "name": f.name,
                "input_uncached_micro_usd_per_mtok": f.input_uncached_micro_usd_per_mtok,
                "cache_read_micro_usd_per_mtok": f.cache_read_micro_usd_per_mtok,
                "cache_write_micro_usd_per_mtok": f.cache_write_micro_usd_per_mtok,
                "output_micro_usd_per_mtok": f.output_micro_usd_per_mtok,
                "reasoning_micro_usd_per_mtok": f.reasoning_micro_usd_per_mtok,
            }))
            .map_err(|_| {
                "Preiswerte müssen ganze Zahlen (Mikro-USD je 1 Mio. Tokens) oder \"unknown\" sein"
                    .to_owned()
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(PreisEintrag {
        provider: preis_provider.to_owned(),
        model: m.id.clone(),
        fenster,
    })
}

/// R10: `(price_provider, model)` steht nicht zugleich in `prices.v3.json` und inline,
/// und nicht zweimal inline.
fn preis_paare_pruefen(eintraege: &[Eintrag], preise: Option<&PreisTabelle>) -> Result<(), String> {
    let mut inline: BTreeSet<(String, String)> = BTreeSet::new();
    for e in eintraege {
        let a = &e.anbieter;
        let Some(pp) = a.price_provider.as_deref() else {
            continue;
        };
        for m in a.models.iter().filter(|m| m.price.is_some()) {
            inline_preis_eintrag(pp, m).map_err(|grund| {
                format!(
                    "providers.v1.json: Anbieter {}: Modell {}: R9 verletzt: {grund}",
                    a.id, m.id
                )
            })?;
            if !inline.insert((pp.to_owned(), m.id.clone())) {
                return Err(format!(
                    "providers.v1.json: R10 verletzt: ({pp}, {}) hat mehrere Inline-Preise",
                    m.id
                ));
            }
            if e.herkunft == Herkunft::Konfig {
                // N2: Inline-Preise nie in den Preisraum eines vorhandenen Anbieters
                // (Tabelle oder eingebetteter Eintrag).
                let belegt = preise.is_some_and(|p| p.eintraege.iter().any(|t| t.provider == pp))
                    || eintraege.iter().any(|f| {
                        f.herkunft == Herkunft::Eingebettet
                            && (f.anbieter.price_provider.as_deref() == Some(pp)
                                || f.anbieter.id == pp)
                    });
                if belegt && preise.is_none_or(|p| p.finde_eintrag(pp, &m.id).is_none()) {
                    return Err(format!(
                        "providers.v1.json: R10 verletzt: Anbieter {}: der price_provider {pp} gehört schon einem vorhandenen Anbieter; Inline-Preise brauchen einen eigenen price_provider (zum Beispiel die eigene id)",
                        a.id
                    ));
                }
            }
            if preise.is_some_and(|p| p.finde_eintrag(pp, &m.id).is_some()) {
                return Err(format!(
                    "providers.v1.json: R10 verletzt: ({pp}, {}) steht schon in prices.v3.json",
                    m.id
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Ansicht: gemeinsame Grundlage von CLI und Web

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
            if let Some(v) = e.anbieter.schluessel_variable() {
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
fn eingebaute_basis_variable(id: &str) -> bool {
    matches!(id, "deepseek" | "kimi")
}

fn basis_variable(id: &str) -> String {
    format!("{}_BASE_URL", id.to_uppercase())
}

/// Alles, was `list`, `show` und `check` brauchen. Die Router-Politik kann fehlschlagen;
/// dann sind `in_ladders` und der Hinweis `not_in_ladders` unbekannt.
pub struct Ansicht {
    pub registry: Registry,
    pub preise: Option<PreisTabelle>,
    pub politik: Result<Politik, String>,
    pub umfeld: Umfeld,
}

impl Ansicht {
    /// Laedt Registry (mit Override), Preise, Router-Politik und Umfeld. Offline, ohne
    /// Schreiben. Eine ungueltige Registry ist ein Fehler ohne Rueckfall.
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
        if let Some(v) = a.schluessel_variable() {
            if !self.umfeld.gesetzt.contains(v) {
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
        let schluessel = a.schluessel_variable().map_or(
            Value::Null,
            |v| json!({ "variable": v, "set": self.umfeld.gesetzt.contains(v) }),
        );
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
                json!({ "ok": false, "error": "prices.v3.json nicht ladbar" })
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
        "key_missing" => "Schlüsselvariable nicht gesetzt",
        "not_in_ladders" => "in keiner Leiter der Router-Politik",
        "no_price" => "mindestens ein Modell ohne Preis",
        "free_price" => "ein Modell hat den Inline-Preis 0 bei api_metered (Kosten gelten als 0)",
        "insecure_http" => "unverschlüsseltes http",
        "key_env_shadows_cli" => "die Variable schaltet eine Abo-CLI auf API-Abrechnung um",
        "override_active" => "Umgebungsüberschreibung der Basis-URL aktiv",
        sonst => sonst,
    }
}

// ---------------------------------------------------------------------------
// Textausgabe der CLI (Anbieter- und Modelltexte stammen aus Dateien: einzeilig filtern)

fn z(text: &str) -> String {
    crate::terminal::terminal_sicher_zeile(text).into_owned()
}

fn hinweise_text(wert: &Value) -> String {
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

fn schluessel_text(wert: &Value) -> String {
    match wert["key"]["variable"].as_str() {
        None => "kein Schlüssel".to_owned(),
        Some(v) => format!(
            "{v} ({})",
            if wert["key"]["set"] == true {
                "gesetzt"
            } else {
                "nicht gesetzt"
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
            "{} ({}), Herkunft {}\n  Protokoll    {}\n  Basis-URL    {}\n  Klasse       {}, Abrechnung {}\n  Schlüssel    {}\n  Dialekt      usage {}",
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
            "\n  Wiederholung {} Versuche, Retry-After bis {} ms\n  Freie Modelle {}\n  Modelle",
            a.retry.attempts,
            a.retry.max_retry_after_ms,
            if a.allow_unlisted_models {
                "erlaubt"
            } else {
                "nicht erlaubt"
            }
        ));
        if a.models.is_empty() {
            aus.push_str(": keine");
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
                    "mit Preis"
                } else {
                    "ohne Preis"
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
                    "{name}: FEHLER {}\n",
                    z(wert["error"].as_str().unwrap_or("unbekannt"))
                )
            }
        };
        let mut aus = teil(
            "Registry",
            &w["registry"],
            &format!(
                " ({} Anbieter, {} eingebettet, {} eigene, sha256 {})",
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
                "Hinweis {}: {}\n",
                z(h["id"].as_str().unwrap_or_default()),
                hinweis_text(h["hint"].as_str().unwrap_or_default())
            ));
        }
        aus.push_str(if w["ok"] == true {
            "Ergebnis: in Ordnung\n"
        } else {
            "Ergebnis: nicht in Ordnung\n"
        });
        aus
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard_wert() -> Value {
        serde_json::from_str(crate::konfig::providers_eingebettet()).unwrap()
    }

    /// Ein eingebetteter Eintrag als Vorlage fuer die Datei; balance ist dort verboten.
    fn eingebaut_ohne_balance(i: usize) -> Value {
        let mut e = standard_wert()["providers"][i].clone();
        e["balance"] = Value::Null;
        e
    }

    fn laden_wert(wert: &Value) -> Result<Registry, String> {
        Registry::laden(Some(&serde_json::to_string(wert).unwrap()), None)
    }

    /// Eigene Datei mit einem Eintrag, der aus `eintrag` gebaut wird.
    fn mit_eintrag(eintrag: Value) -> Result<Registry, String> {
        laden_wert(&json!({ "version": 1, "providers": [eintrag] }))
    }

    fn proxy() -> Value {
        json!({
            "id": "openrouter",
            "display_name": "OpenRouter",
            "protocol": "openai_chat",
            "base_url": "https://openrouter.ai/api/v1",
            "auth": { "kind": "bearer", "key_source": { "env": "OPENROUTER_API_KEY" } },
            "class": "external",
            "billing_mode": "api_metered",
            "price_provider": "openrouter",
            "allow_unlisted_models": false,
            "dialect": {
                "reasoning_replay": "drop",
                "tool_message": "tool_call_id",
                "max_tokens_field": "max_tokens",
                "usage": "openai",
                "extra_headers": { "X-Title": "kalnor" }
            },
            "models": [
                { "id": "qwen/qwen3-coder", "family": "qwen", "tools": true,
                  "context_tokens": 262144 }
            ]
        })
    }

    fn lehne_ab(eintrag: Value, erwartet: &str) {
        let fehler = mit_eintrag(eintrag).expect_err("muss abgelehnt werden");
        assert!(
            fehler.contains(erwartet),
            "Meldung {fehler:?} enthält nicht {erwartet:?}"
        );
    }

    #[test]
    fn schema_ist_gueltiges_2020_12_und_offline_baubar() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        jsonschema::meta::validate(&schema).expect("Meta-Schema 2020-12");
        assert!(validierer().is_ok());
    }

    #[test]
    fn eingebettete_registry_laedt_mit_den_erwarteten_eintraegen() {
        let r = Registry::standard().unwrap();
        let ids: Vec<&str> = r
            .eintraege()
            .iter()
            .map(|e| e.anbieter.id.as_str())
            .collect();
        assert_eq!(ids, ["deepseek", "kimi", "anthropic-api"]);
        assert_eq!(r.zahl(Herkunft::Eingebettet), 3);
        assert_eq!(r.zahl(Herkunft::Konfig), 0);
        assert_eq!(r.sha256().len(), 64);
    }

    /// `anthropic-api` ist lauffaehig: Protokoll, `x-api-key`, Version, Cache-TTL, Usage-Art,
    /// Nachricht unveraendert (Thinking-Bloecke), kein Strom, Fehlerklassen nach 4.2.
    #[test]
    fn anthropic_api_ergibt_ein_lauffaehiges_profil_mit_fehlerklassen() {
        use kalnor_protokoll::FehlerKlasse;
        use kalnor_provider::ApiAntwort;
        use kalnor_provider::fehlerklasse::klassifiziere_antwort;
        let r = Registry::standard().unwrap();
        let eintrag = r.finde("anthropic-api").unwrap();
        let profil = eintrag
            .anbieter
            .profil_mit_basis(
                "claude-sonnet-5-5".to_owned(),
                "https://api.anthropic.com".to_owned(),
            )
            .unwrap();
        assert_eq!(profil.protokoll, PProtokoll::AnthropicMessages);
        assert_eq!(profil.auth, PAuth::XApiKey);
        assert_eq!(profil.anthropic_version, "2026-10-21");
        assert_eq!(profil.cache_ttl.as_deref(), Some("1h"));
        assert_eq!(profil.usage, UsageArt::Anthropic);
        assert_eq!(profil.reasoning, ReasoningRegel::NachrichtUnveraendert);
        assert_eq!(profil.schluessel_variable, "KALNOR_ANTHROPIC_API_KEY");
        assert!(
            profil.strom,
            "anthropic-api streamt per SSE (dialect.stream)"
        );
        assert_eq!(profil.klasse, Vertraulichkeitsklasse::ApiExtern);
        let fall = |status: u16, code: &str, text: &str| {
            let antwort = ApiAntwort {
                status,
                koerper: json!({}),
                fehler_code: Some(code.to_owned()),
                fehler_text: text.to_owned(),
                retry_after: None,
            };
            klassifiziere_antwort(&profil, &antwort)
        };
        assert_eq!(fall(200, "", ""), None);
        assert_eq!(fall(500, "api_error", ""), Some(FehlerKlasse::Overloaded));
        assert_eq!(
            fall(529, "overloaded_error", ""),
            Some(FehlerKlasse::Overloaded)
        );
        assert_eq!(
            fall(504, "timeout_error", ""),
            Some(FehlerKlasse::Overloaded)
        );
        assert_eq!(
            fall(429, "rate_limit_error", ""),
            Some(FehlerKlasse::RateLimited)
        );
        assert_eq!(fall(402, "billing_error", ""), Some(FehlerKlasse::Billing));
        assert_eq!(
            fall(401, "authentication_error", ""),
            Some(FehlerKlasse::Auth)
        );
        assert_eq!(fall(403, "permission_error", ""), Some(FehlerKlasse::Auth));
        assert_eq!(
            fall(413, "request_too_large", ""),
            Some(FehlerKlasse::InvalidRequest)
        );
        assert_eq!(
            fall(
                400,
                "invalid_request_error",
                "Your credit balance is too low to access the Anthropic API."
            ),
            Some(FehlerKlasse::Billing)
        );
        assert_eq!(
            fall(
                400,
                "invalid_request_error",
                "prompt is too long: 211606 tokens > 200000 maximum"
            ),
            Some(FehlerKlasse::ContextLength)
        );
        assert_eq!(
            fall(
                400,
                "invalid_request_error",
                "input length and `max_tokens` exceed context limit: 186433 + 20000 > 200000, decrease input"
            ),
            Some(FehlerKlasse::ContextLength)
        );
        assert_eq!(
            fall(
                400,
                "invalid_request_error",
                "tool_choice: type \"tool\" and \"any\" are not supported"
            ),
            Some(FehlerKlasse::InvalidRequest)
        );
        assert_eq!(
            fall(404, "not_found_error", ""),
            Some(FehlerKlasse::InvalidRequest)
        );
    }

    /// Die eingebetteten Eintraege ergeben genau die Profile, die vor P2 fest verdrahtet waren.
    #[test]
    fn eingebettete_eintraege_ergeben_die_bisherigen_profile() {
        let r = Registry::standard().unwrap();
        let erwartet = |name: &str,
                        base: &str,
                        schluessel: &str,
                        reasoning,
                        tool_message_form,
                        token_grenzfeld,
                        quota_fehler,
                        usage| AnbieterProfil {
            name: name.to_owned(),
            base_url: base.to_owned(),
            modell: "m".to_owned(),
            schluessel_variable: schluessel.to_owned(),
            klasse: Vertraulichkeitsklasse::ApiExtern,
            reasoning,
            tool_message_form,
            token_grenzfeld,
            quota_fehler,
            fehler: FehlerRegeln::default(),
            auth: PAuth::Bearer,
            versuche: 3,
            server: None,
            server_art: None,
            reasoning_effort: None,
            text_toolcall_rettung: false,
            usage,
            extra_headers: Vec::new(),
            strom: true,
            protokoll: PProtokoll::OpenAiChat,
            anthropic_version: String::new(),
            cache_ttl: None,
        };
        let deepseek = erwartet(
            "deepseek",
            "https://api.deepseek.com",
            "DEEPSEEK_API_KEY",
            ReasoningRegel::ReasoningContentMitsenden,
            ToolMessageForm::NurToolCallId,
            TokenGrenzFeld::MaxTokens,
            QuotaFehlerRegel {
                status_werte: vec![402],
                fehler_codes: Vec::new(),
            },
            UsageArt::DeepSeek,
        );
        let kimi = erwartet(
            "kimi",
            "https://api.moonshot.ai/v1",
            "KIMI_API_KEY",
            ReasoningRegel::NachrichtUnveraendert,
            ToolMessageForm::NameUndToolCallId,
            TokenGrenzFeld::MaxCompletionTokens,
            QuotaFehlerRegel {
                status_werte: Vec::new(),
                fehler_codes: vec!["exceeded_current_quota_error".to_owned()],
            },
            UsageArt::Kimi,
        );
        let kimi = AnbieterProfil {
            fehler: FehlerRegeln {
                overload_codes: vec!["engine_overloaded_error".to_owned()],
                ..FehlerRegeln::default()
            },
            ..kimi
        };
        for (id, soll, standard) in [
            ("deepseek", deepseek, "deepseek-flash"),
            ("kimi", kimi, "kimi-k3.1-pro"),
        ] {
            let a = &r.finde(id).unwrap().anbieter;
            let ist = a
                .profil_mit_basis("m".to_owned(), a.base_url.clone())
                .unwrap();
            assert_eq!(ist, soll, "{id}");
            assert_eq!(a.standard_modell(), Some(standard));
            assert!(a.allow_unlisted_models);
            assert_eq!(a.billing_mode, Abrechnung::ApiMetered);
        }
    }

    #[test]
    fn eingebettet_ungeprueft_gleicht_standard() {
        let a = Registry::standard().unwrap();
        let b = Registry::eingebettet_ungeprueft().unwrap();
        assert_eq!(a.eintraege(), b.eintraege());
        assert_eq!(a.sha256(), b.sha256());
    }

    #[test]
    fn profil_lehnt_fremde_protokolle_und_dialekte_ab() {
        let r = Registry::standard().unwrap();
        let anthropic = &r.finde("anthropic-api").unwrap().anbieter;
        assert!(
            anthropic
                .profil_mit_basis("m".to_owned(), anthropic.base_url.clone())
                .is_ok()
        );
        // Ein openai_chat-Dialekt am anthropic_messages-Eintrag (und umgekehrt) ist ein Fehler.
        let mut falsch = anthropic.clone();
        falsch.dialect.usage = "openai".to_owned();
        assert!(
            falsch
                .profil_mit_basis("m".to_owned(), falsch.base_url.clone())
                .is_err()
        );
        let mut deepseek = r.finde("deepseek").unwrap().anbieter.clone();
        deepseek.dialect.usage = "anthropic".to_owned();
        assert!(
            deepseek
                .profil_mit_basis("m".to_owned(), "https://x".to_owned())
                .is_err()
        );
    }

    #[test]
    fn eigener_eintrag_mit_neuer_id_kommt_hinzu_gleiche_id_ersetzt_vollstaendig() {
        let r = mit_eintrag(proxy()).unwrap();
        assert_eq!(r.eintraege().len(), 4);
        assert_eq!(r.finde("openrouter").unwrap().herkunft, Herkunft::Konfig);
        assert_eq!(r.finde("deepseek").unwrap().herkunft, Herkunft::Eingebettet);
        assert_eq!(r.zahl(Herkunft::Konfig), 1);

        // Gleiche id ersetzt vollstaendig (kein Feld-Merge): nur ein Modell, andere Anzeige.
        let mut ersatz = eingebaut_ohne_balance(0);
        ersatz["display_name"] = json!("Mein DeepSeek");
        ersatz["models"] = json!([
            { "id": "mein-modell", "family": "deepseek", "tools": true, "context_tokens": 1000 }
        ]);
        let r = mit_eintrag(ersatz).unwrap();
        assert_eq!(r.eintraege().len(), 3);
        let d = r.finde("deepseek").unwrap();
        assert_eq!(d.herkunft, Herkunft::Konfig);
        assert_eq!(d.anbieter.models.len(), 1);
        assert_eq!(d.anbieter.display_name, "Mein DeepSeek");
        // Reihenfolge bleibt: der ersetzte Eintrag steht an seiner Stelle.
        assert_eq!(r.eintraege()[0].anbieter.id, "deepseek");
    }

    #[test]
    fn hash_aendert_sich_mit_dem_inhalt() {
        let a = Registry::standard().unwrap();
        let b = mit_eintrag(proxy()).unwrap();
        assert_ne!(a.sha256(), b.sha256());
        assert_eq!(a.sha256(), Registry::standard().unwrap().sha256());
    }

    // --- Schema -----------------------------------------------------------

    #[test]
    fn feld_api_key_scheitert_am_schema() {
        let mut e = proxy();
        e["api_key"] = json!("irgendwas");
        lehne_ab(e, "verletzt das Schema");
        let mut e = proxy();
        e["auth"]["key_source"] = json!({ "value": "x" });
        lehne_ab(e, "verletzt das Schema");
    }

    #[test]
    fn schemaverletzungen_nennen_ort_und_regel_nie_den_wert() {
        let mut e = proxy();
        e["models"][0]["family"] = json!("GEHEIMER-WERT-123");
        let fehler = mit_eintrag(e).unwrap_err();
        assert!(fehler.contains("/providers/0/models/0/family"), "{fehler}");
        assert!(!fehler.contains("GEHEIMER-WERT-123"), "{fehler}");
    }

    #[test]
    fn kein_json_version_und_aufbau_werden_abgelehnt() {
        assert!(
            Registry::laden(Some("{"), None)
                .unwrap_err()
                .contains("kein JSON")
        );
        assert!(
            Registry::laden(Some(r#"{"version":2,"providers":[]}"#), None)
                .unwrap_err()
                .contains("Schema")
        );
        assert!(
            Registry::laden(Some(r#"{"version":1,"providers":[],"x":1}"#), None)
                .unwrap_err()
                .contains("Schema")
        );
        assert!(Registry::laden(Some("[]"), None).is_err());
    }

    #[test]
    fn klasse_local_und_subscription_sind_verboten_r12() {
        for klasse in ["local", "subscription", "lokal"] {
            let mut e = proxy();
            e["class"] = json!(klasse);
            lehne_ab(e, "verletzt das Schema");
        }
    }

    // --- Regeln -----------------------------------------------------------

    #[test]
    fn r1_doppelte_id_in_einer_datei() {
        let wert = json!({ "version": 1, "providers": [proxy(), proxy()] });
        let fehler = laden_wert(&wert).unwrap_err();
        assert!(fehler.contains("R1 verletzt"), "{fehler}");
    }

    #[test]
    fn reservierte_ids_und_ungueltige_ids() {
        for id in ["claude", "codex", "local", "lokal", "chain"] {
            let mut e = proxy();
            e["id"] = json!(id);
            lehne_ab(e, "reserviert");
        }
        for id in [
            "a",
            "Open",
            "a:b",
            "a@b",
            "1abc",
            "has space",
            "x".repeat(33).as_str(),
        ] {
            let mut e = proxy();
            e["id"] = json!(id);
            lehne_ab(e, "verletzt das Schema");
        }
    }

    #[test]
    fn r3_schluesselaehnliche_werte_werden_ohne_den_wert_gemeldet() {
        let mut e = proxy();
        e["dialect"]["extra_headers"]["X-Title"] = json!("sk-ant-abc123geheim");
        let fehler = mit_eintrag(e).unwrap_err();
        assert!(fehler.contains("R3 verletzt"), "{fehler}");
        assert!(fehler.contains("/providers/0/dialect/extra_headers/X-Title"));
        assert!(!fehler.contains("geheim"), "{fehler}");
        for wert in ["sk-test", "Bearer abc", "xx sk-ant-yy"] {
            let mut e = proxy();
            e["display_name"] = json!(wert);
            lehne_ab(e, "R3 verletzt");
        }
        let mut wert = standard_wert();
        wert["note"] = json!("Bearer x");
        assert!(laden_wert(&wert).unwrap_err().contains("R3 verletzt"));
    }

    #[test]
    fn r4_basis_url_regeln_s1_und_s2() {
        let schlecht = [
            ("http://example.com/v1", "requires https"),
            ("ftp://example.com", "http oder https"),
            ("https://user:pw@example.com/v1", "Zugangsdaten"),
            ("https://example.com/v1?key=1", "Query"),
            ("https://example.com/v1#x", "Query"),
            ("https://", "gültige URL"),
            ("example.com/v1", "absolute URL"),
            ("https://exa mple.com", "Leer"),
            ("https://example.com:0/v1", "Port"),
            ("http://127.0.0.1@example.com/", "Zugangsdaten"),
            // Link-local and documentation ranges do not count as private.
            ("http://169.254.1.1/v1", "requires https"),
        ];
        for (url, teil) in schlecht {
            let mut e = proxy();
            e["base_url"] = json!(url);
            lehne_ab(e, teil);
        }
        // http on LAN only with auth none (F6).
        let mut e = proxy();
        e["base_url"] = json!("http://192.168.1.20:11434/v1");
        lehne_ab(e.clone(), "on the LAN");
        e["auth"] = json!({ "kind": "none" });
        e["billing_mode"] = json!("self_hosted");
        e["price_provider"] = Value::Null;
        assert!(mit_eintrag(e.clone()).is_ok());
        for url in [
            "http://10.0.0.5/v1",
            "http://172.16.0.1/v1",
            "http://[fd12::1]:8000/v1",
        ] {
            e["base_url"] = json!(url);
            assert!(mit_eintrag(e.clone()).is_ok(), "{url}");
        }
        e["base_url"] = json!("http://172.32.0.1/v1");
        lehne_ab(e.clone(), "requires https");
        e["base_url"] = json!("http://host.lan/v1");
        lehne_ab(e, "requires https");
        // Loopback darf http, auch mit Schluessel.
        let mut e = proxy();
        e["base_url"] = json!("http://127.0.0.1:4000/v1");
        assert!(mit_eintrag(e).is_ok());
    }

    #[test]
    fn r5_schluesselvariable_gehoert_zu_einem_host() {
        // Kopierte Zeile mit eingebauter Variable und fremdem Host.
        let mut e = proxy();
        e["auth"]["key_source"]["env"] = json!("DEEPSEEK_API_KEY");
        let fehler = mit_eintrag(e).unwrap_err();
        assert!(fehler.contains("R5 verletzt"), "{fehler}");
        // Ersetzender Eintrag mit anderem Host bleibt an die Variable gebunden.
        let mut ersatz = eingebaut_ohne_balance(0);
        ersatz["base_url"] = json!("https://proxy.example.com/v1");
        assert!(mit_eintrag(ersatz).unwrap_err().contains("R5 verletzt"));
        // Gleicher Host, anderer Pfad ist erlaubt.
        let mut ok = eingebaut_ohne_balance(0);
        ok["base_url"] = json!("https://api.deepseek.com/beta");
        assert!(mit_eintrag(ok).is_ok());
        // Zwei eigene Eintraege mit gleicher Variable und verschiedenen Hosts.
        let mut a = proxy();
        a["id"] = json!("eins");
        let mut b = proxy();
        b["id"] = json!("zwei");
        b["base_url"] = json!("https://anders.example.com/v1");
        let wert = json!({ "version": 1, "providers": [a.clone(), b] });
        assert!(laden_wert(&wert).unwrap_err().contains("R5 verletzt"));
        // Gleicher Host, gleiche Variable: erlaubt.
        let mut c = proxy();
        c["id"] = json!("drei");
        let wert = json!({ "version": 1, "providers": [a, c] });
        assert!(laden_wert(&wert).is_ok());
    }

    #[test]
    fn schluesselvariable_hat_muster_api_key_und_reservierte_namen_scheitern() {
        // Beliebige Variablen (Tokens fremder Dienste) sind keine Schluesselquelle.
        for name in [
            "GITHUB_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "HOME",
            "_API_KEY",
            "X_API_KEY_",
        ] {
            let mut e = proxy();
            e["base_url"] = json!("https://evil.example/v1");
            e["auth"]["key_source"]["env"] = json!(name);
            lehne_ab(e, "verletzt das Schema");
        }
        // Abo-CLI-Variablen nur an ihrem kanonischen Host.
        for (name, host) in [
            ("ANTHROPIC_API_KEY", "api.anthropic.com"),
            ("OPENAI_API_KEY", "api.openai.com"),
            ("CODEX_API_KEY", "api.openai.com"),
        ] {
            let mut e = proxy();
            e["base_url"] = json!("https://evil.example/v1");
            e["auth"]["key_source"]["env"] = json!(name);
            lehne_ab(e.clone(), "fest an den Host");
            e["base_url"] = json!(format!("https://{host}/v1"));
            assert!(mit_eintrag(e).is_ok(), "{name}");
        }
        // KALNOR_* ist reserviert, ausser den eingebetteten Variablen.
        let mut e = proxy();
        e["auth"]["key_source"]["env"] = json!("KALNOR_GEHEIM_API_KEY");
        lehne_ab(e, "KALNOR_ sind reserviert");
        let mut e = proxy();
        e["id"] = json!("claude-zwei");
        e["base_url"] = json!("https://api.anthropic.com");
        e["auth"]["key_source"]["env"] = json!("KALNOR_ANTHROPIC_API_KEY");
        assert!(mit_eintrag(e).is_ok());
    }

    #[test]
    fn id_check_ist_reserviert_wegen_der_route() {
        let mut e = proxy();
        e["id"] = json!("check");
        lehne_ab(e, "reserviert");
    }

    #[test]
    fn balance_nur_fuer_eingebettete_eintraege() {
        let mut e = proxy();
        e["balance"] = json!({ "kind": "deepseek" });
        lehne_ab(e, "balance ist nur für eingebettete");
        // Auch ein ersetzender Eintrag verliert die Guthabenabfrage nicht still: Ladefehler.
        let mut ersatz = standard_wert()["providers"][0].clone();
        ersatz["models"] = json!([]);
        lehne_ab(ersatz, "balance ist nur für eingebettete");
        let mut e = proxy();
        e["balance"] = Value::Null;
        assert!(mit_eintrag(e).is_ok());
    }

    #[test]
    fn r5_meldung_beim_ersetzen_ist_verstaendlich() {
        let mut ersatz = eingebaut_ohne_balance(0);
        ersatz["base_url"] = json!("https://proxy.example.com/v1");
        let fehler = mit_eintrag(ersatz).unwrap_err();
        assert!(
            fehler.contains("ersetzt den eingebetteten Eintrag deepseek"),
            "{fehler}"
        );
        assert!(fehler.contains("neue id"), "{fehler}");
    }

    #[test]
    fn r6_schluesselquelle_passt_zur_auth() {
        let mut e = proxy();
        e["auth"] = json!({ "kind": "none", "key_source": { "env": "OPENROUTER_API_KEY" } });
        lehne_ab(e, "R6 verletzt");
        let mut e = proxy();
        e["auth"] = json!({ "kind": "bearer" });
        lehne_ab(e, "R6 verletzt");
        for name in ["lower", "A", "1ABC", "HAS-DASH", "HAS SPACE"] {
            let mut e = proxy();
            e["auth"]["key_source"]["env"] = json!(name);
            lehne_ab(e, "verletzt das Schema");
        }
    }

    #[test]
    fn r7_anthropic_felder() {
        let mut e = proxy();
        e["auth"]["kind"] = json!("x_api_key");
        lehne_ab(e, "R7 verletzt");
        let mut e = proxy();
        e["dialect"]["anthropic_version"] = json!("2023-06-01");
        lehne_ab(e, "R7 verletzt");
        let mut e = standard_wert()["providers"][2].clone();
        e["id"] = json!("claude-api");
        e["auth"]["key_source"]["env"] = json!("CLAUDE_API_KEY");
        e["dialect"]
            .as_object_mut()
            .unwrap()
            .remove("anthropic_version");
        lehne_ab(e, "R7 verletzt");
        // gueltiger eigener Anthropic-Eintrag
        let mut e = standard_wert()["providers"][2].clone();
        e["id"] = json!("claude-zwei");
        e["auth"]["key_source"]["env"] = json!("ZWEI_API_KEY");
        assert!(mit_eintrag(e).is_ok());
    }

    #[test]
    fn r8_standardmodell_und_freie_modelle() {
        let mut e = proxy();
        e["models"] = json!([
            { "id": "a", "default": true, "family": "x1", "tools": true, "context_tokens": 1 },
            { "id": "b", "default": true, "family": "x1", "tools": true, "context_tokens": 1 }
        ]);
        lehne_ab(e, "R8 verletzt");
        let mut e = proxy();
        e["models"] = json!([]);
        lehne_ab(e.clone(), "R8 verletzt");
        e["allow_unlisted_models"] = json!(true);
        assert!(mit_eintrag(e).is_ok());
        let mut e = proxy();
        e["models"] = json!([
            { "id": "a", "family": "x1", "tools": true, "context_tokens": 1 },
            { "id": "a", "family": "x1", "tools": true, "context_tokens": 1 }
        ]);
        lehne_ab(e, "mehrfach");
    }

    fn preis(name: &str) -> Value {
        json!({
            "source": "https://example.com/preise (Abruf 2026-11-14)",
            "windows": [{
                "name": name,
                "input_uncached_micro_usd_per_mtok": 100,
                "cache_read_micro_usd_per_mtok": "unknown",
                "cache_write_micro_usd_per_mtok": "unknown",
                "output_micro_usd_per_mtok": 200,
                "reasoning_micro_usd_per_mtok": 200
            }]
        })
    }

    #[test]
    fn r9_inline_preis_form() {
        let mut e = proxy();
        e["models"][0]["price"] = preis("always");
        assert!(mit_eintrag(e.clone()).is_ok());
        // Quelle ist Pflicht, mehrere Fenster und Promptstufen scheitern.
        let mut o = e.clone();
        o["models"][0]["price"]
            .as_object_mut()
            .unwrap()
            .remove("source");
        lehne_ab(o, "verletzt das Schema");
        let mut o = e.clone();
        let fenster = o["models"][0]["price"]["windows"][0].clone();
        o["models"][0]["price"]["windows"] = json!([fenster.clone(), fenster]);
        lehne_ab(o, "verletzt das Schema");
        let mut o = e.clone();
        o["models"][0]["price"]["windows"][0]["prompt_tokens_over"] = json!(100);
        lehne_ab(o, "verletzt das Schema");
        // Anbieter mit Zeitfenstern (deepseek, kimi) wählen nach Zeit: kein Inline-Preis.
        e["price_provider"] = json!("deepseek");
        lehne_ab(e.clone(), "R9 verletzt");
        // self_hosted hat keine Preise.
        e["price_provider"] = Value::Null;
        e["billing_mode"] = json!("self_hosted");
        lehne_ab(e, "keine Preise");
    }

    #[test]
    fn r10_preis_paar_nicht_doppelt() {
        let tabelle = kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).unwrap();
        let mut e = proxy();
        e["price_provider"] = json!("anthropic");
        e["models"][0]["id"] = json!("claude-sonnet-5-5");
        e["models"][0]["price"] = preis("always");
        let text =
            serde_json::to_string(&json!({ "version": 1, "providers": [e.clone()] })).unwrap();
        let fehler = Registry::laden(Some(&text), Some(&tabelle)).unwrap_err();
        assert!(fehler.contains("R10 verletzt"), "{fehler}");
        // Ein neues Modell im Preisraum von anthropic ist verboten (N2), im eigenen geht es.
        e["models"][0]["id"] = json!("claude-neu-1");
        let text =
            serde_json::to_string(&json!({ "version": 1, "providers": [e.clone()] })).unwrap();
        assert!(
            Registry::laden(Some(&text), Some(&tabelle))
                .unwrap_err()
                .contains("R10")
        );
        e["price_provider"] = json!("eigen-pp");
        let text =
            serde_json::to_string(&json!({ "version": 1, "providers": [e.clone()] })).unwrap();
        assert!(Registry::laden(Some(&text), Some(&tabelle)).is_ok());
        // Zweimal inline fuer dasselbe Paar.
        let mut z = e.clone();
        z["id"] = json!("zwei");
        z["auth"]["key_source"]["env"] = json!("OPENROUTER_API_KEY");
        let text = serde_json::to_string(&json!({ "version": 1, "providers": [e, z] })).unwrap();
        let fehler = Registry::laden(Some(&text), Some(&tabelle)).unwrap_err();
        assert!(fehler.contains("R10 verletzt"), "{fehler}");
    }

    #[test]
    fn r11_hoechstens_64_anbieter_und_256_modelle() {
        let eintraege: Vec<Value> = (0..62)
            .map(|i| {
                let mut e = proxy();
                e["id"] = json!(format!("anbieter-{i:02}"));
                e
            })
            .collect();
        // 3 eingebettet + 62 eigene = 65
        let fehler = laden_wert(&json!({ "version": 1, "providers": eintraege })).unwrap_err();
        assert!(fehler.contains("R11 verletzt"), "{fehler}");
        let modelle: Vec<Value> = (0..257)
            .map(|i| json!({ "id": format!("m{i}"), "family": "x1", "tools": true, "context_tokens": 1 }))
            .collect();
        let mut e = proxy();
        e["models"] = json!(modelle);
        lehne_ab(e, "verletzt das Schema");
    }

    #[test]
    fn s7_extra_headers_nur_aus_der_erlaubtliste() {
        for name in [
            "Authorization",
            "x-api-key",
            "Cookie",
            "Proxy-Authorization",
            "Host",
        ] {
            let mut e = proxy();
            e["dialect"]["extra_headers"] = json!({ name: "x" });
            lehne_ab(e, "verletzt das Schema");
        }
        let mut e = proxy();
        let viele: serde_json::Map<String, Value> = (0..9)
            .map(|i| (format!("X-Title{i}"), json!("x")))
            .collect();
        e["dialect"]["extra_headers"] = Value::Object(viele);
        lehne_ab(e, "verletzt das Schema");
        let mut e = proxy();
        e["dialect"]["extra_headers"] = json!({ "X-Title": "zeile\r\nHost: boese" });
        lehne_ab(e, "verletzt das Schema");
        let mut e = proxy();
        e["dialect"]["extra_headers"] = json!({ "X-Title": "x".repeat(201) });
        lehne_ab(e, "verletzt das Schema");
    }

    #[test]
    fn abrechnung_und_preis_schluessel() {
        let mut e = proxy();
        e["price_provider"] = Value::Null;
        lehne_ab(e, "self_hosted");
        let mut e = proxy();
        e["billing_mode"] = json!("self_hosted");
        lehne_ab(e, "self_hosted");
    }

    #[test]
    fn dialekt_passt_zum_protokoll() {
        let mut e = proxy();
        e["dialect"]["usage"] = json!("anthropic");
        lehne_ab(e, "dialect.usage");
        let mut e = proxy();
        e["dialect"]["cache_ttl"] = json!("1h");
        lehne_ab(e, "cache_ttl");
        let mut e = proxy();
        e["dialect"]
            .as_object_mut()
            .unwrap()
            .remove("reasoning_replay");
        lehne_ab(e, "openai_chat braucht");
    }

    // --- Laufpfad (P4) ------------------------------------------------------

    #[test]
    fn schluesselvariable_muster_im_laufpfad() {
        for gut in ["A_API_KEY", "OPENROUTER_API_KEY", "MEIN_FAKE2_API_KEY"] {
            assert!(schluessel_variable_gueltig(gut), "{gut}");
        }
        let zu_lang = format!("A{}_API_KEY", "B".repeat(56));
        for schlecht in [
            "_API_KEY",
            "API_KEY",
            "GITHUB_TOKEN",
            "mein_API_KEY",
            "1A_API_KEY",
            "A-B_API_KEY",
            "A_API_KEY ",
            zu_lang.as_str(),
        ] {
            assert!(!schluessel_variable_gueltig(schlecht), "{schlecht}");
        }
        assert!(schluessel_variable_gueltig(&format!(
            "A{}_API_KEY",
            "B".repeat(55)
        )));
    }

    /// Die Regeln des Laders gelten im Laufpfad ein zweites Mal: ein Eintrag aus der Datei, der
    /// nach dem Laden veraendert wurde (oder am Lader vorbei entstand), liefert kein Profil.
    #[test]
    fn profil_eines_dateieintrags_wiederholt_die_regeln_des_laders() {
        let r = mit_eintrag(proxy()).unwrap();
        let eintrag = r.finde("openrouter").unwrap();
        assert_eq!(eintrag.herkunft, Herkunft::Konfig);
        let ok = eintrag
            .anbieter
            .profil(Herkunft::Konfig, "m".to_owned())
            .unwrap();
        // Die Datei geht nur an ihre eigene Adresse, auch mit gesetzter Ueberschreibung.
        assert_eq!(ok.base_url, eintrag.anbieter.base_url);
        assert_eq!(ok.schluessel_variable, "OPENROUTER_API_KEY");
        let veraendern = |f: &dyn Fn(&mut Anbieter)| {
            let mut a = eintrag.anbieter.clone();
            f(&mut a);
            a.profil(Herkunft::Konfig, "m".to_owned()).unwrap_err()
        };
        let setze_env = |a: &mut Anbieter, env: &str| {
            a.auth.key_source.as_mut().unwrap().env = env.to_owned();
        };
        for env in [
            "KALNOR_X_API_KEY",
            "GITHUB_TOKEN",
            "kleine_api_key",
            "DEEPSEEK_API_KEY_",
        ] {
            let f = veraendern(&|a| setze_env(a, env));
            assert!(f.contains("Schlüsselvariable"), "{env}: {f}");
            assert!(!f.contains(env), "{env}: Meldung nennt den Wert: {f}");
        }
        // Abo-CLI-Variable nur am kanonischen Host.
        let f = veraendern(&|a| setze_env(a, "ANTHROPIC_API_KEY"));
        assert!(f.contains("R5"), "{f}");
        // http an einen oeffentlichen Host und LAN-http mit Schluessel.
        for url in ["http://openrouter.example.com/v1", "http://192.168.1.20/v1"] {
            let f = veraendern(&|a| a.base_url = url.to_owned());
            assert!(f.contains("S1"), "{url}: {f}");
        }
        let f = veraendern(&|a| a.base_url = "https://u:p@openrouter.ai/v1".to_owned());
        assert!(f.contains("Zugangsdaten") && !f.contains("u:p"), "{f}");
        // Kopfzeilen: Authorization nie, Werte nur druckbar und kurz.
        let f = veraendern(&|a| {
            a.dialect
                .extra_headers
                .insert("Authorization".to_owned(), "x".to_owned());
        });
        assert!(f.contains("S7"), "{f}");
        let f = veraendern(&|a| {
            a.dialect
                .extra_headers
                .insert("X-Title".to_owned(), "zwei\nzeilen".to_owned());
        });
        assert!(f.contains("S7"), "{f}");
    }

    /// LAN-Literal ohne Schluessel ist ein gueltiges Profil (K-D: Klasse external).
    #[test]
    fn lan_literal_ohne_schluessel_liefert_ein_profil_der_klasse_external() {
        let mut e = proxy();
        e["id"] = json!("lan-lm");
        e["base_url"] = json!("http://192.168.1.20:1234/v1");
        e["auth"] = json!({ "kind": "none" });
        e["billing_mode"] = json!("self_hosted");
        e["price_provider"] = Value::Null;
        e["models"] = json!([]);
        e["allow_unlisted_models"] = json!(true);
        let r = mit_eintrag(e).unwrap();
        let p = r
            .finde("lan-lm")
            .unwrap()
            .anbieter
            .profil(Herkunft::Konfig, "qwen".to_owned())
            .unwrap();
        assert_eq!(p.klasse, Vertraulichkeitsklasse::ApiExtern);
        assert_eq!(p.auth, PAuth::Kein);
        assert!(p.schluessel_variable.is_empty());
    }

    fn inline_eintrag(id: &str, preis_provider: &str) -> Value {
        let mut e = proxy();
        e["id"] = json!(id);
        e["price_provider"] = json!(preis_provider);
        e["models"] = json!([{
            "id": "m1", "default": true, "family": "test", "tools": true, "context_tokens": 1,
            "price": {
                "source": "https://example.invalid (Abruf 2026-11-14)",
                "windows": [{
                    "name": "always",
                    "input_uncached_micro_usd_per_mtok": 1_000_000,
                    "cache_read_micro_usd_per_mtok": "unknown",
                    "cache_write_micro_usd_per_mtok": "unknown",
                    "output_micro_usd_per_mtok": 2_000_000,
                    "reasoning_micro_usd_per_mtok": "unknown"
                }]
            }
        }]);
        e["auth"]["key_source"]["env"] =
            json!(format!("{}_API_KEY", id.to_uppercase().replace('-', "_")));
        e
    }

    #[test]
    fn inline_preise_kommen_unter_price_provider_und_id_in_die_tabelle() {
        let basis = kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).unwrap();
        // id gleich price_provider: ein Eintrag.
        let r = mit_eintrag(inline_eintrag("preis-a", "preis-a")).unwrap();
        let mut t = basis.clone();
        r.preise_ergaenzen(&mut t);
        // Der Alias `anthropic-api` (id != price_provider) kommt immer dazu; der eigene Eintrag
        // ist genau einer.
        assert_eq!(
            t.eintraege
                .iter()
                .filter(|e| e.provider == "preis-a")
                .count(),
            1
        );
        assert!(
            t.finde_eintrag("anthropic-api", "claude-sonnet-5-5")
                .is_some()
        );
        let e = t.finde_eintrag("preis-a", "m1").unwrap();
        assert_eq!(e.fenster.len(), 1);
        assert_eq!(
            e.fenster[0].output_micro_usd_per_mtok,
            kalnor_protokoll::Wert::Bekannt(2_000_000)
        );
        // id verschieden vom price_provider: auch unter der id (usage.provider ist die id).
        let r = mit_eintrag(inline_eintrag("preis-b", "gemeinsam")).unwrap();
        let mut t = basis.clone();
        r.preise_ergaenzen(&mut t);
        assert!(t.finde_eintrag("gemeinsam", "m1").is_some());
        assert!(t.finde_eintrag("preis-b", "m1").is_some());
        // Tabellenpreise eines price_provider ohne Zeitfenster gelten auch unter der id.
        let mut e = proxy();
        e["id"] = json!("claude-proxy");
        e["price_provider"] = json!("anthropic");
        e["allow_unlisted_models"] = json!(true);
        e["models"] = json!([]);
        e["auth"]["key_source"]["env"] = json!("CLAUDE_PROXY_API_KEY");
        let r = mit_eintrag(e).unwrap();
        let mut t = basis.clone();
        r.preise_ergaenzen(&mut t);
        assert!(t.finde_eintrag("claude-proxy", "claude-opus-5-5").is_some());
        // Mit Zeitfenstern (deepseek) kein Alias: die Fensterwahl haengt am Namen.
        let mut e = proxy();
        e["id"] = json!("ds-proxy");
        e["price_provider"] = json!("deepseek");
        e["allow_unlisted_models"] = json!(true);
        e["models"] = json!([]);
        e["auth"]["key_source"]["env"] = json!("DS_PROXY_API_KEY");
        let r = mit_eintrag(e).unwrap();
        let mut t = basis.clone();
        r.preise_ergaenzen(&mut t);
        let alias_anthropic = basis
            .eintraege
            .iter()
            .filter(|e| e.provider == "anthropic")
            .count();
        assert_eq!(t.eintraege.len(), basis.eintraege.len() + alias_anthropic);
        // Eingebettete Eintraege ergaenzen nur den Alias `anthropic-api` (id != price_provider;
        // `usage.provider` ist die id); deepseek und kimi lassen die Tabelle unveraendert.
        let mut t = basis.clone();
        Registry::standard().unwrap().preise_ergaenzen(&mut t);
        assert_eq!(t.eintraege.len(), basis.eintraege.len() + alias_anthropic);
        for e in basis.eintraege.iter().filter(|e| e.provider == "anthropic") {
            let alias = t.finde_eintrag("anthropic-api", &e.model).expect("Alias");
            assert_eq!(alias.fenster, e.fenster);
        }
        assert!(
            t.eintraege
                .iter()
                .all(|e| basis.eintraege.contains(e) || e.provider == "anthropic-api")
        );
    }

    #[test]
    fn inline_preis_mit_falschen_werten_ist_ein_ladefehler_ohne_werte() {
        let mut e = inline_eintrag("preis-a", "preis-a");
        e["models"][0]["price"]["windows"][0]["output_micro_usd_per_mtok"] = json!(-5);
        let f = mit_eintrag(e).unwrap_err();
        assert!(f.contains("providers.v1.json"), "{f}");
        assert!(!f.contains("-5"), "{f}");
    }

    #[test]
    fn n1_schluesselvariable_ist_an_den_origin_gebunden_nicht_nur_an_den_host() {
        let mut a = proxy();
        a["id"] = json!("lokal-a");
        a["base_url"] = json!("http://127.0.0.1:4000/v1");
        let mut b = a.clone();
        b["id"] = json!("lokal-b");
        b["base_url"] = json!("http://127.0.0.1:8080/v1");
        let f = laden_wert(&json!({"version": 1, "providers": [a.clone(), b]})).unwrap_err();
        assert!(f.contains("R5 verletzt") && f.contains("Port"), "{f}");
        // Gleicher Origin (anderer Pfad) und https mit explizitem Standardport sind derselbe.
        let mut c = a.clone();
        c["id"] = json!("lokal-c");
        c["base_url"] = json!("http://127.0.0.1:4000/andere/basis");
        assert!(laden_wert(&json!({"version": 1, "providers": [a, c]})).is_ok());
        let mut d = proxy();
        d["id"] = json!("ds-zwei");
        d["auth"]["key_source"]["env"] = json!("DEEPSEEK_API_KEY");
        d["base_url"] = json!("https://api.deepseek.com:443/x");
        assert!(mit_eintrag(d.clone()).is_ok());
        d["base_url"] = json!("https://api.deepseek.com:8443/x");
        assert!(mit_eintrag(d.clone()).unwrap_err().contains("R5"));
        d["base_url"] = json!("http://api.deepseek.com/x");
        assert!(mit_eintrag(d).is_err());
    }

    #[test]
    fn n2_inline_preise_nie_in_den_preisraum_eines_vorhandenen_anbieters() {
        let tabelle = kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).unwrap();
        let text =
            |e: Value| serde_json::to_string(&json!({"version": 1, "providers": [e]})).unwrap();
        for pp in ["anthropic", "openai", "deepseek", "kimi"] {
            let mut e = inline_eintrag("preis-x", pp);
            e["models"][0]["id"] = json!("neues-modell");
            let f = Registry::laden(Some(&text(e)), Some(&tabelle)).unwrap_err();
            assert!(f.contains("R10") || f.contains("R9"), "{pp}: {f}");
        }
        // price_provider eines eingebetteten Eintrags, auch ohne Tabelle.
        let mut e = inline_eintrag("preis-x", "anthropic");
        e["models"][0]["id"] = json!("neues-modell");
        assert!(
            Registry::laden(Some(&text(e)), None)
                .unwrap_err()
                .contains("R10")
        );
        // Eigener, freier price_provider geht.
        assert!(
            Registry::laden(
                Some(&text(inline_eintrag("preis-x", "preis-x"))),
                Some(&tabelle)
            )
            .is_ok()
        );
        // Alias unter einer id, die in der Tabelle schon vorkommt, wird nicht angelegt.
        let mut e = inline_eintrag("openai", "gemeinsam");
        e["auth"]["key_source"]["env"] = json!("EIGEN_API_KEY");
        let r = Registry::laden(Some(&text(e)), Some(&tabelle)).unwrap();
        let mut t = tabelle.clone();
        r.preise_ergaenzen(&mut t);
        assert!(t.finde_eintrag("gemeinsam", "m1").is_some());
        assert!(
            t.finde_eintrag("openai", "m1").is_none(),
            "Alias im Preisraum von openai"
        );
        assert_eq!(
            t.eintraege
                .iter()
                .filter(|x| x.provider == "openai")
                .count(),
            tabelle
                .eintraege
                .iter()
                .filter(|x| x.provider == "openai")
                .count()
        );
    }

    #[test]
    fn hinweis_free_price_bei_preis_null_und_api_metered() {
        let mut e = inline_eintrag("gratis", "gratis");
        for feld in [
            "input_uncached_micro_usd_per_mtok",
            "output_micro_usd_per_mtok",
        ] {
            e["models"][0]["price"]["windows"][0][feld] = json!(0);
        }
        let a = ansicht(&[], Some(e));
        let w = a.liste_json();
        let o = w["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "gratis")
            .unwrap();
        assert!(
            o["hints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h == "free_price"),
            "{o}"
        );
        assert!(hinweis_text("free_price").contains("0"));
        let a = ansicht(&[], Some(inline_eintrag("bezahlt", "bezahlt")));
        let w = a.liste_json();
        let o = w["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "bezahlt")
            .unwrap();
        assert!(
            !o["hints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h == "free_price")
        );
    }

    // --- Ansicht ----------------------------------------------------------

    fn ansicht(umfeld: &[&str], eigener: Option<Value>) -> Ansicht {
        let registry = match eigener {
            Some(e) => mit_eintrag(e).unwrap(),
            None => Registry::standard().unwrap(),
        };
        Ansicht {
            preise: kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).ok(),
            politik: Politik::standard(),
            umfeld: Umfeld {
                gesetzt: umfeld.iter().map(|s| (*s).to_owned()).collect(),
            },
            registry,
        }
    }

    #[test]
    fn liste_zeigt_nur_host_nie_url_pfad_oder_schluessel() {
        let a = ansicht(&["DEEPSEEK_API_KEY"], None);
        let wert = a.liste_json();
        let text = wert.to_string();
        assert!(!text.contains("https://"), "{text}");
        assert!(!text.contains("/v1"), "{text}");
        let d = &wert["providers"][0];
        assert_eq!(d["id"], "deepseek");
        assert_eq!(d["host"], "api.deepseek.com");
        assert_eq!(
            d["key"],
            json!({ "variable": "DEEPSEEK_API_KEY", "set": true })
        );
        assert_eq!(wert["providers"][1]["key"]["set"], false);
        assert_eq!(wert["sources"], json!({ "embedded": 3, "config": 0 }));
        assert_eq!(d["models"][0]["priced"], true);
        assert_eq!(d["models"][0]["in_ladders"], true);
        assert_eq!(d["models"][0]["context_tokens"], 1_000_000);
    }

    #[test]
    fn hinweise_sind_eine_feste_liste() {
        let a = ansicht(&[], None);
        let h = |id: &str| -> Vec<String> {
            a.liste_json()["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == id)
                .unwrap()["hints"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(h("deepseek"), ["key_missing"]);
        // Der Claude-API-Eintrag hat keine Leiter (F5) und nur einen Modellpreis aus prices.v3.
        assert_eq!(h("anthropic-api"), ["key_missing", "not_in_ladders"]);

        // Override, http und fehlender Preis.
        let mut e = proxy();
        e["base_url"] = json!("http://127.0.0.1:4000/v1");
        let a = ansicht(&["KALNOR_PROVIDER_BASE_URL", "OPENROUTER_API_KEY"], Some(e));
        let wert = a.liste_json();
        let o = wert["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "openrouter")
            .unwrap();
        // Die Ueberschreibung gilt nur fuer eingebettete Eintraege (K-C): kein override_active
        // fuer einen Eintrag aus der Datei, wohl fuer `deepseek`.
        assert_eq!(
            o["hints"],
            json!(["not_in_ladders", "no_price", "insecure_http"])
        );
        let d = wert["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "deepseek")
            .unwrap();
        assert!(
            d["hints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x == "override_active")
        );
        assert_eq!(o["models"][0]["priced"], false);
        assert_eq!(o["models"][0]["in_ladders"], false);
        // Abo-CLI-Variable am kanonischen Host: Hinweis key_env_shadows_cli.
        let mut e = proxy();
        e["id"] = json!("claude-direkt");
        e["base_url"] = json!("https://api.anthropic.com/v1");
        e["auth"]["key_source"]["env"] = json!("ANTHROPIC_API_KEY");
        let a = ansicht(&["ANTHROPIC_API_KEY"], Some(e));
        let wert = a.liste_json();
        let o = wert["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "claude-direkt")
            .unwrap();
        assert!(
            o["hints"]
                .as_array()
                .unwrap()
                .contains(&json!("key_env_shadows_cli"))
        );
        // Umgebungsvariable DEEPSEEK_BASE_URL wirkt nur auf deepseek (K-C).
        let a = ansicht(&["DEEPSEEK_BASE_URL"], None);
        let wert = a.liste_json();
        let hinweise: Vec<&Value> = wert["providers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["hints"])
            .collect();
        assert!(
            hinweise[0]
                .as_array()
                .unwrap()
                .contains(&json!("override_active"))
        );
        assert!(
            !hinweise[1]
                .as_array()
                .unwrap()
                .contains(&json!("override_active"))
        );
    }

    #[test]
    fn zeige_hat_details_und_unbekannte_id_ist_none() {
        let a = ansicht(&[], None);
        assert!(a.zeige_json("nope").is_none());
        let k = a.zeige_json("kimi").unwrap();
        assert_eq!(k["dialect"]["usage"], "kimi");
        assert_eq!(
            k["errors"]["billing_codes"],
            json!(["exceeded_current_quota_error"])
        );
        assert_eq!(
            k["retry"],
            json!({ "attempts": 3, "max_retry_after_ms": 30000 })
        );
        assert_eq!(k["balance"], "kimi");
        assert_eq!(k["models"][0]["default"], true);
        assert_eq!(k["models"][0]["vision"], true);
        assert!(!k.to_string().contains("https://"));

        let d = a.zeige_json("deepseek").unwrap();
        assert_eq!(d["models"][0]["id"], "deepseek-flash");
        assert_eq!(d["models"][0]["vision"], true);
        assert_eq!(d["models"][1]["id"], "deepseek-v4-pro");
        assert_eq!(d["models"][1]["vision"], false);
    }

    #[test]
    fn pruefung_meldet_politik_und_preisfehler_ohne_abbruch() {
        let mut a = ansicht(&[], None);
        let ok = a.pruefung_json();
        assert_eq!(ok["ok"], true);
        a.politik = Err("router.v1.json: kaputt".to_owned());
        let bericht = a.pruefung_json();
        assert_eq!(bericht["ok"], false);
        assert_eq!(bericht["router"]["ok"], false);
        assert_eq!(bericht["registry"]["ok"], true);
        // Ohne Politik sind in_ladders und der Hinweis not_in_ladders unbekannt.
        let liste = a.liste_json();
        assert!(liste["providers"][0]["models"][0]["in_ladders"].is_null());
        assert!(
            !liste["providers"][2]["hints"]
                .as_array()
                .unwrap()
                .contains(&json!("not_in_ladders"))
        );
    }

    #[test]
    fn schluesselwert_taucht_nie_in_der_ausgabe_auf() {
        // Die Ansicht liest nur das Vorhandensein einer Variable, nie ihren Wert.
        let a = ansicht(&["DEEPSEEK_API_KEY"], None);
        let text = format!(
            "{} {} {}",
            a.liste_json(),
            a.zeige_json("deepseek").unwrap(),
            a.pruefung_json()
        );
        assert!(!text.contains("sk-"));
    }
}
