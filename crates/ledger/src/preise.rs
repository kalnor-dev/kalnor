//! Preistabellen: Laden, Validierung und ganzzahlige Listenpreis-Rechnung
//! mit Zeitfenstern (DeepSeek Peak/Off-Peak, Kimi ohne Fenster) und
//! Fenstern nach Promptlaenge (Haiku 5.5).

use std::fmt;
use std::sync::OnceLock;

use kalnor_protocol::Wert;
use serde::Deserialize;
use serde_json::Value;
use time::Weekday;
use time::format_description::well_known::Rfc3339;

/// Eingebettetes Preisschema aus `schemas/preise.schema.json`.
const SCHEMA: &str = include_str!("../../../schemas/preise.schema.json");

/// Name des einzigen Kimi-Fensters; Kimi kennt keine Zeitfenster.
pub const FENSTER_IMMER: &str = "always";
/// DeepSeek-Fenster waehrend der Peak-Zeiten.
pub const FENSTER_PEAK: &str = "peak";
/// DeepSeek-Fenster ausserhalb der Peak-Zeiten.
pub const FENSTER_OFF_PEAK: &str = "off_peak";

/// Preis je 1 Mio. Tokens in ganzzahligen Mikro-USD oder `"unknown"`,
/// gueltig fuer genau ein Fenster.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FensterEintrag {
    /// Eindeutiger Fenstername innerhalb eines Preiseintrags.
    pub name: String,
    /// Promptlaengen-Stufe: das Fenster gilt nur, wenn die Promptlaenge des
    /// Requests (siehe [`prompt_laenge`]) groesser als dieser Wert ist.
    #[serde(default, rename = "prompt_tokens_over")]
    pub prompt_ueber: Option<u64>,
    /// Preis fuer ungecachte Eingabe-Tokens in Mikro-USD je Million.
    pub input_uncached_micro_usd_per_mtok: Wert<u64>,
    /// Preis fuer Cache-Lese-Tokens in Mikro-USD je Million.
    pub cache_read_micro_usd_per_mtok: Wert<u64>,
    /// Preis fuer Cache-Schreib-Tokens in Mikro-USD je Million.
    pub cache_write_micro_usd_per_mtok: Wert<u64>,
    /// Preis fuer Ausgabe-Tokens in Mikro-USD je Million.
    pub output_micro_usd_per_mtok: Wert<u64>,
    /// Preis fuer Reasoning-Tokens in Mikro-USD je Million.
    pub reasoning_micro_usd_per_mtok: Wert<u64>,
}

/// Ein Preiseintrag fuer ein passendes provider/model-Paar; je Eintrag
/// stehen die Preise je Zeitfenster bereit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreisEintrag {
    /// Anbietername (z.B. `anthropic`, `deepseek`, `openai`).
    pub provider: String,
    /// Modellname beim Anbieter.
    pub model: String,
    /// Verfuegbare Zeit- oder Promptlaengen-Preisfenster.
    #[serde(rename = "windows")]
    pub fenster: Vec<FensterEintrag>,
}

/// Eine vollstaendige Preistabelle mit Version und Quelle.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreisTabelle {
    /// Kennung der Preistabellen-Version.
    pub version: String,
    /// Quellenangabe der hinterlegten Preise.
    #[serde(rename = "source")]
    pub quelle: String,
    /// Alle provider/model-Preiseintraege.
    #[serde(rename = "entries")]
    pub eintraege: Vec<PreisEintrag>,
}

/// Fehler beim Laden einer Preistabelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreisFehler {
    /// JSON liess sich nicht parsen.
    Parsen(String),
    /// Das Dokument verletzt das Preisschema.
    Schema(String),
    /// Das Dokument liess sich nicht in Typen ueberfuehren.
    Typen(String),
}

impl fmt::Display for PreisFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreisFehler::Parsen(text) => write!(f, "parse price table: {text}"),
            PreisFehler::Schema(text) => write!(f, "price table violates schema: {text}"),
            PreisFehler::Typen(text) => write!(f, "Preistabelle in Typen: {text}"),
        }
    }
}

impl std::error::Error for PreisFehler {}

impl From<serde_json::Error> for PreisFehler {
    fn from(fehler: serde_json::Error) -> Self {
        PreisFehler::Parsen(fehler.to_string())
    }
}

/// Laedt eine Preistabelle aus JSON und validiert sie gegen das Preisschema.
///
/// # Errors
///
/// Liefert `PreisFehler::Parsen` bei ungueltigem JSON, `PreisFehler::Schema`
/// bei Schema-, Eindeutigkeits-, Stufen- oder Erreichbarkeitsverletzungen und
/// `PreisFehler::Typen`, wenn sich das Dokument nicht deserialisieren laesst.
pub fn laden(text: &str) -> Result<PreisTabelle, PreisFehler> {
    let wert: Value = serde_json::from_str(text)?;
    validierer()?
        .validate(&wert)
        .map_err(|fehler| PreisFehler::Schema(format!("{fehler}")))?;
    let tabelle: PreisTabelle =
        serde_json::from_value(wert).map_err(|fehler| PreisFehler::Typen(fehler.to_string()))?;
    pruefe_eindeutig(&tabelle)?;
    for eintrag in &tabelle.eintraege {
        pruefe_stufen(eintrag)?;
        pruefe_erreichbar(eintrag)?;
    }
    Ok(tabelle)
}

/// Die Auswahl nimmt den ersten Treffer; jeder weitere Eintrag oder Fenstername
/// bliebe still ungenutzt. Darum sind provider/model-Paare in der Tabelle und
/// Fensternamen je Eintrag eindeutig. Die Meldung nennt nur provider/model.
fn pruefe_eindeutig(tabelle: &PreisTabelle) -> Result<(), PreisFehler> {
    for (i, eintrag) in tabelle.eintraege.iter().enumerate() {
        let id = format!("{}/{}", eintrag.provider, eintrag.model);
        if tabelle.eintraege[..i]
            .iter()
            .any(|frueher| frueher.provider == eintrag.provider && frueher.model == eintrag.model)
        {
            return Err(PreisFehler::Schema(format!(
                "{id}: appears multiple times in the table, only the first entry would apply"
            )));
        }
        for (j, fenster) in eintrag.fenster.iter().enumerate() {
            if eintrag.fenster[..j].iter().any(|f| f.name == fenster.name) {
                return Err(PreisFehler::Schema(format!(
                    "{id}: a window name appears multiple times, only the first window would apply"
                )));
            }
        }
    }
    Ok(())
}

/// Jedes Fenster eines Eintrags muss von [`waehle_fenster`] erreichbar sein, sonst
/// bliebe sein Preis still ungenutzt (oder die Kosten blieben trotz Preis `unknown`):
/// - Zeitfenster-Anbieter (`deepseek`, `kimi`): nur Namen, die [`fenster_name`]
///   liefern kann.
/// - Andere Anbieter ohne Promptlaengen-Stufen: genau ein Fenster.
fn pruefe_erreichbar(eintrag: &PreisEintrag) -> Result<(), PreisFehler> {
    let id = format!("{}/{}", eintrag.provider, eintrag.model);
    let zeitnamen: Vec<String> = ["2026-11-10T02:00:00Z", "2026-11-14T12:00:00Z"]
        .iter()
        .filter_map(|ts| fenster_name(&eintrag.provider, ts))
        .collect();
    if !zeitnamen.is_empty() {
        if let Some(f) = eintrag
            .fenster
            .iter()
            .find(|f| !zeitnamen.contains(&f.name))
        {
            return Err(PreisFehler::Schema(format!(
                "{id}: window {:?} is never selected for this provider (allowed: {})",
                f.name,
                zeitnamen.join(", ")
            )));
        }
        return Ok(());
    }
    if eintrag.fenster.iter().all(|f| f.prompt_ueber.is_none()) && eintrag.fenster.len() != 1 {
        return Err(PreisFehler::Schema(format!(
            "{id}: without prompt-length tiers this provider requires exactly one window"
        )));
    }
    Ok(())
}

/// Ein Eintrag mit Promptlaengen-Stufen muss die Auswahl eindeutig halten:
/// - Anbieter mit Zeitfenstern (`deepseek`, `kimi`) waehlen ihr Fenster nach
///   Zeit ([`fenster_name`]); eine Kombination mit Stufen gibt es nicht, die
///   Schwelle griffe nie.
/// - Genau ein Basisfenster ohne Schwelle und paarweise verschiedene Schwellen.
/// - Eine Schwelle von `u64::MAX` griffe nie (keine Promptlaenge ist groesser).
fn pruefe_stufen(eintrag: &PreisEintrag) -> Result<(), PreisFehler> {
    if eintrag.fenster.iter().all(|f| f.prompt_ueber.is_none()) {
        return Ok(());
    }
    let id = format!("{}/{}", eintrag.provider, eintrag.model);
    if fenster_name(&eintrag.provider, "1970-01-01T00:00:00Z").is_some() {
        return Err(PreisFehler::Schema(format!(
            "{id}: prompt-length tiers (prompt_tokens_over) are not allowed for this provider, \
             because it selects its pricing window by time window"
        )));
    }
    if eintrag
        .fenster
        .iter()
        .any(|f| f.prompt_ueber == Some(u64::MAX))
    {
        return Err(PreisFehler::Schema(format!(
            "{id}: prompt_tokens_over must not be {}, the tier would never trigger",
            u64::MAX
        )));
    }
    let basis = eintrag
        .fenster
        .iter()
        .filter(|f| f.prompt_ueber.is_none())
        .count();
    let mut schwellen: Vec<u64> = eintrag
        .fenster
        .iter()
        .filter_map(|f| f.prompt_ueber)
        .collect();
    schwellen.sort_unstable();
    let doppelt = schwellen.windows(2).any(|paar| paar[0] == paar[1]);
    if basis != 1 || doppelt {
        return Err(PreisFehler::Schema(format!(
            "{id}: prompt-length tiers require exactly one base window without prompt_tokens_over and distinct thresholds"
        )));
    }
    Ok(())
}

fn validierer() -> Result<&'static jsonschema::Validator, PreisFehler> {
    static VALIDIERER: OnceLock<Result<jsonschema::Validator, PreisFehler>> = OnceLock::new();
    VALIDIERER
        .get_or_init(|| {
            let schema: Value = serde_json::from_str(SCHEMA).map_err(PreisFehler::from)?;
            jsonschema::options()
                .offline()
                .build(&schema)
                .map_err(|fehler| PreisFehler::Schema(fehler.to_string()))
        })
        .as_ref()
        .map_err(PreisFehler::clone)
}

impl PreisTabelle {
    /// Eingebettete Preistabelle aus `config/prices.v3.json`, einmalig geladen
    /// und gegen das Schema validiert.
    ///
    /// # Errors
    ///
    /// Liefert `PreisFehler`, falls die eingebettete Tabelle nicht geladen oder
    /// validiert werden kann.
    pub fn eingebettet() -> Result<&'static PreisTabelle, PreisFehler> {
        static TABELLE: OnceLock<Result<PreisTabelle, PreisFehler>> = OnceLock::new();
        TABELLE
            .get_or_init(|| laden(include_str!("../../../config/prices.v3.json")))
            .as_ref()
            .map_err(PreisFehler::clone)
    }

    /// Looks up the price entry for `(provider, model)`.
    ///
    /// Exact matches always win. When `provider == "google"` and no exact entry
    /// exists, a single trailing `agy` thinking-level suffix (`-minimal`,
    /// `-low`, `-medium`, `-high`, `-xhigh`) is stripped so step-level models
    /// like `gemini-4-neon-medium` or `gemini-helium-minimal` resolve to their
    /// base model entry. Unknown models remain `None` (fail-closed).
    #[must_use]
    pub fn finde_eintrag(&self, provider: &str, model: &str) -> Option<&PreisEintrag> {
        if let Some(exact) = self
            .eintraege
            .iter()
            .find(|eintrag| eintrag.provider == provider && eintrag.model == model)
        {
            return Some(exact);
        }
        if provider == "google" {
            for suffix in ["-minimal", "-low", "-medium", "-high", "-xhigh"] {
                if let Some(base) = model.strip_suffix(suffix)
                    && !base.is_empty()
                {
                    return self
                        .eintraege
                        .iter()
                        .find(|eintrag| eintrag.provider == provider && eintrag.model == base);
                }
            }
        }
        None
    }
}

/// Ermittelt das Preisfenster eines Anbieters zum Zeitpunkt der Antwort.
///
/// DeepSeek ist Mo-Fr 01:00-04:00 und 06:00-10:00 UTC `peak`, sonst
/// `off_peak`. Chinesische Feiertage sind nicht hinterlegt; Werktage gelten
/// als peak-faehig. Kimi hat nur das Fenster `immer`. Liefert `None` fuer
/// unbekannte Anbieter oder ungueltige Zeitstempel.
pub fn fenster_name(provider: &str, ts: &str) -> Option<String> {
    match provider {
        "deepseek" => {
            let zeit = time::OffsetDateTime::parse(ts, &Rfc3339).ok()?;
            let werktag = !matches!(zeit.weekday(), Weekday::Saturday | Weekday::Sunday);
            let stunde = zeit.hour();
            let peak = werktag && ((1_u8..4).contains(&stunde) || (6_u8..10).contains(&stunde));
            Some(if peak { FENSTER_PEAK } else { FENSTER_OFF_PEAK }.to_owned())
        }
        "kimi" => Some(FENSTER_IMMER.to_owned()),
        _ => None,
    }
}

/// Promptlaenge eines Requests: Eingabetokens neu plus Cache gelesen plus
/// Cache geschrieben (Definition der Anthropic-Preisseite). Fehlt eine der
/// drei Zahlen, ist die Laenge unbekannt.
#[must_use]
pub fn prompt_laenge(zaehler: &TokenZaehler) -> Wert<u64> {
    match (
        &zaehler.input_uncached,
        &zaehler.cache_read,
        &zaehler.cache_write,
    ) {
        (Wert::Bekannt(neu), Wert::Bekannt(gelesen), Wert::Bekannt(geschrieben)) => neu
            .checked_add(*gelesen)
            .and_then(|summe| summe.checked_add(*geschrieben))
            .map_or(Wert::Unbekannt, Wert::Bekannt),
        _ => Wert::Unbekannt,
    }
}

/// Waehlt bei einem Eintrag mit Promptlaengen-Stufen das Fenster mit der
/// groessten Schwelle unterhalb der Promptlaenge, sonst das Basisfenster.
/// `None` bei unbekannter Promptlaenge oder mehrdeutigem Basisfenster.
fn waehle_nach_prompt<'a>(
    eintrag: &'a PreisEintrag,
    zaehler: &TokenZaehler,
) -> Option<&'a FensterEintrag> {
    let prompt = *prompt_laenge(zaehler).bekannt()?;
    let mut basis = eintrag.fenster.iter().filter(|f| f.prompt_ueber.is_none());
    let (Some(basis), None) = (basis.next(), basis.next()) else {
        return None;
    };
    let stufe = eintrag
        .fenster
        .iter()
        .filter(|f| f.prompt_ueber.is_some_and(|schwelle| prompt > schwelle))
        .max_by_key(|f| f.prompt_ueber);
    Some(stufe.unwrap_or(basis))
}

/// Waehlt das Preisfenster eines Eintrags fuer einen Request.
///
/// Zeitabhaengige Anbieter (`deepseek`) nutzen [`fenster_name`] zum Zeitpunkt
/// der Antwort. Hat der Eintrag Promptlaengen-Stufen (Haiku 5.5; `laden` laesst
/// sie bei Zeitfenster-Anbietern nicht zu), entscheidet
/// [`prompt_laenge`] des Requests; fehlt eine Zahl, ist das Fenster
/// unbekannt. Hat der Eintrag genau ein Fenster (Abo-/Pauschalanbieter wie
/// anthropic, openai, kimi), gilt dieses. Sonst `None`; der Aufrufer meldet
/// dann `unknown`.
#[must_use]
pub fn waehle_fenster<'a>(
    eintrag: &'a PreisEintrag,
    provider: &str,
    ts: &str,
    zaehler: &TokenZaehler,
) -> Option<&'a FensterEintrag> {
    if let Some(name) = fenster_name(provider, ts) {
        return eintrag.fenster.iter().find(|fenster| fenster.name == name);
    }
    if eintrag.fenster.iter().any(|f| f.prompt_ueber.is_some()) {
        return waehle_nach_prompt(eintrag, zaehler);
    }
    match eintrag.fenster.as_slice() {
        [einziges] => Some(einziges),
        _ => None,
    }
}

/// Zaehler eines `usage`-Ereignisses; Basis der Listenpreis-Rechnung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenZaehler {
    /// Ungecachte Eingabe-Tokens.
    pub input_uncached: Wert<u64>,
    /// Aus dem Cache gelesene Eingabe-Tokens.
    pub cache_read: Wert<u64>,
    /// In den Cache geschriebene Eingabe-Tokens.
    pub cache_write: Wert<u64>,
    /// Gesamte Ausgabe-Tokens inklusive Reasoning-Anteil.
    pub output: Wert<u64>,
    /// Davon-Anteil der Reasoning-Tokens an `output`.
    pub reasoning: Wert<u64>,
}

/// Dividiert einen ganzzahligen Zaehler kaufmaennisch (halbe Einheit auf) durch `nenner`.
///
/// Liefert `None`, wenn der Nenner 0 ist oder das gerundete Ergebnis nicht in
/// ein `u64` passt. Es wird nicht gesaettigt.
pub fn runde_kaufmaennisch(zaehler: u128, nenner: u64) -> Option<u64> {
    if nenner == 0 {
        return None;
    }
    let halbe = u128::from(nenner / 2);
    let gerundet = zaehler.checked_add(halbe)? / u128::from(nenner);
    u64::try_from(gerundet).ok()
}

/// Berechnet das Listenpreis-Aequivalent eines Requests fuer ein Zeitfenster.
///
/// `reasoning` ist ein "davon"-Anteil von `output` (die Output-Tokens
/// enthalten die Reasoning-Tokens bereits). Kosten sind daher
/// `output * output_preis + reasoning * (reasoning_preis - output_preis)`;
/// bei gleichen Preisen faellt der Reasoning-Term weg, auch wenn `reasoning`
/// unbekannt ist. Je Token-Art wird mit `i128` gerechnet, die Summe einmalig
/// kaufmaennisch durch 1_000_000 geteilt. Null Tokens kosten auch bei
/// unbekanntem Preis null. Sind Tokens unbekannt oder ist ein Verbrauch
/// groesser null ohne Preis, oder ergibt sich ein Ueberlauf oder eine negative
/// Summe, ist das Gesamtergebnis `"unknown"`.
#[must_use]
pub fn listenpreis(fenster: &FensterEintrag, zaehler: &TokenZaehler) -> Wert<u64> {
    let paare = [
        (
            &zaehler.input_uncached,
            &fenster.input_uncached_micro_usd_per_mtok,
        ),
        (&zaehler.cache_read, &fenster.cache_read_micro_usd_per_mtok),
        (
            &zaehler.cache_write,
            &fenster.cache_write_micro_usd_per_mtok,
        ),
        (&zaehler.output, &fenster.output_micro_usd_per_mtok),
    ];
    let mut summe: i128 = 0;
    for (anzahl, preis) in paare {
        match (anzahl, preis) {
            (Wert::Bekannt(0), _) => {}
            (Wert::Bekannt(anzahl), Wert::Bekannt(preis)) => {
                let Some(neue_summe) = mul_add(summe, i128::from(*anzahl), i128::from(*preis))
                else {
                    return Wert::Unbekannt;
                };
                summe = neue_summe;
            }
            _ => return Wert::Unbekannt,
        }
    }
    // Reasoning: nur der Preisaufschlag gegenueber output.
    let aufschlag = match (
        &fenster.reasoning_micro_usd_per_mtok,
        &fenster.output_micro_usd_per_mtok,
    ) {
        (Wert::Bekannt(r), Wert::Bekannt(o)) => Some(i128::from(*r) - i128::from(*o)),
        _ => None,
    };
    match (&zaehler.reasoning, aufschlag) {
        (Wert::Bekannt(0), _) | (_, Some(0)) => {}
        (Wert::Bekannt(anzahl), Some(aufschlag)) => {
            let Some(neue_summe) = mul_add(summe, i128::from(*anzahl), aufschlag) else {
                return Wert::Unbekannt;
            };
            summe = neue_summe;
        }
        _ => return Wert::Unbekannt,
    }
    let Ok(summe) = u128::try_from(summe) else {
        return Wert::Unbekannt;
    };
    match runde_kaufmaennisch(summe, 1_000_000) {
        Some(wert) => Wert::Bekannt(wert),
        None => Wert::Unbekannt,
    }
}

fn mul_add(summe: i128, anzahl: i128, preis: i128) -> Option<i128> {
    summe.checked_add(anzahl.checked_mul(preis)?)
}

#[cfg(test)]
mod tests {
    use super::{
        FENSTER_OFF_PEAK, FENSTER_PEAK, FensterEintrag, PreisTabelle, TokenZaehler, fenster_name,
        laden, listenpreis, prompt_laenge, runde_kaufmaennisch, waehle_fenster,
    };
    use kalnor_protocol::Wert;

    fn fenster(name: &str) -> FensterEintrag {
        FensterEintrag {
            name: name.to_owned(),
            prompt_ueber: None,
            input_uncached_micro_usd_per_mtok: Wert::Bekannt(150_000),
            cache_read_micro_usd_per_mtok: Wert::Bekannt(3_000),
            cache_write_micro_usd_per_mtok: Wert::Unbekannt,
            output_micro_usd_per_mtok: Wert::Bekannt(600_000),
            reasoning_micro_usd_per_mtok: Wert::Unbekannt,
        }
    }

    fn zaehler() -> TokenZaehler {
        TokenZaehler {
            input_uncached: Wert::Bekannt(1_000_000),
            cache_read: Wert::Bekannt(1_000_000),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(1_000_000),
            reasoning: Wert::Bekannt(0),
        }
    }

    #[test]
    fn kaufmaennisch_rundet_halbe_auf() {
        assert_eq!(runde_kaufmaennisch(0, 1_000_000), Some(0));
        assert_eq!(runde_kaufmaennisch(499_999, 1_000_000), Some(0));
        assert_eq!(runde_kaufmaennisch(500_000, 1_000_000), Some(1));
        assert_eq!(runde_kaufmaennisch(1_500_000, 1_000_000), Some(2));
        assert_eq!(runde_kaufmaennisch(1, 0), None);
        assert_eq!(
            runde_kaufmaennisch(u128::from(u64::MAX) * 1_000_000, 1),
            None
        );
    }

    #[test]
    fn listenpreis_mit_bekannten_arten() {
        let z = zaehler();
        // 150000 + 3000 + 0 + 600000 + 0 = 753000 Mikro-USD.
        assert_eq!(
            listenpreis(&fenster(FENSTER_OFF_PEAK), &z),
            Wert::Bekannt(753_000)
        );
    }

    #[test]
    fn listenpreis_mit_verbrauch_ohne_preis_ist_unbekannt() {
        let mut z = zaehler();
        z.cache_write = Wert::Bekannt(1_000);
        // Verbrauch groesser null ohne Preis -> Gesamtergebnis unbekannt.
        assert_eq!(listenpreis(&fenster(FENSTER_OFF_PEAK), &z), Wert::Unbekannt);
    }

    #[test]
    fn listenpreis_mit_unbekanntem_verbrauch_ist_unbekannt() {
        let mut z = zaehler();
        z.output = Wert::Unbekannt;
        assert_eq!(listenpreis(&fenster(FENSTER_OFF_PEAK), &z), Wert::Unbekannt);
    }

    #[test]
    fn null_tokens_kosten_auch_ohne_preis_null() {
        let z = TokenZaehler {
            input_uncached: Wert::Bekannt(0),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(0),
            reasoning: Wert::Bekannt(0),
        };
        assert_eq!(
            listenpreis(&fenster(FENSTER_OFF_PEAK), &z),
            Wert::Bekannt(0)
        );
    }

    #[test]
    fn ueberlauf_wird_zu_unbekannt_statt_gesaettigt() {
        let fenster = FensterEintrag {
            name: "peak".to_owned(),
            prompt_ueber: None,
            input_uncached_micro_usd_per_mtok: Wert::Bekannt(u64::MAX),
            cache_read_micro_usd_per_mtok: Wert::Bekannt(u64::MAX),
            cache_write_micro_usd_per_mtok: Wert::Bekannt(u64::MAX),
            output_micro_usd_per_mtok: Wert::Bekannt(u64::MAX),
            reasoning_micro_usd_per_mtok: Wert::Bekannt(u64::MAX),
        };
        let z = TokenZaehler {
            input_uncached: Wert::Bekannt(u64::MAX),
            cache_read: Wert::Bekannt(u64::MAX),
            cache_write: Wert::Bekannt(u64::MAX),
            output: Wert::Bekannt(u64::MAX),
            reasoning: Wert::Bekannt(u64::MAX),
        };
        assert_eq!(listenpreis(&fenster, &z), Wert::Unbekannt);
    }

    #[test]
    fn eingebettete_tabelle_ist_gueltig() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        assert_eq!(tabelle.version, "v3");
        assert_eq!(tabelle.eintraege.len(), 35);
        let gemini = tabelle
            .finde_eintrag("google", "gemini-4-argon-medium")
            .unwrap();
        assert_eq!(gemini.fenster.len(), 1);
        let opus = tabelle
            .finde_eintrag("anthropic", "claude-opus-5-5")
            .unwrap();
        assert_eq!(
            opus.fenster[0].output_micro_usd_per_mtok,
            Wert::Bekannt(20_000_000)
        );
        let eintrag = tabelle.finde_eintrag("deepseek", "deepseek-flash").unwrap();
        assert_eq!(eintrag.fenster.len(), 2);
        let off = eintrag
            .fenster
            .iter()
            .find(|fenster| fenster.name == FENSTER_OFF_PEAK)
            .unwrap();
        assert_eq!(off.output_micro_usd_per_mtok, Wert::Bekannt(600_000));
        let kimi = tabelle.finde_eintrag("kimi", "kimi-k3.1-pro").unwrap();
        assert_eq!(kimi.fenster.len(), 1);
        assert_eq!(kimi.fenster[0].name, super::FENSTER_IMMER);
        assert_eq!(
            kimi.fenster[0].cache_write_micro_usd_per_mtok,
            Wert::Bekannt(2_000_000)
        );
    }

    #[test]
    fn fenster_name_peak_werktag_innerhalb_der_fenster() {
        // Dienstag 2026-11-10, 02:00 UTC -> peak.
        assert_eq!(
            fenster_name("deepseek", "2026-11-10T02:00:00.000Z").as_deref(),
            Some(FENSTER_PEAK)
        );
        // Dienstag 2026-11-10, 06:30 UTC -> peak.
        assert_eq!(
            fenster_name("deepseek", "2026-11-10T06:30:00.000Z").as_deref(),
            Some(FENSTER_PEAK)
        );
        // Dienstag 2026-11-10, 09:59 UTC -> peak.
        assert_eq!(
            fenster_name("deepseek", "2026-11-10T09:59:59.000Z").as_deref(),
            Some(FENSTER_PEAK)
        );
    }

    #[test]
    fn fenster_name_off_peak_am_wochenende_und_ausserhalb() {
        // Samstag 2026-11-14, 02:00 UTC -> off_peak.
        assert_eq!(
            fenster_name("deepseek", "2026-11-14T02:00:00.000Z").as_deref(),
            Some(FENSTER_OFF_PEAK)
        );
        // Dienstag 2026-11-10, 00:59 UTC -> off_peak.
        assert_eq!(
            fenster_name("deepseek", "2026-11-10T00:59:59.000Z").as_deref(),
            Some(FENSTER_OFF_PEAK)
        );
        // Dienstag 2026-11-10, 04:00 UTC -> off_peak (Fenstergrenze).
        assert_eq!(
            fenster_name("deepseek", "2026-11-10T04:00:00.000Z").as_deref(),
            Some(FENSTER_OFF_PEAK)
        );
        // Dienstag 2026-11-10, 10:00 UTC -> off_peak (Fenstergrenze).
        assert_eq!(
            fenster_name("deepseek", "2026-11-10T10:00:00.000Z").as_deref(),
            Some(FENSTER_OFF_PEAK)
        );
    }

    #[test]
    fn fenster_name_kimi_und_unbekannt() {
        assert_eq!(
            fenster_name("kimi", "2026-11-10T02:00:00.000Z").as_deref(),
            Some(super::FENSTER_IMMER)
        );
        assert_eq!(fenster_name("sonst", "2026-11-10T02:00:00.000Z"), None);
        assert_eq!(fenster_name("deepseek", "kaputt"), None);
    }

    #[test]
    fn waehle_fenster_einzelfenster_und_deepseek() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let ts = "2026-11-10T02:00:00.000Z";
        let opus = tabelle
            .finde_eintrag("anthropic", "claude-opus-5-5")
            .unwrap();
        assert_eq!(
            waehle_fenster(opus, "anthropic", ts, &zaehler()).map(|f| f.name.as_str()),
            Some(super::FENSTER_IMMER)
        );
        let gpt = tabelle.finde_eintrag("openai", "gpt-5.5").unwrap();
        assert!(waehle_fenster(gpt, "openai", ts, &zaehler()).is_some());
        let ds = tabelle.finde_eintrag("deepseek", "deepseek-flash").unwrap();
        assert_eq!(
            waehle_fenster(ds, "deepseek", ts, &zaehler()).map(|f| f.name.as_str()),
            Some(FENSTER_PEAK)
        );
        // Zwei Fenster, aber kaputter Zeitstempel: kein Raten.
        assert!(waehle_fenster(ds, "deepseek", "kaputt", &zaehler()).is_none());
    }

    fn gleichpreisig() -> FensterEintrag {
        let mut f = fenster(super::FENSTER_IMMER);
        f.output_micro_usd_per_mtok = Wert::Bekannt(30_000_000);
        f.reasoning_micro_usd_per_mtok = Wert::Bekannt(30_000_000);
        f.input_uncached_micro_usd_per_mtok = Wert::Bekannt(0);
        f.cache_read_micro_usd_per_mtok = Wert::Bekannt(0);
        f
    }

    fn nur_output(output: u64, reasoning: Wert<u64>) -> TokenZaehler {
        TokenZaehler {
            input_uncached: Wert::Bekannt(0),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(output),
            reasoning,
        }
    }

    #[test]
    fn reasoning_ist_anteil_von_output_keine_doppelzaehlung() {
        // gpt-5.5: 100 Output inkl. 30 Reasoning, 30 USD/Mtok -> 3000 Mikro-USD.
        assert_eq!(
            listenpreis(&gleichpreisig(), &nur_output(100, Wert::Bekannt(30))),
            Wert::Bekannt(3_000)
        );
        // Reasoning unbekannt, Preise gleich -> Kosten trotzdem bekannt.
        assert_eq!(
            listenpreis(&gleichpreisig(), &nur_output(100, Wert::Unbekannt)),
            Wert::Bekannt(3_000)
        );
    }

    #[test]
    fn reasoning_aufschlag_und_abschlag_werden_nur_fuer_den_anteil_gerechnet() {
        let mut f = gleichpreisig();
        f.reasoning_micro_usd_per_mtok = Wert::Bekannt(40_000_000);
        // 100*30 + 30*(40-30) = 3300
        assert_eq!(
            listenpreis(&f, &nur_output(100, Wert::Bekannt(30))),
            Wert::Bekannt(3_300)
        );
        f.reasoning_micro_usd_per_mtok = Wert::Bekannt(20_000_000);
        // 100*30 + 30*(20-30) = 2700 (negative Differenz)
        assert_eq!(
            listenpreis(&f, &nur_output(100, Wert::Bekannt(30))),
            Wert::Bekannt(2_700)
        );
        // Preise verschieden, Reasoning unbekannt -> unknown.
        assert_eq!(
            listenpreis(&f, &nur_output(100, Wert::Unbekannt)),
            Wert::Unbekannt
        );
    }

    const TS: &str = "2026-11-10T02:00:00.000Z";

    fn prompt(neu: Wert<u64>, gelesen: Wert<u64>, geschrieben: Wert<u64>) -> TokenZaehler {
        TokenZaehler {
            input_uncached: neu,
            cache_read: gelesen,
            cache_write: geschrieben,
            output: Wert::Bekannt(0),
            reasoning: Wert::Bekannt(0),
        }
    }

    fn haiku_fenster(zaehler: &TokenZaehler) -> Option<String> {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let eintrag = tabelle
            .finde_eintrag("anthropic", "claude-haiku-5-5")
            .unwrap();
        waehle_fenster(eintrag, "anthropic", TS, zaehler).map(|f| f.name.clone())
    }

    #[test]
    fn prompt_laenge_summiert_neu_gelesen_geschrieben() {
        let z = prompt(Wert::Bekannt(1), Wert::Bekannt(20), Wert::Bekannt(300));
        assert_eq!(prompt_laenge(&z), Wert::Bekannt(321));
        let z = prompt(Wert::Bekannt(u64::MAX), Wert::Bekannt(1), Wert::Bekannt(0));
        assert_eq!(prompt_laenge(&z), Wert::Unbekannt);
    }

    #[test]
    fn haiku_schwelle_knapp_darunter_darauf_und_darueber() {
        let bekannt = Wert::Bekannt;
        // 99.999 und genau 100.000 Tokens: unteres Fenster ("bis 100.000").
        let unter = prompt(bekannt(99_999), bekannt(0), bekannt(0));
        assert_eq!(haiku_fenster(&unter).as_deref(), Some("up_to_100k"));
        let auf = prompt(bekannt(100_000), bekannt(0), bekannt(0));
        assert_eq!(haiku_fenster(&auf).as_deref(), Some("up_to_100k"));
        // 100.001 Tokens: oberes Fenster ("ueber 100.000").
        let ueber = prompt(bekannt(100_001), bekannt(0), bekannt(0));
        assert_eq!(haiku_fenster(&ueber).as_deref(), Some("over_100k"));
    }

    #[test]
    fn haiku_promptlaenge_zaehlt_cache_read_und_write_mit() {
        let bekannt = Wert::Bekannt;
        let nur_cache_read = prompt(bekannt(1), bekannt(100_000), bekannt(0));
        assert_eq!(haiku_fenster(&nur_cache_read).as_deref(), Some("over_100k"));
        let nur_cache_write = prompt(bekannt(0), bekannt(0), bekannt(100_001));
        assert_eq!(
            haiku_fenster(&nur_cache_write).as_deref(),
            Some("over_100k")
        );
        let gemischt = prompt(bekannt(40_000), bekannt(30_000), bekannt(30_000));
        assert_eq!(haiku_fenster(&gemischt).as_deref(), Some("up_to_100k"));
        // Output zaehlt nicht zur Promptlaenge.
        let mut viel_output = gemischt;
        viel_output.output = bekannt(500_000);
        assert_eq!(haiku_fenster(&viel_output).as_deref(), Some("up_to_100k"));
    }

    #[test]
    fn haiku_fehlender_zaehler_macht_fenster_unbekannt() {
        let bekannt = Wert::Bekannt;
        for z in [
            prompt(Wert::Unbekannt, bekannt(0), bekannt(0)),
            prompt(bekannt(0), Wert::Unbekannt, bekannt(0)),
            prompt(bekannt(0), bekannt(0), Wert::Unbekannt),
        ] {
            assert_eq!(haiku_fenster(&z), None);
        }
    }

    #[test]
    fn haiku_preise_je_fenster_laut_preisseite() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let eintrag = tabelle
            .finde_eintrag("anthropic", "claude-haiku-5-5")
            .unwrap();
        // Je 1 Mio. Tokens jeder Art: Input + Cache-Read + 1h-Cache-Write + Output.
        let je_million = TokenZaehler {
            input_uncached: Wert::Bekannt(1_000_000),
            cache_read: Wert::Bekannt(1_000_000),
            cache_write: Wert::Bekannt(1_000_000),
            output: Wert::Bekannt(1_000_000),
            reasoning: Wert::Bekannt(0),
        };
        let fenster = |name: &str| eintrag.fenster.iter().find(|f| f.name == name).unwrap();
        // 0,10 + 0,01 + 0,20 + 0,50 = 0,81 USD.
        assert_eq!(
            listenpreis(fenster("up_to_100k"), &je_million),
            Wert::Bekannt(810_000)
        );
        // 0,50 + 0,05 + 1,00 + 2,50 = 4,05 USD.
        assert_eq!(
            listenpreis(fenster("over_100k"), &je_million),
            Wert::Bekannt(4_050_000)
        );
    }

    #[test]
    fn promptlaenge_wirkt_nur_bei_stufen_andere_modelle_bleiben() {
        let tabelle = PreisTabelle::eingebettet().unwrap();
        let riesig = prompt(Wert::Bekannt(900_000), Wert::Bekannt(0), Wert::Bekannt(0));
        let unklar = prompt(Wert::Unbekannt, Wert::Unbekannt, Wert::Unbekannt);
        for (provider, modell) in [
            ("anthropic", "claude-opus-5-5"),
            ("anthropic", "claude-haiku-4-5"),
            ("openai", "gpt-5.5"),
            ("kimi", "kimi-k3"),
        ] {
            let eintrag = tabelle.finde_eintrag(provider, modell).unwrap();
            for z in [&riesig, &unklar] {
                assert_eq!(
                    waehle_fenster(eintrag, provider, TS, z).map(|f| f.name.as_str()),
                    eintrag.fenster.first().map(|f| f.name.as_str()),
                    "{provider}/{modell}"
                );
            }
        }
        // DeepSeek-Zeitfenster bleibt unabhaengig von der Promptlaenge.
        let ds = tabelle.finde_eintrag("deepseek", "deepseek-flash").unwrap();
        for z in [&riesig, &unklar] {
            assert_eq!(
                waehle_fenster(ds, "deepseek", TS, z).map(|f| f.name.as_str()),
                Some(FENSTER_PEAK)
            );
            assert_eq!(
                waehle_fenster(ds, "deepseek", "2026-11-14T02:00:00.000Z", z)
                    .map(|f| f.name.as_str()),
                Some(FENSTER_OFF_PEAK)
            );
        }
    }

    fn tabelle_mit_fenstern(fenster: &str) -> String {
        format!(
            r#"{{"version":"v3","source":"test","entries":[{{"provider":"anthropic","model":"m","windows":[{fenster}]}}]}}"#
        )
    }

    fn fenster_json(name: &str, ueber: Option<u64>) -> String {
        let schwelle = ueber.map_or(String::new(), |n| format!(r#""prompt_tokens_over":{n},"#));
        format!(
            r#"{{"name":"{name}",{schwelle}"input_uncached_micro_usd_per_mtok":1,"cache_read_micro_usd_per_mtok":1,"cache_write_micro_usd_per_mtok":1,"output_micro_usd_per_mtok":1,"reasoning_micro_usd_per_mtok":1}}"#
        )
    }

    fn eintrag_json(provider: &str, fenster: &str) -> String {
        format!(
            r#"{{"version":"v3","source":"test","entries":[{{"provider":"{provider}","model":"m","windows":[{fenster}]}}]}}"#
        )
    }

    #[test]
    fn laden_lehnt_promptlaengen_stufen_bei_zeitfenster_anbietern_ab() {
        // Kimi: Basisfenster `always` plus Stufe. Ohne Ablehnung gewaenne bei
        // 100.001 Prompt-Tokens still das Basisfenster (Zeitwahl schlaegt Stufe).
        let kimi = eintrag_json(
            "kimi",
            &format!(
                "{},{}",
                fenster_json("always", None),
                fenster_json("over_100k", Some(100_000))
            ),
        );
        let fehler = laden(&kimi).unwrap_err();
        assert!(matches!(fehler, super::PreisFehler::Schema(_)));
        let text = fehler.to_string();
        assert!(text.contains("kimi/m"), "{text}");
        assert!(text.contains("time window"), "{text}");
        // DeepSeek: die Zeitwahl (peak/off_peak) uebersteuerte die Schwelle ebenso.
        let deepseek = eintrag_json(
            "deepseek",
            &format!(
                "{},{},{}",
                fenster_json("off_peak", None),
                fenster_json("peak", Some(1_000)),
                fenster_json("over_100k", Some(100_000))
            ),
        );
        assert!(laden(&deepseek).is_err());
        // Ohne Stufen bleiben Zeitfenster und das Einzelfenster gueltig.
        let zeit = eintrag_json(
            "deepseek",
            &format!(
                "{},{}",
                fenster_json("off_peak", None),
                fenster_json("peak", None)
            ),
        );
        assert!(laden(&zeit).is_ok());
        assert!(laden(&eintrag_json("kimi", &fenster_json("always", None))).is_ok());
    }

    #[test]
    fn laden_lehnt_schwelle_ab_die_nie_greift() {
        let basis = fenster_json("a", None);
        // Promptlaenge > u64::MAX gibt es nicht.
        let nie = tabelle_mit_fenstern(&format!("{basis},{}", fenster_json("b", Some(u64::MAX))));
        let text = laden(&nie).unwrap_err().to_string();
        assert!(text.contains("anthropic/m"), "{text}");
        let knapp = tabelle_mit_fenstern(&format!(
            "{basis},{}",
            fenster_json("b", Some(u64::MAX - 1))
        ));
        assert!(laden(&knapp).is_ok());
    }

    #[test]
    fn laden_prueft_promptlaengen_stufen() {
        let basis = fenster_json("a", None);
        let stufe = fenster_json("b", Some(10));
        let gut = tabelle_mit_fenstern(&format!("{basis},{stufe}"));
        assert!(laden(&gut).is_ok());
        // Ohne Basisfenster, mit zwei Basisfenstern und mit doppelter Schwelle.
        let ohne_basis = tabelle_mit_fenstern(&stufe);
        assert!(laden(&ohne_basis).is_err());
        let zwei_basen =
            tabelle_mit_fenstern(&format!("{basis},{},{stufe}", fenster_json("c", None)));
        assert!(laden(&zwei_basen).is_err());
        let doppelt =
            tabelle_mit_fenstern(&format!("{basis},{stufe},{}", fenster_json("c", Some(10))));
        assert!(laden(&doppelt).is_err());
        // Negative Schwelle verletzt das Schema (einzelnes Fenster, sonst gueltig).
        let negativ = tabelle_mit_fenstern(
            &fenster_json("a", None).replace("\"name\"", "\"prompt_tokens_over\":-1,\"name\""),
        );
        assert!(matches!(
            laden(&negativ),
            Err(super::PreisFehler::Schema(_))
        ));
    }

    #[test]
    fn laden_lehnt_doppelten_eintrag_fuer_dasselbe_modell_ab() {
        // `finde_eintrag` nimmt den ersten Treffer: die Stufen des zweiten
        // Eintrags griffen nie, der Request wuerde zum Basistarif bepreist.
        let einfach = fenster_json("always", None);
        let stufen = format!(
            "{},{}",
            fenster_json("up_to_100k", None),
            fenster_json("over_100k", Some(100_000))
        );
        let eintrag = |fenster: &str| {
            format!(r#"{{"provider":"anthropic","model":"m","windows":[{fenster}]}}"#)
        };
        let doppelt = format!(
            r#"{{"version":"v3","source":"test","entries":[{},{}]}}"#,
            eintrag(&einfach),
            eintrag(&stufen)
        );
        let fehler = laden(&doppelt).unwrap_err();
        assert!(matches!(fehler, super::PreisFehler::Schema(_)));
        let text = fehler.to_string();
        assert!(text.contains("anthropic/m"), "{text}");
        assert!(text.contains("multiple times"), "{text}");
        // Gleicher Anbieter mit anderem Modell bleibt gueltig.
        let andere = format!(
            r#"{{"version":"v3","source":"test","entries":[{},{}]}}"#,
            eintrag(&einfach),
            eintrag(&stufen).replace(r#""model":"m""#, r#""model":"n""#)
        );
        assert!(laden(&andere).is_ok());
    }

    #[test]
    fn laden_lehnt_doppelte_fensternamen_ab() {
        // DeepSeek: `waehle_fenster` nimmt per Name das erste Fenster, ein
        // zweites `peak` mit anderem Preis bliebe unbenutzt.
        let mut teuer = fenster_json("peak", None);
        teuer = teuer.replace(
            r#""output_micro_usd_per_mtok":1"#,
            r#""output_micro_usd_per_mtok":9"#,
        );
        let deepseek = eintrag_json(
            "deepseek",
            &format!(
                "{},{},{}",
                fenster_json("off_peak", None),
                fenster_json("peak", None),
                teuer
            ),
        );
        let text = laden(&deepseek).unwrap_err().to_string();
        assert!(text.contains("deepseek/m"), "{text}");
        assert!(text.contains("window name"), "{text}");
        // Kimi: zweimal `always`.
        let kimi = eintrag_json(
            "kimi",
            &format!(
                "{},{}",
                fenster_json("always", None),
                fenster_json("always", None)
            ),
        );
        assert!(laden(&kimi).is_err());
        // Auch bei Anbietern ohne Zeitwahl sind Namen je Eintrag eindeutig.
        let stufen = tabelle_mit_fenstern(&format!(
            "{},{}",
            fenster_json("a", None),
            fenster_json("a", Some(10))
        ));
        assert!(laden(&stufen).is_err());
    }

    #[test]
    fn laden_lehnt_unerreichbare_fenster_ab() {
        // Kimi waehlt nur `always`; ein anderes Fenster wuerde nie gewaehlt.
        let kimi = eintrag_json("kimi", &fenster_json("other", None));
        let text = laden(&kimi).unwrap_err().to_string();
        assert!(
            text.contains("kimi/m") && text.contains("never selected"),
            "{text}"
        );
        assert!(laden(&eintrag_json("kimi", &fenster_json("always", None))).is_ok());
        // DeepSeek: nur `peak` und `off_peak`.
        let deepseek = eintrag_json(
            "deepseek",
            &format!(
                "{},{},{}",
                fenster_json("peak", None),
                fenster_json("off_peak", None),
                fenster_json("nacht", None)
            ),
        );
        assert!(laden(&deepseek).is_err());
        // Andere Anbieter ohne Stufen: genau ein Fenster, sonst bliebe alles `unknown`.
        let zwei = eintrag_json(
            "anthropic",
            &format!("{},{}", fenster_json("a", None), fenster_json("b", None)),
        );
        let text = laden(&zwei).unwrap_err().to_string();
        assert!(text.contains("exactly one window"), "{text}");
        assert!(laden(&eintrag_json("anthropic", &fenster_json("always", None))).is_ok());
    }

    #[test]
    fn google_agy_models_resolve_with_effort_suffixes_and_exact_costs() {
        let tabelle = PreisTabelle::eingebettet().expect("embedded price table");
        for model in [
            "gemini-helium",
            "gemini-helium-minimal",
            "gemini-helium-medium",
            "gemini-4-neon",
            "gemini-4-neon-high",
            "gemini-pro-orchestrator-neon",
        ] {
            assert!(
                tabelle.finde_eintrag("google", model).is_some(),
                "missing price entry for google/{model}"
            );
        }
        for unknown in ["gemini-unknown", "gemini-unknown-high"] {
            assert!(
                tabelle.finde_eintrag("google", unknown).is_none(),
                "unexpected price entry for google/{unknown}"
            );
        }

        let zaehler = TokenZaehler {
            input_uncached: Wert::Bekannt(13_941),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(759),
            reasoning: Wert::Unbekannt,
        };
        let helium = tabelle.finde_eintrag("google", "gemini-helium").unwrap();
        assert_eq!(
            listenpreis(&helium.fenster[0], &zaehler),
            Wert::Bekannt(26_604)
        );

        let neon = tabelle
            .finde_eintrag("google", "gemini-4-neon-medium")
            .unwrap();
        assert_eq!(
            listenpreis(&neon.fenster[0], &zaehler),
            Wert::Bekannt(53_208)
        );

        let incomplete = TokenZaehler {
            input_uncached: Wert::Unbekannt,
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(759),
            reasoning: Wert::Unbekannt,
        };
        assert_eq!(
            listenpreis(&helium.fenster[0], &incomplete),
            Wert::Unbekannt
        );
    }
}
