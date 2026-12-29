//! Anbieterprofil: alle Anbieterunterschiede als Daten, nicht hart verdrahtet.

use std::fmt;

use kalnor_sandbox::Vertraulichkeitsklasse;
use kalnor_security::net::AuthorityError;

/// Typed error returned by provider profile and URL validation helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    /// Unknown access level (`none`, `read`, `write`, `exec`).
    InvalidAccess(String),
    /// `KALNOR_PROVIDER_BASE_URL` is not a loopback address.
    InvalidBaseUrlOverride,
    /// Invalid URL authority or scheme when validating a loopback target.
    InvalidLoopbackUrl {
        /// Human-readable reason (without echoing secret values).
        reason: String,
        /// Underlying authority parse error.
        source: AuthorityError,
    },
    /// Valid URL authority, but host is not loopback.
    NotLoopback(String),
    /// External URL is not absolute (`scheme://host`).
    MissingScheme,
    /// External URL contains userinfo (`@`).
    ContainsUserinfo,
    /// External URL uses a scheme other than `http` or `https`.
    UnsupportedScheme,
    /// Private LAN URL uses `http` with credentials (requires `https`, S1).
    LanRequiresHttps,
    /// Public URL uses `http` instead of `https` (S1).
    ExternalRequiresHttps,
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileError::InvalidAccess(val) => {
                write!(
                    f,
                    "invalid access: {val} (allowed: none, read, write, exec)"
                )
            }
            ProfileError::InvalidBaseUrlOverride => write!(
                f,
                "{BASE_URL_VARIABLE} must be a loopback address (127.0.0.0/8, ::1, localhost); variable is not applied"
            ),
            ProfileError::InvalidLoopbackUrl { reason, .. } => f.write_str(reason),
            ProfileError::NotLoopback(url) => write!(
                f,
                "address {url} is not loopback; local class only allows 127.0.0.0/8, ::1, and localhost"
            ),
            ProfileError::MissingScheme => f.write_str("is not an absolute URL"),
            ProfileError::ContainsUserinfo => f.write_str("must not contain credentials"),
            ProfileError::UnsupportedScheme => f.write_str("must be http or https"),
            ProfileError::LanRequiresHttps => f.write_str(
                "may only be reached on the LAN via https or with auth.kind none over http (S1)",
            ),
            ProfileError::ExternalRequiresHttps => f.write_str(
                "requires https (http only for loopback and private address literals, S1)",
            ),
        }
    }
}

impl std::error::Error for ProfileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProfileError::InvalidLoopbackUrl { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Generische Basis-URL-Ueberschreibung; gedacht fuer Integrationstests und `kalnor selftest`.
/// Gilt in jedem Build nur mit Loopback-Adresse ([`basis_url_ueberschreibung_pruefen`]).
pub const BASE_URL_VARIABLE: &str = "KALNOR_PROVIDER_BASE_URL";
/// Name des lokalen Anbieters.
pub const NAME_LOKAL: &str = "local";
/// Spezifische Basis-URL-Ueberschreibung des lokalen Anbieters.
pub const LOKAL_BASE_URL_VARIABLE: &str = "KALNOR_LOCAL_BASE_URL";
/// Standard-Basis-URL des lokalen Ollama-Dienstes (OpenAI-kompatibel).
pub const LOKAL_BASE_URL_STANDARD: &str = "http://127.0.0.1:11434/v1";
/// Standardmodell des lokalen Anbieters.
pub const LOKAL_MODELL_STANDARD: &str = "qwen3:8b";

/// Zugriffsstufe des Werkzeug-Kinds; steuert Sandbox und Werkzeugkatalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zugriff {
    /// Keine Werkzeuge: reines Gespraech.
    Kein,
    /// Nur lesende Werkzeuge, Arbeitsverzeichnis schreibgeschuetzt.
    Lesen,
    /// Zusaetzlich schreibende Werkzeuge, Arbeitsverzeichnis beschreibbar.
    Schreiben,
    /// Schliesst Schreiben ein und erlaubt zusaetzlich `befehl_ausfuehren`.
    Ausfuehren,
}

impl Zugriff {
    /// Parses the CLI access level; default is `read`.
    ///
    /// # Errors
    /// Returns [`ProfileError::InvalidAccess`] for unknown values.
    pub fn parsen(wert: Option<&str>) -> Result<Zugriff, ProfileError> {
        match wert {
            None | Some("read") => Ok(Zugriff::Lesen),
            Some("none") => Ok(Zugriff::Kein),
            Some("write") => Ok(Zugriff::Schreiben),
            Some("exec") => Ok(Zugriff::Ausfuehren),
            Some(anderer) => Err(ProfileError::InvalidAccess(anderer.to_owned())),
        }
    }

    /// Wire-Name der Stufe.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Zugriff::Kein => "none",
            Zugriff::Lesen => "read",
            Zugriff::Schreiben => "write",
            Zugriff::Ausfuehren => "exec",
        }
    }

    /// True, wenn Schreibwerkzeuge erlaubt sind (`schreiben` oder `ausfuehren`).
    #[must_use]
    pub fn schreibt(self) -> bool {
        matches!(self, Zugriff::Schreiben | Zugriff::Ausfuehren)
    }

    /// True, wenn `befehl_ausfuehren` erlaubt ist.
    #[must_use]
    pub fn fuehrt_aus(self) -> bool {
        self == Zugriff::Ausfuehren
    }
}

/// Authentifizierung der Anfragen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthArt {
    /// `Authorization: Bearer <schluessel>`.
    Bearer,
    /// `x-api-key: <schluessel>` (Anthropic Messages API).
    XApiKey,
    /// Kein Authorization-Header (lokale Dienste ohne Schluessel).
    Kein,
}

impl AuthArt {
    /// True, wenn die Anfrage einen Schluessel mitsendet (Bearer oder `x-api-key`).
    #[must_use]
    pub fn mit_schluessel(self) -> bool {
        !matches!(self, AuthArt::Kein)
    }
}

/// Wire-Protokoll eines Anbieters (`protocol` der Registry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protokoll {
    /// OpenAI-kompatible Chat Completions (`/chat/completions`).
    OpenAiChat,
    /// Anthropic Messages API (`/v1/messages`); siehe `crate::anthropic`.
    AnthropicMessages,
}

/// Wie Reasoning in Folgeanfragen zurueckgegeben wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningRegel {
    /// DeepSeek: `reasoning_content` der Assistant-Nachricht in Folgeanfragen
    /// mit Tools mitsenden.
    ReasoningContentMitsenden,
    /// Kimi K3: die Assistant-Nachricht unveraendert zurueckgeben.
    NachrichtUnveraendert,
    /// Lokal (Ollama, Strata, ...): Reasoning weder ausgeben noch zurueckschicken;
    /// `<think>...</think>` wird zusaetzlich defensiv aus `content` entfernt.
    NichtAusgeben,
}

/// Aufbau der `role:"tool"`-Nachricht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMessageForm {
    /// DeepSeek: nur `tool_call_id`.
    NurToolCallId,
    /// Kimi: `name` zusaetzlich zu `tool_call_id`.
    NameUndToolCallId,
}

/// Name des Feldes, das die maximale Ausgabelaenge traegt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenGrenzFeld {
    /// Kein Limit-Feld senden (lokale Dienste, die kein solches erwarten).
    Kein,
    /// DeepSeek: `max_tokens`.
    MaxTokens,
    /// Kimi K3: `max_completion_tokens`.
    MaxCompletionTokens,
}

/// Herkunft der Token-Zaehler im Usage-Objekt der Antwort (`dialect.usage` der Registry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageArt {
    /// Nur die OpenAI-Felder plus `prompt_cache_hit_tokens`.
    OpenAi,
    /// DeepSeek: Cache-Treffer und -Fehlgriffe als eigene Felder.
    DeepSeek,
    /// Kimi: `cached_tokens` und Reasoning-Unterzaehler.
    Kimi,
    /// Lokale Server (Ollama, Strata, ...).
    Lokal,
    /// Anthropic: `input_tokens` (ohne Cache), `cache_read_input_tokens`,
    /// `cache_creation_input_tokens`, `output_tokens` einschliesslich Thinking.
    Anthropic,
}

/// Erkennungsregel fuer leeres Guthaben; wird nie wiederholt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaFehlerRegel {
    /// HTTP-Statuswerte, die leeres Guthaben bedeuten (DeepSeek 402).
    pub status_werte: Vec<u16>,
    /// Fehler-Codes, die bei 429 leeres Guthaben bedeuten (Kimi).
    pub fehler_codes: Vec<String>,
}

impl QuotaFehlerRegel {
    /// Prueft, ob die Kombination aus Status und Fehler-Code leeres Guthaben ist.
    #[must_use]
    pub fn trifft_zu(&self, status: u16, code: Option<&str>) -> bool {
        if self.status_werte.contains(&status) {
            return true;
        }
        code.is_some_and(|code| {
            self.fehler_codes
                .iter()
                .any(|erwartet| erwartet.as_str() == code)
        })
    }
}

/// Fehlercodes und Wartegrenze je Anbieter fuer die Fehlerklassen (contract 0.20.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FehlerRegeln {
    /// Codes, die Ueberlast melden (auch bei 429).
    pub overload_codes: Vec<String>,
    /// Codes, die ein Rate-Limit melden.
    pub rate_limit_codes: Vec<String>,
    /// Codes, die ein erschoepftes Tages- oder Abo-Fenster melden.
    pub quota_window_codes: Vec<String>,
    /// Codes, die eine Kontextueberschreitung melden.
    pub context_codes: Vec<String>,
    /// Codes, die eine Inhaltsregel melden.
    pub policy_codes: Vec<String>,
    /// Obergrenze fuer abgewartetes `Retry-After` in Millisekunden; eine laengere Wartezeit
    /// wird nicht abgewartet, der Lauf endet mit `retry_after_ms`.
    pub max_retry_after_ms: u64,
}

impl Default for FehlerRegeln {
    fn default() -> Self {
        FehlerRegeln {
            overload_codes: Vec::new(),
            rate_limit_codes: Vec::new(),
            quota_window_codes: Vec::new(),
            context_codes: Vec::new(),
            policy_codes: Vec::new(),
            max_retry_after_ms: 30_000,
        }
    }
}

/// Anbieterprofil; alle Werte sind Konfiguration und nicht im Schleifencode
/// verdrahtet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnbieterProfil {
    /// Kurzer Anbietername (z. B. `deepseek`, `kimi`, `local`).
    pub name: String,
    /// Basis-URL der Anbieter-API.
    pub base_url: String,
    /// Konfiguriertes Standardmodell.
    pub modell: String,
    /// Name der Umgebungsvariable fuer den API-Schluessel.
    pub schluessel_variable: String,
    /// Vertraulichkeitsklasse fuer Datenflusspruefungen.
    pub klasse: Vertraulichkeitsklasse,
    /// Umgang mit Reasoning-Feldern in Anfrage und Antwort.
    pub reasoning: ReasoningRegel,
    /// Erwartetes Format von Werkzeug-Ergebnismeldungen.
    pub tool_message_form: ToolMessageForm,
    /// Feldname fuer die Ausgabetoken-Obergrenze.
    pub token_grenzfeld: TokenGrenzFeld,
    /// Regel zur Erkennung von erschöpftem Guthaben oder Kontingent.
    pub quota_fehler: QuotaFehlerRegel,
    /// Fehlerklassen: Codes und Wartegrenze.
    pub fehler: FehlerRegeln,
    /// Authentifizierungsverfahren gegenueber der API.
    pub auth: AuthArt,
    /// Anzahl der HTTP-Versuche inklusive des ersten Versuchs.
    pub versuche: usize,
    /// Name des lokalen Servers (nur Backend `local`), z. B. `strata`.
    pub server: Option<String>,
    /// Art des lokalen Servers (`ollama`, `strata`, `lmstudio`, `llamacpp`, `openai`).
    pub server_art: Option<String>,
    /// Optionale Reasoning-Stufe (`low`, `medium`, `high`), als
    /// `reasoning_effort` gesendet.
    pub reasoning_effort: Option<String>,
    /// Werkzeugaufrufe im Antworttext (Qwen-XML, Hermes-JSON) retten, wenn die Antwort keine
    /// strukturierten `tool_calls` hat. Nur `local` schaltet das ein.
    pub text_toolcall_rettung: bool,
    /// Kompaktes Werkzeugprofil fuer lokale Modelle (reduzierter Tool-Overhead ohne
    /// `list_directory`, `repo_map` und `update_plan` auf `exec`).
    pub kompakt_werkzeuge: bool,
    /// Herkunft der Token-Zaehler.
    pub usage: UsageArt,
    /// Zusaetzliche Kopfzeilen (`dialect.extra_headers`): Namen aus der Erlaubtliste der
    /// Registry, nie Authentifizierung und nie ein Schluesselwert (S7).
    pub extra_headers: Vec<(String, String)>,
    /// Antworten standardmaessig als Strom (SSE) holen (`dialect.stream` der Registry; Paket
    /// R23). Eigene Eintraege der Datei sind ohne ausdrueckliche Angabe `false`, `local`
    /// ebenfalls (nur mit `--stream`). `--stream=on|off` und `KALNOR_STREAM` uebersteuern.
    pub strom: bool,
    /// Wire-Protokoll; `AnthropicMessages` bekommt in `HttpClient` eine Umsetzung von der
    /// internen Nachrichtenform (OpenAI-Muster) auf die Messages API.
    pub protokoll: Protokoll,
    /// `anthropic-version`-Header (`dialect.anthropic_version`); leer bei `openai_chat`.
    pub anthropic_version: String,
    /// TTL der Prompt-Cache-Haltepunkte (`dialect.cache_ttl`: `5m` oder `1h`); `None` ohne
    /// Caching. Nur `anthropic_messages`.
    pub cache_ttl: Option<String>,
}

impl AnbieterProfil {
    /// Test-Profil mit den Werten des eingebetteten Registry-Eintrags `deepseek`; im Betrieb
    /// kommt das Profil aus der Registry (`kalnor::anbieter`).
    #[cfg(test)]
    #[must_use]
    pub fn deepseek(modell: String) -> AnbieterProfil {
        AnbieterProfil {
            name: "deepseek".to_owned(),
            base_url: basis_url_aufloesen("deepseek", "https://api.deepseek.com")
                .expect("Test-Umgebung"),
            modell,
            schluessel_variable: "DEEPSEEK_API_KEY".to_owned(),
            klasse: Vertraulichkeitsklasse::ApiExtern,
            reasoning: ReasoningRegel::ReasoningContentMitsenden,
            tool_message_form: ToolMessageForm::NurToolCallId,
            token_grenzfeld: TokenGrenzFeld::MaxTokens,
            quota_fehler: QuotaFehlerRegel {
                status_werte: vec![402],
                fehler_codes: Vec::new(),
            },
            fehler: FehlerRegeln::default(),
            auth: AuthArt::Bearer,
            versuche: 3,
            server: None,
            server_art: None,
            reasoning_effort: None,
            text_toolcall_rettung: false,
            kompakt_werkzeuge: false,
            usage: UsageArt::DeepSeek,
            extra_headers: Vec::new(),
            strom: true,
            protokoll: Protokoll::OpenAiChat,
            anthropic_version: String::new(),
            cache_ttl: None,
        }
    }

    /// Test-Profil mit den Werten des eingebetteten Registry-Eintrags `kimi`.
    #[cfg(test)]
    #[must_use]
    pub fn kimi(modell: String) -> AnbieterProfil {
        AnbieterProfil {
            name: "kimi".to_owned(),
            base_url: basis_url_aufloesen("kimi", "https://api.moonshot.ai/v1")
                .expect("Test-Umgebung"),
            modell,
            schluessel_variable: "KIMI_API_KEY".to_owned(),
            klasse: Vertraulichkeitsklasse::ApiExtern,
            reasoning: ReasoningRegel::NachrichtUnveraendert,
            tool_message_form: ToolMessageForm::NameUndToolCallId,
            token_grenzfeld: TokenGrenzFeld::MaxCompletionTokens,
            quota_fehler: QuotaFehlerRegel {
                status_werte: Vec::new(),
                fehler_codes: vec!["exceeded_current_quota_error".to_owned()],
            },
            fehler: FehlerRegeln::default(),
            auth: AuthArt::Bearer,
            versuche: 3,
            server: None,
            server_art: None,
            reasoning_effort: None,
            text_toolcall_rettung: false,
            kompakt_werkzeuge: false,
            usage: UsageArt::Kimi,
            extra_headers: Vec::new(),
            strom: true,
            protokoll: Protokoll::OpenAiChat,
            anthropic_version: String::new(),
            cache_ttl: None,
        }
    }

    /// Standard-Profil fuer lokale Modelle (Ollama, OpenAI-kompatibel).
    /// Kein Schluessel, Klasse `local-only`; `base_url` ist per
    /// `KALNOR_LOCAL_BASE_URL` ueberschreibbar.
    #[must_use]
    pub fn lokal(modell: String) -> AnbieterProfil {
        AnbieterProfil {
            name: NAME_LOKAL.to_owned(),
            base_url: lokal_basis_url(),
            modell,
            schluessel_variable: String::new(),
            klasse: Vertraulichkeitsklasse::LocalOnly,
            reasoning: ReasoningRegel::NichtAusgeben,
            tool_message_form: ToolMessageForm::NurToolCallId,
            token_grenzfeld: TokenGrenzFeld::Kein,
            quota_fehler: QuotaFehlerRegel {
                status_werte: Vec::new(),
                fehler_codes: Vec::new(),
            },
            fehler: FehlerRegeln::default(),
            auth: AuthArt::Kein,
            versuche: 2,
            server: Some("ollama".to_owned()),
            server_art: Some("ollama".to_owned()),
            reasoning_effort: None,
            text_toolcall_rettung: true,
            kompakt_werkzeuge: true,
            usage: UsageArt::Lokal,
            extra_headers: Vec::new(),
            strom: false,
            protokoll: Protokoll::OpenAiChat,
            anthropic_version: String::new(),
            cache_ttl: None,
        }
    }

    /// Profil fuer einen bestimmten lokalen Server (`base_url` endet auf `/v1`).
    /// Die URL wird hier noch nicht geprueft; das tun der Aufrufer
    /// ([`loopback_url_pruefen`]) und der Transport vor jeder Anfrage.
    #[must_use]
    pub fn lokal_server(
        modell: String,
        server: &str,
        art: &str,
        base_url: String,
    ) -> AnbieterProfil {
        let mut profil = AnbieterProfil::lokal(modell);
        profil.base_url = base_url;
        profil.server = Some(server.to_owned());
        profil.server_art = Some(art.to_owned());
        profil
    }

    /// Standardmodell des lokalen Anbieters; Registry-Anbieter tragen es als
    /// `models[].default`.
    #[must_use]
    pub fn standard_modell(name: &str) -> Option<String> {
        match name {
            NAME_LOKAL => Some(LOKAL_MODELL_STANDARD.to_owned()),
            _ => None,
        }
    }
}

/// Resolves the base URL of a built-in registry provider: `KALNOR_PROVIDER_BASE_URL`
/// (loopback only, [`basis_url_ueberschreibung_pruefen`]) takes precedence, then
/// `<ID>_BASE_URL`, then `standard`.
///
/// # Errors
/// Returns [`ProfileError::InvalidBaseUrlOverride`] if `KALNOR_PROVIDER_BASE_URL` is not loopback.
pub fn basis_url_aufloesen(anbieter: &str, standard: &str) -> Result<String, ProfileError> {
    basis_url_ueberschreibung_pruefen()?;
    let variable = format!("{}_BASE_URL", anbieter.to_uppercase());
    let url = std::env::var(BASE_URL_VARIABLE)
        .ok()
        .filter(|wert| !wert.is_empty())
        .or_else(|| {
            std::env::var(&variable)
                .ok()
                .filter(|wert| !wert.is_empty())
        })
        .unwrap_or_else(|| standard.to_owned());
    Ok(url)
}

/// Validates `KALNOR_PROVIDER_BASE_URL` (E7): when set and non-empty it must be loopback.
/// Error text never echoes the URL value.
///
/// # Errors
/// Returns [`ProfileError::InvalidBaseUrlOverride`] if the variable is not a loopback address.
pub fn basis_url_ueberschreibung_pruefen() -> Result<(), ProfileError> {
    basis_url_ueberschreibung_pruefen_wert(std::env::var(BASE_URL_VARIABLE).ok().as_deref())
}

/// Like [`basis_url_ueberschreibung_pruefen`] with an explicit value.
///
/// # Errors
/// Returns [`ProfileError::InvalidBaseUrlOverride`] if `wert` is non-empty and not loopback.
pub fn basis_url_ueberschreibung_pruefen_wert(wert: Option<&str>) -> Result<(), ProfileError> {
    match wert.filter(|w| !w.is_empty()) {
        Some(url) if loopback_url_pruefen(url).is_err() => {
            Err(ProfileError::InvalidBaseUrlOverride)
        }
        _ => Ok(()),
    }
}

/// Basis-URL des lokalen Anbieters: `KALNOR_LOCAL_BASE_URL` hat Vorrang,
/// danach die generische Test-Ueberschreibung, sonst der Ollama-Standard.
fn lokal_basis_url() -> String {
    std::env::var(LOKAL_BASE_URL_VARIABLE)
        .ok()
        .filter(|wert| !wert.is_empty())
        .or_else(|| {
            std::env::var(BASE_URL_VARIABLE)
                .ok()
                .filter(|wert| !wert.is_empty())
        })
        .unwrap_or_else(|| LOKAL_BASE_URL_STANDARD.to_owned())
}

/// Ensures a URL targets loopback only (127.0.0.0/8, ::1, localhost).
/// Trust boundary for the `local` class; rejects credentials in URLs.
///
/// # Errors
/// Returns [`ProfileError::InvalidLoopbackUrl`] or [`ProfileError::NotLoopback`].
pub fn loopback_url_pruefen(url: &str) -> Result<(), ProfileError> {
    use kalnor_security::net::{is_loopback_host, parse_authority};
    let auth = parse_authority(url).map_err(|source| {
        let reason = match source {
            AuthorityError::MissingScheme | AuthorityError::InvalidScheme => {
                format!("address {url} is not http(s)")
            }
            AuthorityError::ContainsUserinfo => format!("address {url} contains credentials"),
            AuthorityError::InvalidPort => format!("address {url} has an invalid port"),
            _ => format!("address {url} is invalid"),
        };
        ProfileError::InvalidLoopbackUrl { reason, source }
    })?;
    if is_loopback_host(&auth.host) {
        Ok(())
    } else {
        Err(ProfileError::NotLoopback(url.to_owned()))
    }
}

/// Ob eine Adresse ein privates Literal ist (RFC 1918, `fd00::/8`); Namen zaehlen nie.
fn privates_literal(url: &str) -> bool {
    let Ok(auth) = kalnor_security::net::parse_authority(url) else {
        return false;
    };
    if auth.scheme != "http" {
        return false;
    }
    auth.host
        .parse::<std::net::IpAddr>()
        .is_ok_and(kalnor_security::net::is_lan_literal_ip)
}

/// S1 transport policy for `external` targets: `https` required; `http` only for loopback
/// or (without credentials) private address literals. Never echoes the URL in error text.
///
/// # Errors
/// Returns a [`ProfileError`] variant if the URL violates the S1 policy.
pub fn externe_url_pruefen(url: &str, mit_schluessel: bool) -> Result<(), ProfileError> {
    let (schema, rest) = url.split_once("://").ok_or(ProfileError::MissingScheme)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(ProfileError::ContainsUserinfo);
    }
    match schema {
        "https" => return Ok(()),
        "http" => {}
        _ => return Err(ProfileError::UnsupportedScheme),
    }
    if loopback_url_pruefen(url).is_ok() {
        return Ok(());
    }
    if privates_literal(url) {
        if mit_schluessel {
            return Err(ProfileError::LanRequiresHttps);
        }
        return Ok(());
    }
    Err(ProfileError::ExternalRequiresHttps)
}

/// Baut die Basis-URL fuer den `/chat/completions`-Endpunkt.
#[must_use]
pub fn chat_endpunkt(base_url: &str) -> String {
    format!("{}/chat/completions", base_url.trim_end_matches('/'))
}

/// Endpunkt der Anfragen eines Profils: `/chat/completions` bzw. `/v1/messages`.
#[must_use]
pub fn anfrage_endpunkt(profil: &AnbieterProfil) -> String {
    match profil.protokoll {
        Protokoll::OpenAiChat => chat_endpunkt(&profil.base_url),
        Protokoll::AnthropicMessages => {
            format!("{}/v1/messages", profil.base_url.trim_end_matches('/'))
        }
    }
}

/// Liefert das Standardmodell eines Backend-Namens; `None` bei unbekannt.
#[must_use]
pub fn standard_modell_fuer(name: &str) -> Option<String> {
    AnbieterProfil::standard_modell(name)
}

#[cfg(test)]
mod url_tests {
    use super::externe_url_pruefen;

    #[test]
    fn s1_https_ueberall_http_nur_loopback_und_lan_ohne_schluessel() {
        for url in [
            "https://openrouter.ai/api/v1",
            "https://192.168.1.20/v1",
            "http://127.0.0.1:4000/v1",
            "http://localhost:4000/v1",
            "http://[::1]:4000/v1",
        ] {
            assert!(
                externe_url_pruefen(url, true).is_ok(),
                "{url} mit Schluessel"
            );
            assert!(
                externe_url_pruefen(url, false).is_ok(),
                "{url} ohne Schluessel"
            );
        }
        for url in [
            "http://192.168.1.20:1234/v1",
            "http://10.0.0.5/v1",
            "http://172.16.3.4/v1",
            "http://[fd12:3456::1]:8000/v1",
        ] {
            assert!(
                externe_url_pruefen(url, false).is_ok(),
                "{url} ohne Schluessel"
            );
            let f = externe_url_pruefen(url, true).unwrap_err().to_string();
            assert!(f.contains("S1"), "{url}: {f}");
            assert!(!f.contains(url), "Meldung nennt die Adresse: {f}");
        }
        // Namen sind nie "privat", auch nicht im LAN; oeffentliche Literale ebenso.
        for url in [
            "http://homeserver.lan:1234/v1",
            "http://openrouter.ai/api/v1",
            "http://8.8.8.8/v1",
            "http://192.168.1.20.example.com/v1",
        ] {
            assert!(externe_url_pruefen(url, false).is_err(), "{url}");
            assert!(externe_url_pruefen(url, true).is_err(), "{url}");
        }
        // Zugangsdaten, falsches Schema.
        assert!(externe_url_pruefen("https://u:p@openrouter.ai/v1", true).is_err());
        assert!(externe_url_pruefen("http://127.0.0.1@evil.example/v1", true).is_err());
        assert!(externe_url_pruefen("ftp://openrouter.ai/v1", true).is_err());
        assert!(externe_url_pruefen("openrouter.ai/v1", true).is_err());
    }
}
