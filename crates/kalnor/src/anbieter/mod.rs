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

mod ansicht;
mod pruefung;
#[cfg(test)]
mod tests;

pub use ansicht::{Ansicht, Umfeld, hinweis_text, pruefung_fehler_json};
pub(crate) use pruefung::host_von;

use std::collections::BTreeMap;

use kalnor_ledger::preise::{PreisEintrag, PreisTabelle, fenster_name};
use kalnor_provider::profil::{
    AnbieterProfil, AuthArt as PAuth, FehlerRegeln, Protokoll as PProtokoll, QuotaFehlerRegel,
    ReasoningRegel, TokenGrenzFeld, ToolMessageForm, UsageArt,
};
use kalnor_sandbox::Vertraulichkeitsklasse;
use serde::Deserialize;
use serde_json::Value;

use pruefung::{
    anbieter_pruefen, datei_lesen, datei_parsen, hash_texte, inline_preis_eintrag,
    preis_paare_pruefen, schluessel_hosts_pruefen, schluessel_variable_gueltig,
};

pub(super) const SCHEMA: &str = include_str!("../../../../schemas/providers.schema.json");

/// Namen, die ein Registry-Eintrag nie tragen darf: feste Backends und Reservierte.
pub(super) const RESERVIERTE_IDS: [&str; 7] =
    ["claude", "codex", "agy", "local", "lokal", "chain", "check"];

/// Variablen, die eine Abo-CLI auf API-Abrechnung umschalten (S5).
pub(super) const ABO_CLI_VARIABLEN: [&str; 3] =
    ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "CODEX_API_KEY"];

/// Variablen der Abo-CLIs sind fest an ihren kanonischen Host gebunden (Abweichung von F5/S5:
/// sie bleiben nutzbar, aber nie fuer einen anderen Host).
pub(super) const KANONISCHE_HOSTS: [(&str, &str); 3] = [
    ("ANTHROPIC_API_KEY", "api.anthropic.com"),
    ("OPENAI_API_KEY", "api.openai.com"),
    ("CODEX_API_KEY", "api.openai.com"),
];

/// Dokumentierte Test-Ueberschreibung der Basis-URL fuer alle Anbieter.
pub(super) const BASIS_URL_VARIABLE_ALLE: &str = kalnor_provider::profil::BASE_URL_VARIABLE;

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

pub(super) fn zahl_oder_unbekannt<'de, D>(d: D) -> Result<Option<u64>, D::Error>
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
