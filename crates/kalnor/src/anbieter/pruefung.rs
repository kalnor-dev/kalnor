//! Laden und Validierung der Anbieter-Registry (Schema, Regeln R1..R12, S1..S5).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use kalnor_ledger::preise::{FensterEintrag, PreisEintrag, PreisTabelle, fenster_name};
use kalnor_provider::profil::externe_url_pruefen;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    Abrechnung, Anbieter, AuthArt, Eintrag, Herkunft, KANONISCHE_HOSTS, Modell, Protokoll,
    RESERVIERTE_IDS, SCHEMA,
};

/// SHA-256 (hex) ueber die kanonischen Texte der Dateien (Schluessel sortiert).
pub(super) fn hash_texte(texte: &[&str]) -> String {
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

pub(super) fn validierer() -> Result<&'static jsonschema::Validator, String> {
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
pub(super) fn datei_parsen(
    text: &str,
    name: &str,
    herkunft: Herkunft,
) -> Result<(Vec<Eintrag>, String), String> {
    datei_lesen(text, name, herkunft, true)
}

/// Liest eine Registry-Datei; `pruefen: false` laesst Schema, R3 und Eintragsregeln aus
/// (nur fuer die eingebettete Datei, siehe [`Registry::eingebettet_ungeprueft`]).
pub(super) fn datei_lesen(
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
pub(super) fn schluesselaehnlich(wert: &Value, zeiger: &str) -> Option<String> {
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

pub(super) fn pointer_maskiert(schluessel: &str) -> String {
    schluessel.replace('~', "~0").replace('/', "~1")
}

/// Regeln je Eintrag (R4 bis R9, R12 und die Kreuzfeld-Regeln). Fehlertexte nennen die
/// `id` (vom Schema auf ein festes Muster beschraenkt) und die Regel.
pub(super) fn anbieter_pruefen(a: &Anbieter) -> Result<(), String> {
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
    dialekt_pruefen(a)?;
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
    // R8/R9: Modelle und Inline-Preise.
    modelle_pruefen(a)?;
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

fn dialekt_pruefen(a: &Anbieter) -> Result<(), String> {
    let id = &a.id;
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
    Ok(())
}

fn modelle_pruefen(a: &Anbieter) -> Result<(), String> {
    let id = &a.id;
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
    Ok(())
}

/// Muster `^[A-Z][A-Z0-9_]{0,55}_API_KEY$` der Schluesselvariablen (Nachtrag zu S3).
pub(super) fn schluessel_variable_gueltig(name: &str) -> bool {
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
pub(super) fn basis_url_pruefen(url: &str, auth: AuthArt) -> Result<(), String> {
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
pub(super) fn schluessel_hosts_pruefen(
    eingebettet: &[Eintrag],
    konfig: &[Eintrag],
) -> Result<(), String> {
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
pub(super) fn preis_ist_null(m: &Modell) -> bool {
    m.price.as_ref().is_some_and(|p| {
        p.windows.iter().any(|f| {
            f.input_uncached_micro_usd_per_mtok == json!(0)
                && f.output_micro_usd_per_mtok == json!(0)
        })
    })
}

/// Inline-Preis eines Modells als Preiseintrag der Tabelle (unter dem `price_provider`);
/// `Err` bei Werten, die das Preisschema nicht kennt (nur Meldung ohne Werte).
pub(super) fn inline_preis_eintrag(
    preis_provider: &str,
    m: &Modell,
) -> Result<PreisEintrag, String> {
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
pub(super) fn preis_paare_pruefen(
    eintraege: &[Eintrag],
    preise: Option<&PreisTabelle>,
) -> Result<(), String> {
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
