//! Kontextschicht des Router-Kerns: Ein- und Ausgabe um die reine Politik in
//! `router.rs` (`docs/router-spec.md`, Abschnitt "Kontextschicht"). Sie laedt die
//! Politik, zaehlt die Ordnermerkmale, liest die Messwerte aus dem Ledger, bildet den
//! Kontingentstatus ab, baut den Kontext der Erklaerung (`chain.route`) und gibt sie
//! als Text aus. Sie schreibt nichts und fragt nichts ab.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::{LedgerFehler, SqliteLedger};
use kalnor_protocol::Payload;
use kalnor_workcopy::{ArbeitskopieFehler, basis_zaehlen};
use serde_json::Value;

use super::anzeige::usd;
use super::auswertung::{gruppen, ketten_laden_streng, tabelle};
use super::rollen::{Rolle, Ueberschreibung, pins_pruefen};
use super::router::{
    Ausgaben, Kontext, KontingentQuelle, Merkmale, MessQuelle, Messwert, Politik, erklaeren,
    modellinfo,
};
use crate::backend::Backend;
use crate::kontingente::KontingenteSnapshot;
use crate::{effort, konfig};

/// Laedt die Politik: ein Override unter `~/.config/kalnor/router.v1.json`
/// (`KALNOR_CONFIG`) ersetzt die eingebettete Datei vollstaendig, sonst gilt die
/// eingebettete. Ein vorhandener, aber unlesbarer oder ungueltiger Override ist ein
/// Fehler, kein Rueckfall auf den Standard.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn der Override nicht lesbar ist oder die Politik-Datei ungueltig ist.
pub fn politik_laden() -> Result<Politik, String> {
    politik_aus_override(konfig::router_override())
}

fn politik_aus_override(
    override_text: Result<Option<String>, std::io::Error>,
) -> Result<Politik, String> {
    match override_text.map_err(|f| {
        format!("router.v1.json: Override im Konfigurationsordner nicht lesbar: {f}")
    })? {
        Some(text) => Politik::laden(&text),
        None => Politik::standard(),
    }
}

/// Oeffnet das Ledger unter `daten` lesend wie `chain report` (`oeffnen_nur_lesen`). Nur
/// eine nicht vorhandene Datei (`NotFound`) ist `Ok(None)` (`no_ledger`); jeder andere
/// Fehler bei der Pruefung (fehlende Rechte, Eintrag ist keine Datei) ist ein Fehler.
/// Die Pruefung liegt hier, weil `oeffnen_nur_lesen` jedes Nicht-Datei als "fehlt"
/// meldet. CLI und Web teilen diesen Weg.
///
/// # Errors
///
/// Gibt einen [`LedgerFehler`] zurueck, wenn die Datei kein regulaeres File ist oder nicht geoeffnet werden kann.
pub fn ledger_lesen(daten: &Path) -> Result<Option<SqliteLedger>, LedgerFehler> {
    let pfad = daten.join("ledger.sqlite");
    match std::fs::metadata(&pfad) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(LedgerFehler::Oeffnen(
                "Ledger ist keine regulaere Datei".to_owned(),
            ));
        }
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(fehler) => return Err(LedgerFehler::Oeffnen(fehler.to_string())),
    }
    match SqliteLedger::oeffnen_nur_lesen(&pfad) {
        Ok(ledger) => Ok(Some(ledger)),
        Err(LedgerFehler::Fehlt { .. }) => Ok(None),
        Err(fehler) => Err(fehler),
    }
}

/// Zaehlt die Ordnermerkmale (`repo_files`, `repo_bytes`) mit dem Zaehllauf
/// `basis_zaehlen`: dieselben Ignorierregeln und Grenzen wie der Basis-Baum-Hash der
/// Kette, aber ohne Dateiinhalte zu lesen. Ohne `cwd` sind beide unbekannt. Jeder
/// Fehler des Laufs (Grenzen, Ein- und Ausgabe, Git) ist ein Fehler.
///
/// # Errors
///
/// Gibt einen [`ArbeitskopieFehler`] zurueck, wenn der Zaehllauf fehlschlaegt oder Grenzen ueberschreitet.
pub fn ordner_merkmale(cwd: Option<&Path>) -> Result<Merkmale, ArbeitskopieFehler> {
    let Some(cwd) = cwd else {
        return Ok(Merkmale::default());
    };
    let zahlen = basis_zaehlen(cwd)?;
    Ok(Merkmale {
        repo_files: Some(zahlen.dateien),
        repo_bytes: Some(zahlen.bytes),
        ..Merkmale::default()
    })
}

/// Messwerte aus der Kettenauswertung: die letzten `last_chains` Ketten (global, neueste
/// zuerst) ueber den strengen Ladepfad, gruppiert nach `<rolle>/<modell_schluessel>`.
/// Ohne Ledger gibt es keine Messwerte. Jeder Lesefehler ist ein Fehler, nie ein
/// Messwert aus unvollstaendigen Daten.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn das strenge Laden der Ketten aus dem Ledger fehlschlaegt.
pub fn messwerte(
    ledger: Option<&SqliteLedger>,
    preise: &PreisTabelle,
    politik: &Politik,
) -> Result<(BTreeMap<String, Messwert>, MessQuelle), String> {
    let Some(ledger) = ledger else {
        return Ok((BTreeMap::new(), MessQuelle::KeinLedger));
    };
    let letzte = usize::try_from(politik.messung().last_chains).unwrap_or(usize::MAX);
    let ketten = ketten_laden_streng(ledger, preise, letzte)?;
    let mut karte = BTreeMap::new();
    for gruppe in gruppen(&ketten, "role_model") {
        let Some(schluessel) = gruppe["key"].as_str() else {
            continue;
        };
        let kosten = &gruppe["cost_micro_usd"];
        karte.insert(
            schluessel.to_owned(),
            Messwert {
                n: kosten["n"].as_u64().unwrap_or(0),
                unknown: kosten["unknown"].as_u64().unwrap_or(0),
                median: kosten["median"].as_u64(),
                p80: kosten["p80"].as_u64(),
            },
        );
    }
    Ok((
        karte,
        MessQuelle::Kettenbericht {
            ketten: ketten.len(),
        },
    ))
}

/// Kontingentstatus je Backend aus einem Snapshot. Der Name wird ueber
/// `Backend::name_normalisiert` abgebildet, der erste Eintrag je Backend zaehlt, ein
/// fehlendes Backend ist `unknown`. Ohne Snapshot (`None`) sind alle `unknown` und die
/// Quelle ist `NichtAbgefragt`.
#[must_use]
pub fn kontingent_status(
    snapshot: Option<&KontingenteSnapshot>,
) -> (BTreeMap<String, String>, KontingentQuelle) {
    let mut status: BTreeMap<String, String> = Backend::alle()
        .iter()
        .map(|b| (b.name().to_owned(), "unknown".to_owned()))
        .collect();
    let Some(snapshot) = snapshot else {
        return (status, KontingentQuelle::NichtAbgefragt);
    };
    let mut gesehen: BTreeSet<&str> = BTreeSet::new();
    for eintrag in &snapshot.backends {
        let name = Backend::name_normalisiert(&eintrag.backend);
        if gesehen.insert(name)
            && let Some(wert) = status.get_mut(name)
        {
            wert.clone_from(&eintrag.status);
        }
    }
    (
        status,
        KontingentQuelle::Snapshot {
            observed_at: snapshot.observed_at,
        },
    )
}

/// Kontingentstatus je Backend aus den juengsten `quota_observed`-Ereignissen im Ledger
/// (Vorschau `chain.route`, Entscheidung O9): rein lesend, ohne `Kontingente::laden`, ohne
/// Netz, ohne Schreiben. Je Backend zaehlt die Beobachtung mit dem groessten
/// `observed_at` (bei Gleichstand die mit der spaeteren Zeit); ihr Status folgt aus den
/// gespeicherten Werten ([`crate::kontingente::status_aus_beobachtung`]), weil das
/// Ereignis ihn nicht traegt. Ein Backend ohne Beobachtung bleibt `unknown`. Ohne Ledger
/// ist die Quelle `NichtAbgefragt`, mit Ledger `Ledger` (auch ohne Beobachtung).
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Kontingent-Beobachtungen nicht aus dem Ledger gelesen werden koennen.
pub fn kontingent_aus_ledger(
    ledger: Option<&SqliteLedger>,
) -> Result<(BTreeMap<String, String>, KontingentQuelle), String> {
    let Some(ledger) = ledger else {
        return Ok(kontingent_status(None));
    };
    let (mut status, _) = kontingent_status(None);
    let beobachtungen = ledger.quota_beobachtungen().map_err(|f| f.to_string())?;
    // Juengste Beobachtung je Backend: (observed_at, ts) -> Status. `ts` zaehlt als
    // Zeitpunkt, nicht als Text (`...00.1Z` ist aelter als `...00.12Z`); ein nicht
    // lesbarer Zeitstempel ist der aelteste.
    let mut juengste: BTreeMap<&str, (u64, Option<time::OffsetDateTime>, String)> = BTreeMap::new();
    for e in &beobachtungen {
        let Payload::QuotaObserved(q) = &e.payload else {
            continue;
        };
        let name = Backend::name_normalisiert(&q.backend);
        if !status.contains_key(name) {
            continue;
        }
        let neuer = (q.observed_at, konfig::parse_ts(&e.ts).ok());
        if juengste
            .get(name)
            .is_none_or(|(at, ts, _)| neuer >= (*at, *ts))
        {
            let wert =
                crate::kontingente::status_aus_beobachtung(name, q.kind, &q.values, q.observed_at);
            juengste.insert(name, (neuer.0, neuer.1, wert));
        }
    }
    for (name, (_, _, wert)) in juengste {
        if let Some(eintrag) = status.get_mut(name) {
            *eintrag = wert;
        }
    }
    Ok((status, KontingentQuelle::Ledger))
}

/// Vorgaben eines Aufrufs fuer die Vorschau (`chain route --explain`): wie bei
/// `chain run --route auto`, sonst bleibt der Kontext der Erklaerung beim Standard
/// (Zugriff `write`, keine Pins, kein Override, keine Grenzen, keine Budgets).
#[derive(Debug, Clone)]
pub struct Probelauf {
    /// `write` oder `exec`.
    pub zugriff: String,
    /// Feste Rollen (`--plan`, `--implement`, `--review`), mit dem Effort-Flag der Rolle.
    pub pins: [Option<Rolle>; 3],
    /// Effort-Override je Rolle.
    pub effort_override: [Option<String>; 3],
    /// Hoechste zulaessige Stufe.
    pub max_tier: Option<u8>,
    /// Freigegebene Eintraege, exakt `(backend, model)`.
    pub allow_escalation: Vec<(Backend, String)>,
    /// Budget in echtem Geld (Mikro-USD).
    pub budget_micro_usd: Option<u64>,
    /// Budget auf den API-Gegenwert (Mikro-USD).
    pub budget_equiv_micro_usd: Option<u64>,
}

impl Default for Probelauf {
    fn default() -> Self {
        Self {
            zugriff: "write".to_owned(),
            pins: [None, None, None],
            effort_override: [None, None, None],
            max_tier: None,
            allow_escalation: Vec::new(),
            budget_micro_usd: None,
            budget_equiv_micro_usd: None,
        }
    }
}

/// Roh eingegebene Vorgaben (CLI und Web), noch nicht gegen die Politik geprueft.
#[derive(Debug, Clone, Default)]
pub struct Vorgaben {
    /// `write` oder `exec`; `None` heisst `write`.
    pub zugriff: Option<String>,
    /// Feste Rollen.
    pub rollen: Ueberschreibung,
    /// Effort je Rolle (plan, implement, review).
    pub efforts: [Option<String>; 3],
    /// `--max-tier NAME|N`.
    pub max_tier: Option<String>,
    /// `--allow-escalation`, je Wert `MODELL` oder `BACKEND:MODELL`.
    pub allow_escalation: Vec<String>,
    /// Budget in Mikro-USD.
    pub budget_micro_usd: Option<u64>,
    /// Gegenwert-Budget in Mikro-USD.
    pub budget_equiv_micro_usd: Option<u64>,
}

/// Fehler einer Vorgabe: der Text ohne Flag-Praefix, das CLI-Flag (falls es eines gibt)
/// und der Feldname der Web-Schnittstelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VorgabeFehler {
    /// CLI-Flag, etwa `--max-tier`; `None` bei Fehlern, deren Text das Flag schon nennt.
    pub flag: Option<&'static str>,
    /// Feld der Web-Schnittstelle, etwa `max_tier` oder `roles.plan.effort`.
    pub feld: String,
    /// Meldung ohne Praefix.
    pub text: String,
}

impl VorgabeFehler {
    /// Meldung der CLI: `<flag>: <text>` bzw. nur der Text.
    #[must_use]
    pub fn cli_text(&self) -> String {
        match self.flag {
            Some(flag) => format!("{flag}: {}", self.text),
            None => self.text.clone(),
        }
    }
}

/// Das erste der Router-Flags `--max-tier`, `--allow-escalation`, `--budget-equiv-usd`,
/// das gesetzt ist, mit Meldung fuer `--route fixed`: die Flags gelten nur im Modus auto.
/// Gemeinsam fuer `chain run` und `POST /api/chains`.
#[must_use]
pub fn nur_mit_auto(
    max_tier: bool,
    allow_escalation: bool,
    budget_equiv: bool,
) -> Option<VorgabeFehler> {
    let (flag, feld) = if max_tier {
        ("--max-tier", "max_tier")
    } else if allow_escalation {
        ("--allow-escalation", "allow_escalation")
    } else if budget_equiv {
        ("--budget-equiv-usd", "budget_equiv_usd")
    } else {
        return None;
    };
    Some(VorgabeFehler {
        flag: None,
        feld: feld.to_owned(),
        text: format!(
            "{flag} gilt nur mit --route auto (im Modus fixed gibt es keinen Router); \
             lass die Angabe weg oder wähle --route auto"
        ),
    })
}

/// Parst `--max-tier NAME|N`: ein Stufenname der Politik oder die Nummer einer ihrer Stufen.
///
/// # Errors
///
/// Gibt einen [`VorgabeFehler`] zurueck, wenn `text` keine bekannte Stufe oder Stufennummer der Politik ist.
pub fn max_tier_parsen(politik: &Politik, text: &str) -> Result<u8, VorgabeFehler> {
    let fehler = |grund: String| VorgabeFehler {
        flag: Some("--max-tier"),
        feld: "max_tier".to_owned(),
        text: grund,
    };
    let stufen: Vec<String> = politik
        .stufen()
        .iter()
        .map(|s| format!("{} ({})", s.name, s.tier))
        .collect();
    let unbekannt = || {
        fehler(format!(
            "unbekannte Stufe {text:?} (erlaubt: {})",
            stufen.join(", ")
        ))
    };
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        let nummer: u8 = text.parse().map_err(|_| unbekannt())?;
        return politik
            .stufen()
            .iter()
            .any(|s| s.tier == nummer)
            .then_some(nummer)
            .ok_or_else(unbekannt);
    }
    politik.stufe_nach_name(text).ok_or_else(unbekannt)
}

/// Hoechstzahl der Werte von `--allow-escalation` (Schutz vor unsinnigen Eingaben).
const MAX_FREIGABEN: usize = 64;

/// Parst `--allow-escalation`: je Wert `MODELL` oder `BACKEND:MODELL`, ohne Effort.
/// Bedienfehler sind ein Modell, das in keiner Leiter steht, ein bloesses `MODELL` unter
/// mehr als einem Backend, ein Wert mit `@` und ein leerer Wert. Das Ergebnis sind exakte
/// `(backend, model)`-Paare ohne Doppelte, in der Reihenfolge der Eingabe. Ein Wert, dessen
/// Teil vor dem ersten `:` kein Backend ist (etwa `qwen3:8b`), gilt als ganzes Modell.
///
/// # Errors
///
/// Gibt einen [`VorgabeFehler`] zurueck bei zu vielen, leeren, mehrdeutigen, mit `@` versehenen oder unbekannten Modellen.
pub fn freigaben_parsen(
    politik: &Politik,
    werte: &[String],
) -> Result<Vec<(Backend, String)>, VorgabeFehler> {
    let fehler = |text: String| VorgabeFehler {
        flag: Some("--allow-escalation"),
        feld: "allow_escalation".to_owned(),
        text,
    };
    if werte.len() > MAX_FREIGABEN {
        return Err(fehler(format!("höchstens {MAX_FREIGABEN} Werte")));
    }
    let mut paare: Vec<(Backend, String)> = Vec::new();
    for wert in werte {
        if wert.is_empty() {
            return Err(fehler(
                "leerer Wert (erwartet MODELL oder BACKEND:MODELL)".to_owned(),
            ));
        }
        if wert.contains('@') {
            return Err(fehler(format!(
                "{wert:?}: ohne Effort angeben (kein „@“); die Freigabe gilt für das Modell"
            )));
        }
        let mit_backend = wert
            .split_once(':')
            .and_then(|(b, m)| Backend::parsen(Some(b)).ok().map(|b| (b, m)));
        let paar = match mit_backend {
            Some((backend, modell)) => {
                if modell.is_empty() || politik.stufe_von(backend, modell).is_none() {
                    return Err(fehler(format!(
                        "{wert:?}: das Modell steht bei {} in keiner Leiter der Politik",
                        backend.name()
                    )));
                }
                (backend, modell.to_owned())
            }
            None => match politik.backends_von_modell(wert).as_slice() {
                [] => {
                    return Err(fehler(format!(
                        "{wert:?}: das Modell steht in keiner Leiter der Politik"
                    )));
                }
                [backend] => (*backend, wert.clone()),
                mehrere => {
                    let namen: Vec<&str> = mehrere.iter().map(|b| b.name()).collect();
                    return Err(fehler(format!(
                        "{wert:?} ist mehrdeutig (Backends: {}); gib BACKEND:MODELL an",
                        namen.join(", ")
                    )));
                }
            },
        };
        if !paare.contains(&paar) {
            paare.push(paar);
        }
    }
    Ok(paare)
}

/// Prueft die Vorgaben eines Aufrufs wie der Kettenstart im Modus auto (feste Rollen nur
/// nach Klasse und codex mit exec, Effort je Backend, `--max-tier`, `--allow-escalation`)
/// und bildet den [`Probelauf`]. Gemeinsam fuer `chain route --explain` in CLI und Web.
///
/// # Errors
///
/// Gibt einen [`VorgabeFehler`] zurueck, wenn Zugriff, Rollen, Effort, `--max-tier` oder `--allow-escalation` ungueltig sind.
pub fn probelauf_pruefen(
    politik: &Politik,
    klasse: &str,
    vorgaben: &Vorgaben,
) -> Result<Probelauf, VorgabeFehler> {
    let zugriff = vorgaben
        .zugriff
        .clone()
        .unwrap_or_else(|| "write".to_owned());
    if !["write", "exec"].contains(&zugriff.as_str()) {
        return Err(VorgabeFehler {
            flag: Some("--access"),
            feld: "access".to_owned(),
            text: "erlaubt sind write und exec".to_owned(),
        });
    }
    pins_pruefen(klasse, &vorgaben.rollen, &zugriff).map_err(|text| VorgabeFehler {
        flag: None,
        feld: "roles".to_owned(),
        text,
    })?;
    let mut pins = [
        vorgaben.rollen.plan.clone(),
        vorgaben.rollen.implement.clone(),
        vorgaben.rollen.review.clone(),
    ];
    for ((pin, effort), (name, flag)) in pins.iter_mut().zip(&vorgaben.efforts).zip([
        ("plan", "--plan-effort"),
        ("implement", "--implement-effort"),
        ("review", "--review-effort"),
    ]) {
        if let (Some(stufe), Some(rolle)) = (effort, pin) {
            effort::pruefen(rolle.backend, stufe).map_err(|f| VorgabeFehler {
                flag: Some(flag),
                feld: format!("roles.{name}.effort"),
                text: f.to_string().trim_start_matches("run: ").to_owned(),
            })?;
            rolle.effort = Some(stufe.clone());
        }
    }
    let max_tier = match &vorgaben.max_tier {
        Some(text) => Some(max_tier_parsen(politik, text)?),
        None => None,
    };
    Ok(Probelauf {
        zugriff,
        pins,
        effort_override: vorgaben.efforts.clone(),
        max_tier,
        allow_escalation: freigaben_parsen(politik, &vorgaben.allow_escalation)?,
        budget_micro_usd: vorgaben.budget_micro_usd,
        budget_equiv_micro_usd: vorgaben.budget_equiv_micro_usd,
    })
}

/// Kontext der Erklaerung (`chain.route`): Zugriff, feste Rollen, Effort-Override, Grenzen
/// und Budgets aus `probe` (Standard: `write`, nichts gesetzt), Ausgaben 0. Klasse und
/// Datenklasse kommen aus `klasse`; ein unbekannter Name ist ein Fehler.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn `klasse` unbekannt ist.
pub fn erklaer_kontext<'a>(
    preise: &'a PreisTabelle,
    klasse: &str,
    merkmale: Merkmale,
    messung: (BTreeMap<String, Messwert>, MessQuelle),
    kontingente: (BTreeMap<String, String>, KontingentQuelle),
    probe: &Probelauf,
) -> Result<Kontext<'a>, String> {
    let datenklasse = konfig::klasse_parsen(klasse).map_err(|f| f.to_string())?;
    Ok(Kontext {
        klasse: klasse.to_owned(),
        datenklasse,
        zugriff: probe.zugriff.clone(),
        merkmale,
        preise,
        effort_stufen: effort::stufen_fuer,
        kontingente: kontingente.0,
        kontingent_quelle: kontingente.1,
        messwerte: messung.0,
        mess_quelle: messung.1,
        pins: probe.pins.clone(),
        effort_override: probe.effort_override.clone(),
        max_tier: probe.max_tier,
        allow_escalation: probe.allow_escalation.clone(),
        budget_micro_usd: probe.budget_micro_usd,
        budget_equiv_micro_usd: probe.budget_equiv_micro_usd,
        ausgaben: Ausgaben::default(),
        sperrliste: Vec::new(),
        modellinfo,
    })
}

/// Fester Router-Kontext einer Kette mit `--route auto` (Router-Spec, "Ausblick P4"):
/// Politik, Ordnermerkmale, Messwerte und Kontingente werden einmal vor dem Start
/// geholt; nach dem Plan kommen dessen Merkmale dazu, je Schritt die Ausgaben.
#[derive(Debug, Clone)]
pub struct KettenKontext {
    /// Geladene Politik.
    pub politik: Politik,
    /// `subscription`, `external` oder `local`.
    pub klasse: String,
    /// `write` oder `exec`.
    pub zugriff: String,
    /// Ordnermerkmale aus dem Basis-Baum, nach dem Plan auch dessen Merkmale.
    pub merkmale: Merkmale,
    /// Kontingentstatus je Backend und ihre Herkunft (Snapshot vor dem Start).
    pub kontingente: (BTreeMap<String, String>, KontingentQuelle),
    /// Messwerte und ihre Herkunft (einmal vor dem Start).
    pub messung: (BTreeMap<String, Messwert>, MessQuelle),
    /// Feste Rollen (`--plan`, `--implement`, `--review`).
    pub pins: [Option<Rolle>; 3],
    /// Effort-Override je Rolle.
    pub effort_override: [Option<String>; 3],
    /// Hoechste zulaessige Stufe (`--max-tier`).
    pub max_tier: Option<u8>,
    /// Freigegebene Eintraege fuer die Eskalation (`--allow-escalation`), exakt
    /// `(backend, model)`.
    pub allow_escalation: Vec<(Backend, String)>,
    /// Budget in echtem Geld (Mikro-USD).
    pub budget_micro_usd: Option<u64>,
    /// Budget auf den API-Gegenwert (Mikro-USD).
    pub budget_equiv_micro_usd: Option<u64>,
}

impl KettenKontext {
    /// Kontext einer Entscheidung mit den bisherigen Ausgaben der Kette.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn `self.klasse` unbekannt ist.
    pub fn kontext<'a>(
        &self,
        preise: &'a PreisTabelle,
        ausgaben: Ausgaben,
    ) -> Result<Kontext<'a>, String> {
        let datenklasse = konfig::klasse_parsen(&self.klasse).map_err(|f| f.to_string())?;
        Ok(Kontext {
            klasse: self.klasse.clone(),
            datenklasse,
            zugriff: self.zugriff.clone(),
            merkmale: self.merkmale,
            preise,
            effort_stufen: effort::stufen_fuer,
            kontingente: self.kontingente.0.clone(),
            kontingent_quelle: self.kontingente.1,
            messwerte: self.messung.0.clone(),
            mess_quelle: self.messung.1,
            pins: self.pins.clone(),
            effort_override: self.effort_override.clone(),
            max_tier: self.max_tier,
            allow_escalation: self.allow_escalation.clone(),
            budget_micro_usd: self.budget_micro_usd,
            budget_equiv_micro_usd: self.budget_equiv_micro_usd,
            ausgaben,
            sperrliste: Vec::new(),
            modellinfo,
        })
    }
}

/// Fehler der Erklaerung, nach dem Ort getrennt: CLI und Web bilden sie auf Exitcode
/// und Statuscode ab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErklaerFehler {
    /// Ungueltige Klasse (Bedienfehler).
    Klasse(String),
    /// Der Ordnerlauf ist gescheitert: Grenzen, Ein- und Ausgabe oder Git
    /// (Bedienfehler wie beim Kettenstart).
    Ordner(String),
    /// Lesefehler am Ledger beim Laden der Messwerte.
    Messwerte(String),
    /// Lesefehler am Ledger beim Lesen der Kontingent-Beobachtungen.
    Kontingente(String),
}

impl std::fmt::Display for ErklaerFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Klasse(t) | Self::Ordner(t) | Self::Messwerte(t) | Self::Kontingente(t)) = self;
        f.write_str(t)
    }
}

/// `chain.route`: die Erklaerung der Politik im Kontext, als JSON der Spec. Gemeinsame
/// Grundlage von `kalnor chain route --explain --json` und `GET /api/chains/route`.
/// Rein lesend: kein Ledger-Ereignis, keine Aenderung am Ledger, kein Lauf, keine Netzabfrage.
/// Die Kontingente kommen aus den juengsten `quota_observed`-Ereignissen des Ledgers
/// ([`kontingent_aus_ledger`], Quelle `ledger`; ohne Ledger `not_queried`). `probe` traegt
/// die Vorgaben eines Aufrufs (Probelauf des Routings).
///
/// # Errors
///
/// Gibt einen [`ErklaerFehler`] zurueck bei ungueltiger Klasse, fehlgeschlagenem Ordnerlauf oder Ledger-Lesefehler.
pub fn erklaerung(
    politik: &Politik,
    preise: &PreisTabelle,
    ledger: Option<&SqliteLedger>,
    cwd: Option<&Path>,
    klasse: &str,
    probe: &Probelauf,
) -> Result<Value, ErklaerFehler> {
    konfig::klasse_parsen(klasse).map_err(|f| ErklaerFehler::Klasse(f.to_string()))?;
    let merkmale = ordner_merkmale(cwd).map_err(|f| ErklaerFehler::Ordner(f.to_string()))?;
    let messung = messwerte(ledger, preise, politik).map_err(ErklaerFehler::Messwerte)?;
    let kontingente = kontingent_aus_ledger(ledger).map_err(ErklaerFehler::Kontingente)?;
    let kontext = erklaer_kontext(preise, klasse, merkmale, messung, kontingente, probe)
        .map_err(ErklaerFehler::Klasse)?;
    Ok(erklaeren(politik, &kontext))
}

/// Deutscher Text zu einem Filtercode (Filtertabelle der Spec) oder Blockgrund.
pub fn grund_text(code: &str) -> &str {
    match code {
        "not_target_tier" => "nicht auf der Zielstufe",
        "not_previous" => "nicht der bisherige Eintrag",
        "needs_allow_escalation" => "nur mit --allow-escalation",
        "not_auto" => "nicht automatisch wählbar",
        "above_max_tier" => "über --max-tier",
        "class_not_allowed" => "Klasse erlaubt das Backend nicht",
        "codex_exec" => "codex nie mit exec",
        "effort_unsupported" => "Backend kennt den Effort nicht",
        "same_backend_as_builder" => "gleiches Backend wie der Umsetzer",
        "below_builder_tier" => "unter der Stufe des Umsetzers",
        "pinned_reviewer_conflict" => "passt nicht zum festen Reviewer",
        "no_price" => "kein Preis",
        "quota_exhausted" => "Kontingent erschöpft",
        "quota_empty" => "Kontingent leer",
        "quota_low" => "Kontingent knapp",
        "no_reviewer" => "kein zulässiger Reviewer",
        "over_budget_usd" => "über dem Budget (USD)",
        "over_budget_equiv" => "über dem Gegenwert-Budget",
        "no_reviewer_in_budget" => "kein Reviewer im Budget",
        "no_candidate" => "kein geeigneter Eintrag",
        "top_tier" => "höchste Stufe erreicht",
        "unknown_cost_usd" => "bisherige Kosten (USD) unbekannt",
        "unknown_cost_equiv" => "bisheriger Gegenwert unbekannt",
        "previous_not_in_ladder" => "bisheriger Eintrag nicht in der Leiter",
        "not_same_tier" => "nicht auf derselben Stufe",
        "same_family_as_builder" => "gleiche Modellfamilie wie der Umsetzer",
        "backend_blocked" => "gesperrt (Ausfall in dieser Kette)",
        "not_configured" => "nicht konfiguriert (Schlüsselvariable nicht gesetzt)",
        "sidestep_requires_budget" => "Ausweichen vom Abo auf echtes Geld braucht --budget-usd",
        "context_too_small" => "Kontext nicht größer als beim gescheiterten Modell",
        "no_sidestep_candidate" => "kein Ersatz auf derselben Stufe",
        "pinned_no_sidestep" => "feste Rollen weichen nicht aus",
        "failover_off" => "Ausweichen ist in der Politik nicht eingerichtet",
        "no_sidestep_for_class" => "für diese Fehlerklasse kein Ausweichen",
        "max_sidesteps" => "Höchstzahl der Ausweichversuche erreicht",
        sonst => sonst,
    }
}

fn anlass_text(code: &str) -> &str {
    match code {
        "initial" => "erste Wahl",
        "plan_retry" => "Planer-Wiederholung",
        "escalation" => "Eskalation",
        "repeat" => "Wiederholung",
        "sidestep" => "Ausweichen",
        sonst => sonst,
    }
}

fn rueckfall_text(code: &str) -> &str {
    match code {
        "above_start_tier" => "über der Startstufe",
        "below_start_tier" => "unter der Startstufe",
        "same_tier" => "gleiche Stufe",
        sonst => sonst,
    }
}

fn grundlage_text(code: &str) -> &str {
    match code {
        "measured" => "gemessen",
        "unmeasured_start_order" => "Startordnung (ungemessen)",
        sonst => sonst,
    }
}

fn zahl_oder_strich(w: &Value) -> String {
    w.as_u64().map_or_else(|| "–".to_owned(), |n| n.to_string())
}

/// Deutsche Textausgabe der Erklaerung (`chain route --explain` ohne `--json`): Kopfzeile,
/// je Entscheidung eine Zeile und je Kandidat eine Zeile. Die Textform ist nicht
/// vertraglich, Tests pruefen das JSON. Fremder Text (IDs aus der Politik) wird fuer
/// das Terminal entschaerft.
#[must_use]
pub fn erklaerung_text(w: &Value) -> String {
    let mut z: Vec<String> = Vec::new();
    let quelle = match w["policy"]["source"].as_str() {
        Some("override") => "Override",
        _ => "eingebettet",
    };
    let sha = w["policy"]["sha256"].as_str().unwrap_or("");
    z.push(format!(
        "Router-Erklärung: Politik {quelle} ({}), Klasse {}, Zugriff {}",
        sha.chars().take(12).collect::<String>(),
        w["class"].as_str().unwrap_or("-"),
        w["access"].as_str().unwrap_or("-"),
    ));
    let f = &w["features"];
    z.push(format!(
        "Merkmale: Dateien {}, Bytes {}, Tickets {}, Kriterien {}, Schreibpfade {}",
        zahl_oder_strich(&f["repo_files"]),
        zahl_oder_strich(&f["repo_bytes"]),
        zahl_oder_strich(&f["tickets"]),
        zahl_oder_strich(&f["criteria"]),
        zahl_oder_strich(&f["write_paths"]),
    ));
    let kontingent = match w["quota"]["source"].as_str() {
        Some("snapshot") => "Snapshot",
        Some("ledger") => "Ledger (letzte Beobachtungen)",
        _ => "nicht abgefragt",
    };
    let m = &w["measurements"];
    let messung = match m["source"].as_str() {
        Some("no_ledger") => "kein Ledger".to_owned(),
        _ => format!(
            "{} Ketten (Fenster {}, gemessen ab {} Werten)",
            zahl_oder_strich(&m["chains"]),
            zahl_oder_strich(&m["last_chains"]),
            zahl_oder_strich(&m["min_samples"]),
        ),
    };
    z.push(format!("Kontingente: {kontingent}; Messwerte: {messung}"));
    if let Some(zeile) = vorgaben_zeile(w) {
        z.push(zeile);
    }
    if let Some(zeile) = failover_zeile(w) {
        z.push(zeile);
    }
    for (i, d) in w["decisions"].as_array().into_iter().flatten().enumerate() {
        z.push(String::new());
        z.push(entscheidung_zeile(i + 1, d));
        z.extend(kandidaten_zeilen(d));
    }
    z.iter()
        .map(|l| crate::terminal::terminal_sicher_zeile(l).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// Zeile mit den Ausfallregeln der Politik und den gesperrten Eintraegen; `None`, wenn die
/// Politik keinen Abschnitt `failover` hat und nichts gesperrt ist.
fn failover_zeile(w: &Value) -> Option<String> {
    let mut teile: Vec<String> = Vec::new();
    if let Some(f) = w["failover"].as_object() {
        let regeln: Vec<String> = f["rules"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, r)| r["then"].as_str() != Some("fail"))
            .map(|(k, r)| format!("{k}: {}", r["then"].as_str().unwrap_or("-")))
            .collect();
        teile.push(format!(
            "Ausfallregeln (höchstens {} Ausweichversuche, Wartegrenze {} ms; übrige Klassen enden): {}",
            zahl_oder_strich(&f["max_sidesteps"]),
            zahl_oder_strich(&f["max_wait_ms"]),
            regeln.join(", ")
        ));
    }
    let gesperrt: Vec<String> = w["blocklist"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            format!(
                "{}{} ({})",
                s["backend"].as_str().unwrap_or("-"),
                s["model"]
                    .as_str()
                    .map_or(String::new(), |m| format!(":{m}")),
                s["class"].as_str().unwrap_or("-")
            )
        })
        .collect();
    if !gesperrt.is_empty() {
        teile.push(format!("Gesperrt: {}", gesperrt.join(", ")));
    }
    (!teile.is_empty()).then(|| teile.join("; "))
}

/// Zeile mit den Vorgaben des Aufrufs (feste Rollen, Effort-Override, Grenzen, Budgets);
/// `None`, wenn nichts gesetzt ist.
fn vorgaben_zeile(w: &Value) -> Option<String> {
    let mut teile: Vec<String> = Vec::new();
    for (name, text) in [
        ("plan", "Planer"),
        ("implement", "Umsetzer"),
        ("review", "Reviewer"),
    ] {
        if let Some(rolle) = w["pins"][name].as_str() {
            teile.push(format!("{text} fest {rolle}"));
        }
        if let Some(effort) = w["effort_overrides"][name].as_str() {
            teile.push(format!("{text}-Effort {effort}"));
        }
    }
    let grenzen = &w["limits"];
    if let Some(stufe) = grenzen["max_tier"].as_u64() {
        teile.push(format!("Obergrenze Stufe {stufe}"));
    }
    let freigaben: Vec<&str> = grenzen["allow_escalation"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !freigaben.is_empty() {
        teile.push(format!("Freigaben {}", freigaben.join(", ")));
    }
    if let Some(mikro) = grenzen["budget_micro_usd"].as_u64() {
        teile.push(format!("Budget {}", usd(mikro, false)));
    }
    if let Some(mikro) = grenzen["budget_equiv_micro_usd"].as_u64() {
        teile.push(format!("Gegenwert-Budget {}", usd(mikro, false)));
    }
    (!teile.is_empty()).then(|| format!("Vorgaben: {}", teile.join("; ")))
}

fn entscheidung_zeile(nr: usize, d: &Value) -> String {
    let mut ort = d["step"].as_str().unwrap_or("-").to_owned();
    match (d["round"].as_u64(), d["attempt"].as_u64()) {
        (Some(runde), Some(versuch)) => {
            ort.push_str(&format!(" Runde {runde}, Versuch {versuch}"));
        }
        (None, Some(versuch)) => ort.push_str(&format!(" Versuch {versuch}")),
        _ => {}
    }
    let ergebnis = match d["outcome"].as_str() {
        Some(art @ ("chosen" | "pinned")) => {
            let c = &d["chosen"];
            let stufe = c["tier"]
                .as_u64()
                .map_or_else(|| "Stufe unbekannt".to_owned(), |t| format!("Stufe {t}"));
            let mut text = format!(
                "{} {} ({stufe})",
                if art == "pinned" { "fest" } else { "gewählt" },
                c["id"].as_str().unwrap_or("-")
            );
            if let Some(g) = d["basis"].as_str() {
                text.push_str(&format!(", Grundlage {}", grundlage_text(g)));
            }
            if let Some(r) = d["fallback"].as_str() {
                text.push_str(&format!(", Rückfall {}", rueckfall_text(r)));
                if let Some(u) = d["fallback_cause"].as_str() {
                    text.push_str(&format!(" ({})", grund_text(u)));
                }
            }
            text
        }
        _ => format!(
            "blockiert: {}",
            grund_text(d["blocked_reason"].as_str().unwrap_or("-"))
        ),
    };
    format!(
        "{nr}. {ort}, {}, Klasse {}: {ergebnis}",
        anlass_text(d["reason"].as_str().unwrap_or("-")),
        d["task_class"].as_str().unwrap_or("-"),
    )
}

fn kandidaten_zeilen(d: &Value) -> Vec<String> {
    let zeilen: Vec<Vec<String>> = d["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            vec![
                "   ".to_owned(),
                c["tier"]
                    .as_u64()
                    .map_or_else(|| "Stufe –".to_owned(), |t| format!("Stufe {t}")),
                c["id"].as_str().unwrap_or("-").to_owned(),
                c["rank"]
                    .as_u64()
                    .map_or_else(|| "Rang –".to_owned(), |r| format!("Rang {r}")),
                c["estimate_equiv_micro_usd"]
                    .as_u64()
                    .map_or_else(|| "–".to_owned(), |m| usd(m, false)),
                c["filtered"]
                    .as_str()
                    .map_or("geeignet", grund_text)
                    .to_owned(),
            ]
        })
        .collect();
    tabelle(&zeilen)
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use kalnor_ledger::SqliteLedger;
    use kalnor_ledger::preise::PreisTabelle;
    use serde_json::{Value, json};

    use super::*;
    use crate::kette::router::{
        Anfrage, Anlass, LeiterRolle, PolitikQuelle, RouterSchritt, waehle,
    };
    use crate::kontingente::BackendKontingent;

    #[test]
    fn fehlender_override_ergibt_den_standard() {
        let p = politik_aus_override(Ok(None)).unwrap();
        assert_eq!(p.quelle(), PolitikQuelle::Eingebettet);
    }

    #[test]
    fn gueltiger_override_ersetzt_den_standard() {
        let mut wert: serde_json::Value =
            serde_json::from_str(konfig::router_eingebettet()).unwrap();
        wert["ladders"]["plan"]["small"]["start_tier"] = serde_json::json!(1);
        let p = politik_aus_override(Ok(Some(wert.to_string()))).unwrap();
        assert_eq!(p.quelle(), PolitikQuelle::Override);
        assert_eq!(p.leiter(LeiterRolle::Plan, "small").unwrap().start_tier, 1);
    }

    #[test]
    fn ungueltiger_override_ist_ein_fehler_ohne_rueckfall() {
        for text in ["{nicht json", "{}", r#"{"version": 2}"#] {
            let fehler = politik_aus_override(Ok(Some(text.to_owned()))).unwrap_err();
            assert!(fehler.starts_with("router.v1.json: "), "{fehler}");
        }
    }

    #[test]
    fn unlesbarer_override_ist_ein_fehler_ohne_rueckfall() {
        let fehler =
            politik_aus_override(Err(Error::new(ErrorKind::PermissionDenied, "verweigert")))
                .unwrap_err();
        assert!(fehler.starts_with("router.v1.json: "), "{fehler}");
        assert!(fehler.contains("nicht lesbar"), "{fehler}");
    }

    #[test]
    fn override_aus_dem_konfigurationsordner_wird_gelesen_und_geprueft() {
        // Dateipfad bis zur Politik, ohne Umgebungsvariablen: Text aus einer echten Datei.
        let temp = tempfile::tempdir().unwrap();
        let datei = temp.path().join("router.v1.json");
        std::fs::write(&datei, "{}").unwrap();
        let text = std::fs::read_to_string(&datei).unwrap();
        assert!(politik_aus_override(Ok(Some(text))).is_err());
        std::fs::write(&datei, konfig::router_eingebettet()).unwrap();
        let text = std::fs::read_to_string(&datei).unwrap();
        assert_eq!(
            politik_aus_override(Ok(Some(text))).unwrap().quelle(),
            PolitikQuelle::Override
        );
    }

    fn eintrag(backend: &str, status: &str) -> BackendKontingent {
        BackendKontingent {
            backend: backend.to_owned(),
            status: status.to_owned(),
            kind: "test".to_owned(),
            values: Value::Null,
            source: "test".to_owned(),
            observed_at: None,
            age_seconds: None,
            error: None,
        }
    }

    fn preise() -> &'static PreisTabelle {
        PreisTabelle::eingebettet().expect("Preistabelle")
    }

    fn politik_mit_block_status(status: &[&str]) -> Politik {
        let mut wert: Value = serde_json::from_str(konfig::router_eingebettet()).unwrap();
        wert["quota"]["block_status"] = json!(status);
        Politik::laden(&wert.to_string()).unwrap()
    }

    /// Entscheidung `implement`, `initial`, Arbeitsklasse `routine`, mit dem Status des Snapshots.
    fn umsetzer_luna_gefiltert(
        politik: &Politik,
        snapshot: &KontingenteSnapshot,
    ) -> Option<String> {
        let kontext = erklaer_kontext(
            preise(),
            "subscription",
            Merkmale::default(),
            (BTreeMap::new(), MessQuelle::KeinLedger),
            kontingent_status(Some(snapshot)),
            &Probelauf::default(),
        )
        .unwrap();
        let anfrage = Anfrage {
            schritt: RouterSchritt::Implement,
            versuch: 1,
            runde: None,
            anlass: Anlass::Initial,
            umsetzer: None,
            klasse_erzwungen: Some("routine".to_owned()),
        };
        let entscheidung = waehle(politik, &kontext, &anfrage).unwrap();
        let luna = entscheidung
            .kandidaten()
            .iter()
            .find(|k| k.id() == "codex:gpt-6-luna")
            .expect("Luna ist Kandidat");
        luna.gefiltert().map(str::to_owned)
    }

    #[test]
    fn kontingent_status_bildet_den_snapshot_ab() {
        let snapshot = KontingenteSnapshot {
            observed_at: 1_700_000_000,
            backends: vec![
                eintrag("claude", "ok"),
                eintrag("claude", "exhausted"),
                eintrag("codex", "empty"),
                eintrag("lokal", "low"),
                eintrag("unbekannt", "exhausted"),
            ],
            services: Vec::new(),
            hinweise: Vec::new(),
        };
        let (status, quelle) = kontingent_status(Some(&snapshot));
        assert_eq!(
            quelle,
            KontingentQuelle::Snapshot {
                observed_at: 1_700_000_000
            }
        );
        // Der erste Eintrag je Backend zaehlt, `lokal` wird zu `local`,
        // ein fehlendes Backend ist `unknown`, fremde Namen werden ignoriert.
        assert_eq!(status["claude"], "ok");
        assert_eq!(status["codex"], "empty");
        assert_eq!(status["agy"], "unknown");
        assert_eq!(status["local"], "low");
        assert_eq!(status["deepseek"], "unknown");
        assert_eq!(status["kimi"], "unknown");
        assert_eq!(status.len(), 6);
    }

    #[test]
    fn kontingent_status_ohne_snapshot_ist_nicht_abgefragt_und_unknown() {
        let (status, quelle) = kontingent_status(None);
        assert_eq!(quelle, KontingentQuelle::NichtAbgefragt);
        assert_eq!(status.len(), 6);
        assert!(status.values().all(|w| w == "unknown"), "{status:?}");
    }

    #[test]
    fn low_filtert_nicht_nach_standard_und_mit_block_status_als_quota_low() {
        let snapshot = KontingenteSnapshot {
            observed_at: 1,
            backends: vec![eintrag("codex", "low")],
            services: Vec::new(),
            hinweise: Vec::new(),
        };
        let standard = Politik::standard().unwrap();
        assert_eq!(umsetzer_luna_gefiltert(&standard, &snapshot), None);
        let streng = politik_mit_block_status(&["exhausted", "empty", "low"]);
        assert_eq!(
            umsetzer_luna_gefiltert(&streng, &snapshot).as_deref(),
            Some("quota_low")
        );
        // Erschoepft sperrt nach Standard, `unknown` nie.
        let erschoepft = KontingenteSnapshot {
            observed_at: 1,
            backends: vec![eintrag("codex", "exhausted")],
            services: Vec::new(),
            hinweise: Vec::new(),
        };
        assert_eq!(
            umsetzer_luna_gefiltert(&standard, &erschoepft).as_deref(),
            Some("quota_exhausted")
        );
        let unbekannt = KontingenteSnapshot {
            observed_at: 1,
            backends: vec![eintrag("codex", "unknown")],
            services: Vec::new(),
            hinweise: Vec::new(),
        };
        assert_eq!(umsetzer_luna_gefiltert(&streng, &unbekannt), None);
    }

    #[test]
    fn ordner_merkmale_zaehlen_ohne_inhalt_und_ohne_cwd_unbekannt() {
        assert_eq!(ordner_merkmale(None).unwrap(), Merkmale::default());
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("a.txt"), "12345").unwrap();
        std::fs::create_dir(temp.path().join("src")).unwrap();
        std::fs::write(temp.path().join("src/b.rs"), "fn b() {}\n").unwrap();
        let merkmale = ordner_merkmale(Some(temp.path())).unwrap();
        assert_eq!(merkmale.repo_files, Some(2));
        assert_eq!(merkmale.repo_bytes, Some(5 + 10));
        assert_eq!(merkmale.tickets, None);
        assert!(ordner_merkmale(Some(&temp.path().join("fehlt"))).is_err());
    }

    #[test]
    fn messwerte_ohne_ledger_und_mit_leerem_ledger() {
        let politik = Politik::standard().unwrap();
        let (karte, quelle) = messwerte(None, preise(), &politik).unwrap();
        assert!(karte.is_empty());
        assert_eq!(quelle, MessQuelle::KeinLedger);
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        let (karte, quelle) = messwerte(Some(&ledger), preise(), &politik).unwrap();
        assert!(karte.is_empty());
        assert_eq!(quelle, MessQuelle::Kettenbericht { ketten: 0 });
    }

    #[test]
    fn erklaerung_ohne_ledger_und_ordner_zeigt_unbekannte_merkmale() {
        let politik = Politik::standard().unwrap();
        let w = erklaerung(
            &politik,
            preise(),
            None,
            None,
            "subscription",
            &Probelauf::default(),
        )
        .unwrap();
        assert_eq!(w["policy"]["source"], "embedded");
        assert_eq!(w["policy"]["sha256"], politik.sha256());
        assert_eq!(w["features"]["repo_files"], Value::Null);
        assert_eq!(w["measurements"]["source"], "no_ledger");
        assert_eq!(w["quota"]["source"], "not_queried");
        // Ohne Merkmale gilt `when_unknown`: Planer `large`, Arbeit `hard`.
        assert_eq!(w["decisions"][0]["task_class"], "large");
        assert_eq!(w["decisions"][0]["task_class_source"], "unknown_default");
        assert_eq!(
            erklaerung(
                &politik,
                preise(),
                None,
                None,
                "geheim",
                &Probelauf::default()
            ),
            Err(ErklaerFehler::Klasse(
                "unbekannte Vertraulichkeitsklasse: geheim".to_owned()
            ))
        );
        let fehlt = std::path::Path::new("/nicht/vorhanden/kalnor-probe");
        assert!(matches!(
            erklaerung(
                &politik,
                preise(),
                None,
                Some(fehlt),
                "subscription",
                &Probelauf::default()
            ),
            Err(ErklaerFehler::Ordner(_))
        ));
    }

    #[test]
    fn jeder_filtercode_der_spec_hat_einen_deutschen_text() {
        let codes = [
            "not_target_tier",
            "not_previous",
            "needs_allow_escalation",
            "not_auto",
            "above_max_tier",
            "class_not_allowed",
            "codex_exec",
            "effort_unsupported",
            "same_backend_as_builder",
            "below_builder_tier",
            "pinned_reviewer_conflict",
            "no_price",
            "quota_exhausted",
            "quota_empty",
            "quota_low",
            "no_reviewer",
            "over_budget_usd",
            "over_budget_equiv",
            "no_reviewer_in_budget",
            "no_candidate",
            "top_tier",
            "unknown_cost_usd",
            "unknown_cost_equiv",
            "previous_not_in_ladder",
        ];
        for code in codes {
            assert_ne!(grund_text(code), code, "{code} ohne Text");
        }
        // Die Web-Ansicht fuehrt dieselben Codes (siehe Test in tests/web.rs).
    }

    #[test]
    fn textausgabe_nennt_kopf_entscheidungen_und_kandidaten() {
        let politik = Politik::standard().unwrap();
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("a.txt"), "x").unwrap();
        let w = erklaerung(
            &politik,
            preise(),
            None,
            Some(temp.path()),
            "subscription",
            &Probelauf::default(),
        )
        .unwrap();
        let text = erklaerung_text(&w);
        assert!(
            text.starts_with("Router-Erklärung: Politik eingebettet ("),
            "{text}"
        );
        assert!(text.contains(&politik.sha256()[..12]));
        assert!(text.contains("Dateien 1, Bytes 1"), "{text}");
        assert!(text.contains("Messwerte: kein Ledger"), "{text}");
        assert!(
            text.contains("1. plan Versuch 1, erste Wahl, Klasse small: gewählt claude:claude-sonnet-5-5 (Stufe 2)"),
            "{text}"
        );
        assert!(text.contains("Klasse erlaubt das Backend nicht"), "{text}");
        assert!(
            text.contains("blockiert: kein zulässiger Reviewer"),
            "{text}"
        );
    }

    #[test]
    fn textausgabe_entschaerft_steuerzeichen_aus_fremdem_text() {
        let w = json!({
            "policy": {"source": "override", "sha256": "ab".repeat(32)},
            "class": "subscription",
            "access": "write",
            "features": {},
            "quota": {"source": "not_queried"},
            "measurements": {"source": "no_ledger"},
            "decisions": [{
                "step": "implement", "attempt": 1, "round": null, "reason": "initial",
                "task_class": "routine", "outcome": "chosen",
                "chosen": {"id": "codex:x\u{1b}[31m\nfalsche Zeile", "tier": 1},
                "basis": null, "fallback": null, "fallback_cause": null,
                "candidates": [{"id": "codex:y\u{1b}]0;titel\u{7}", "tier": 1, "rank": 1,
                    "estimate_equiv_micro_usd": 1000, "filtered": null}]
            }]
        });
        let text = erklaerung_text(&w);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\u{7}'), "{text:?}");
        assert_eq!(text.lines().filter(|z| z.starts_with("falsche")).count(), 0);
        assert!(text.contains("Politik Override ("), "{text}");
    }

    // --- P5: Kontingente aus dem Ledger, Flags -----------------------------

    fn beobachtung(
        ledger: &SqliteLedger,
        backend: &str,
        art: kalnor_protocol::ereignis::QuotaArt,
        values: Value,
        observed_at: u64,
    ) {
        beobachtung_ts(
            ledger,
            backend,
            art,
            values,
            observed_at,
            "2026-11-14T10:00:00Z",
        );
    }

    fn beobachtung_ts(
        ledger: &SqliteLedger,
        backend: &str,
        art: kalnor_protocol::ereignis::QuotaArt,
        values: Value,
        observed_at: u64,
        ts: &str,
    ) {
        use kalnor_ledger::EventStore;
        let ereignis = kalnor_protocol::NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: "kalnor-quota".to_owned(),
            payload: Payload::QuotaObserved(kalnor_protocol::ereignis::QuotaBeobachtet {
                backend: backend.to_owned(),
                kind: art,
                values,
                source: "test".to_owned(),
                observed_at,
            }),
        };
        ledger
            .anhaengen(&kalnor_protocol::RunId::neu().unwrap(), &ereignis)
            .unwrap();
    }

    fn jetzt() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn kontingente_aus_dem_ledger_ohne_ledger_und_ohne_beobachtung() {
        use kalnor_protocol::ereignis::QuotaArt;
        let (status, quelle) = kontingent_aus_ledger(None).unwrap();
        assert_eq!(quelle, KontingentQuelle::NichtAbgefragt);
        assert!(status.values().all(|w| w == "unknown"), "{status:?}");
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        let (status, quelle) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(quelle, KontingentQuelle::Ledger);
        assert_eq!(status.len(), 6);
        assert!(status.values().all(|w| w == "unknown"), "{status:?}");
        // Ein Backend mit Beobachtung, die anderen bleiben unknown; fremde Namen zaehlen nicht.
        beobachtung(
            &ledger,
            "deepseek",
            QuotaArt::Balance,
            json!({"is_available": false}),
            5,
        );
        beobachtung(
            &ledger,
            "unbekannt",
            QuotaArt::Window,
            json!({"primary": {"used_per_mille": 1000}}),
            5,
        );
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["deepseek"], "empty");
        assert_eq!(status["codex"], "unknown");
        assert_eq!(status.len(), 6);
    }

    #[test]
    fn kontingente_aus_dem_ledger_nehmen_die_juengste_beobachtung_je_backend() {
        use kalnor_protocol::ereignis::QuotaArt;
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        let voll = json!({"currency": "USD", "available_balance": 5_000_000});
        let leer = json!({"currency": "USD", "available_balance": 0});
        // Die juengere Beobachtung steht zuerst im Ledger: sie gewinnt trotzdem.
        beobachtung(&ledger, "kimi", QuotaArt::Balance, leer, 200);
        beobachtung(&ledger, "kimi", QuotaArt::Balance, voll.clone(), 100);
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["kimi"], "empty");
        beobachtung(&ledger, "kimi", QuotaArt::Balance, voll, 300);
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["kimi"], "ok");
    }

    #[test]
    fn kontingente_aus_dem_ledger_vergleichen_bei_gleichstand_den_zeitpunkt() {
        use kalnor_protocol::ereignis::QuotaArt;
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        let voll = json!({"currency": "USD", "available_balance": 5_000_000});
        let leer = json!({"currency": "USD", "available_balance": 0});
        // Gleiches observed_at; als Text ist `...00.1Z` groesser als `...00.12Z`, als
        // Zeitpunkt aber aelter: die juengere Beobachtung (leer) muss gewinnen, in
        // beiden Einfuegereihenfolgen.
        let alt = "2026-11-14T10:00:00.1Z";
        let jung = "2026-11-14T10:00:00.12Z";
        beobachtung_ts(&ledger, "kimi", QuotaArt::Balance, leer, 100, jung);
        beobachtung_ts(&ledger, "kimi", QuotaArt::Balance, voll.clone(), 100, alt);
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["kimi"], "empty");
        beobachtung_ts(
            &ledger,
            "deepseek",
            QuotaArt::Balance,
            json!({"is_available": true}),
            100,
            alt,
        );
        beobachtung_ts(
            &ledger,
            "deepseek",
            QuotaArt::Balance,
            json!({"is_available": false}),
            100,
            jung,
        );
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["deepseek"], "empty");
    }

    #[test]
    fn kontingente_aus_dem_ledger_werten_fenster_wie_die_abfrage() {
        use kalnor_protocol::ereignis::QuotaArt;
        let jetzt = jetzt();
        let temp = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(temp.path().join("ledger.sqlite")).unwrap();
        // codex: volles Fenster bis zum Reset erschoepft; claude: abgewiesenes Fenster
        // ohne Reset zaehlt hoechstens 5 h; lokal: nur erreichbar ist ok.
        beobachtung(
            &ledger,
            "codex",
            QuotaArt::Window,
            json!({"primary": {"used_per_mille": 1000, "resets_at": jetzt + 600}}),
            jetzt,
        );
        beobachtung(
            &ledger,
            "claude",
            QuotaArt::Window,
            json!({"windows": [{"window": "five_hour", "status": "rejected", "utilization": 1000,
                                "resets_at": "unknown", "observed_at": jetzt}]}),
            jetzt,
        );
        beobachtung(
            &ledger,
            "lokal",
            QuotaArt::Window,
            json!({"reachable": true}),
            jetzt,
        );
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["codex"], "exhausted");
        assert_eq!(status["claude"], "exhausted");
        assert_eq!(status["local"], "ok", "lokal wird zu local");
        // Veraltet: Reset verstrichen bzw. Meldung ohne Reset mehr als 5 h her.
        beobachtung(
            &ledger,
            "codex",
            QuotaArt::Window,
            json!({"primary": {"used_per_mille": 1000, "resets_at": jetzt - 10}}),
            jetzt + 1,
        );
        beobachtung(
            &ledger,
            "claude",
            QuotaArt::Window,
            json!({"windows": [{"window": "five_hour", "status": "rejected", "utilization": 500,
                                "resets_at": "unknown", "observed_at": jetzt - 6 * 3600}]}),
            jetzt + 1,
        );
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["codex"], "ok");
        assert_eq!(status["claude"], "ok");
        // Eine fehlgeschlagene Abfrage steht ohne Werte im Ledger: unknown, nie ok.
        beobachtung(&ledger, "codex", QuotaArt::Window, json!({}), jetzt + 2);
        beobachtung(
            &ledger,
            "local",
            QuotaArt::Window,
            json!({"reachable": false}),
            jetzt + 2,
        );
        let (status, _) = kontingent_aus_ledger(Some(&ledger)).unwrap();
        assert_eq!(status["codex"], "unknown");
        assert_eq!(status["local"], "unknown");
    }

    #[test]
    fn max_tier_nimmt_stufenname_oder_nummer_der_politik() {
        let politik = Politik::standard().unwrap();
        assert_eq!(max_tier_parsen(&politik, "light").unwrap(), 1);
        assert_eq!(max_tier_parsen(&politik, "frontier").unwrap(), 4);
        assert_eq!(max_tier_parsen(&politik, "2").unwrap(), 2);
        for schlecht in ["", "Light", "0", "5", "999", "-1", "2.0", "standard "] {
            let f = max_tier_parsen(&politik, schlecht).unwrap_err();
            assert_eq!(f.feld, "max_tier");
            assert!(
                f.cli_text().starts_with("--max-tier: unbekannte Stufe"),
                "{f:?}"
            );
            assert!(
                f.text.contains("light (1)") && f.text.contains("frontier (4)"),
                "{f:?}"
            );
        }
    }

    #[test]
    fn freigaben_nehmen_modell_oder_backend_modell_und_lehnen_den_rest_ab() {
        let politik = Politik::standard().unwrap();
        let werte = |w: &[&str]| w.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        let ok = freigaben_parsen(
            &politik,
            &werte(&["claude-fable-5-1", "codex:gpt-6.1-sol", "claude-fable-5-1"]),
        )
        .unwrap();
        assert_eq!(
            ok,
            vec![
                (Backend::Claude, "claude-fable-5-1".to_owned()),
                (Backend::Codex, "gpt-6.1-sol".to_owned()),
            ],
            "ohne Doppelte, in der Reihenfolge der Eingabe"
        );
        assert!(freigaben_parsen(&politik, &[]).unwrap().is_empty());
        for (schlecht, teil) in [
            ("gibt-es-nicht", "keiner Leiter"),
            ("claude:gpt-6.1-sol", "keiner Leiter"),
            ("claude:", "keiner Leiter"),
            ("claude-fable-5-1@high", "kein „@“"),
            ("claude:claude-fable-5-1@high", "kein „@“"),
            ("", "leerer Wert"),
        ] {
            let f = freigaben_parsen(&politik, &werte(&[schlecht])).unwrap_err();
            assert_eq!(f.feld, "allow_escalation");
            assert!(f.text.contains(teil), "{schlecht}: {f:?}");
            assert!(f.cli_text().starts_with("--allow-escalation: "));
        }
        let viele: Vec<String> = (0..=MAX_FREIGABEN).map(|i| format!("m{i}")).collect();
        assert!(freigaben_parsen(&politik, &viele).is_err());
    }

    #[test]
    fn mehrdeutiges_modell_verlangt_backend_modell() {
        // Dasselbe Modell unter zwei Backends (gleiche Stufe, C4): bloss ist mehrdeutig.
        let mut wert: Value = serde_json::from_str(konfig::router_eingebettet()).unwrap();
        let mut zweites = wert["ladders"]["implement"]["routine"]["entries"][0].clone();
        zweites["backend"] = json!("kimi");
        zweites["rank"] = json!(99);
        let model = zweites["model"].as_str().unwrap().to_owned();
        wert["ladders"]["implement"]["routine"]["entries"]
            .as_array_mut()
            .unwrap()
            .push(zweites);
        let politik = Politik::laden(&wert.to_string()).unwrap();
        let f = freigaben_parsen(&politik, std::slice::from_ref(&model)).unwrap_err();
        assert!(
            f.text.contains("mehrdeutig") && f.text.contains("kimi"),
            "{f:?}"
        );
        let ok = freigaben_parsen(&politik, &[format!("kimi:{model}")]).unwrap();
        assert_eq!(ok, vec![(Backend::anbieter("kimi").unwrap(), model)]);
    }

    #[test]
    fn flags_gelten_nur_mit_auto() {
        assert!(nur_mit_auto(false, false, false).is_none());
        for (a, b, c, flag, feld) in [
            (true, false, false, "--max-tier", "max_tier"),
            (false, true, false, "--allow-escalation", "allow_escalation"),
            (false, false, true, "--budget-equiv-usd", "budget_equiv_usd"),
        ] {
            let f = nur_mit_auto(a, b, c).unwrap();
            assert_eq!(f.feld, feld);
            assert!(
                f.text.starts_with(flag) && f.text.contains("--route auto"),
                "{f:?}"
            );
        }
    }

    #[test]
    fn probelauf_prueft_wie_der_kettenstart_im_modus_auto() {
        let politik = Politik::standard().unwrap();
        let ok = probelauf_pruefen(
            &politik,
            "subscription",
            &Vorgaben {
                max_tier: Some("standard".to_owned()),
                allow_escalation: vec!["claude-fable-5-1".to_owned()],
                rollen: Ueberschreibung {
                    implement: Some(Rolle::parsen("claude:claude-sonnet-5-5").unwrap()),
                    ..Ueberschreibung::default()
                },
                efforts: [None, Some("high".to_owned()), None],
                budget_micro_usd: Some(7),
                budget_equiv_micro_usd: Some(9),
                ..Vorgaben::default()
            },
        )
        .unwrap();
        assert_eq!(ok.max_tier, Some(2));
        assert_eq!(ok.zugriff, "write");
        assert_eq!(ok.allow_escalation.len(), 1);
        assert_eq!(ok.pins[1].as_ref().unwrap().effort.as_deref(), Some("high"));
        assert_eq!(ok.effort_override[1].as_deref(), Some("high"));
        assert_eq!(
            (ok.budget_micro_usd, ok.budget_equiv_micro_usd),
            (Some(7), Some(9))
        );
        let fehler =
            |klasse: &str, v: Vorgaben| probelauf_pruefen(&politik, klasse, &v).unwrap_err();
        // Klasse: deepseek ist in subscription nicht zulaessig; codex nie mit exec; Zugriff.
        let f = fehler(
            "subscription",
            Vorgaben {
                rollen: Ueberschreibung {
                    plan: Some(Rolle::parsen("deepseek:deepseek-flash").unwrap()),
                    ..Ueberschreibung::default()
                },
                ..Vorgaben::default()
            },
        );
        assert_eq!(f.feld, "roles");
        // codex mit exec ist in Ketten zulaessig (Befehle ohne Netz).
        let ok_exec = probelauf_pruefen(
            &politik,
            "subscription",
            &Vorgaben {
                zugriff: Some("exec".to_owned()),
                rollen: Ueberschreibung {
                    implement: Some(Rolle::parsen("codex:gpt-6-luna").unwrap()),
                    ..Ueberschreibung::default()
                },
                ..Vorgaben::default()
            },
        )
        .unwrap();
        assert_eq!(ok_exec.zugriff, "exec");
        let f = fehler(
            "subscription",
            Vorgaben {
                zugriff: Some("admin".to_owned()),
                ..Vorgaben::default()
            },
        );
        assert_eq!(f.feld, "access");
        // Effort einer festen Rolle gegen ihr Backend (codex kennt kein `max`).
        let f = fehler(
            "subscription",
            Vorgaben {
                rollen: Ueberschreibung {
                    review: Some(Rolle::parsen("codex:gpt-6.1-sol").unwrap()),
                    ..Ueberschreibung::default()
                },
                efforts: [None, None, Some("max".to_owned())],
                ..Vorgaben::default()
            },
        );
        assert_eq!(f.feld, "roles.review.effort");
        assert_eq!(f.flag, Some("--review-effort"));
    }

    #[test]
    fn erklaerung_mit_vorgaben_zeigt_sie_in_limits_pins_und_text() {
        let politik = Politik::standard().unwrap();
        let probe = probelauf_pruefen(
            &politik,
            "subscription",
            &Vorgaben {
                max_tier: Some("light".to_owned()),
                allow_escalation: vec!["codex:gpt-6.1-sol".to_owned()],
                rollen: Ueberschreibung {
                    plan: Some(Rolle::parsen("claude:claude-sonnet-5-5").unwrap()),
                    ..Ueberschreibung::default()
                },
                budget_equiv_micro_usd: Some(500_000),
                ..Vorgaben::default()
            },
        )
        .unwrap();
        let w = erklaerung(&politik, preise(), None, None, "subscription", &probe).unwrap();
        assert_eq!(w["limits"]["max_tier"], 1);
        assert_eq!(
            w["limits"]["allow_escalation"],
            json!(["codex:gpt-6.1-sol"])
        );
        assert_eq!(w["limits"]["budget_equiv_micro_usd"], 500_000);
        assert_eq!(w["pins"]["plan"], "claude:claude-sonnet-5-5");
        let text = erklaerung_text(&w);
        assert!(text.contains("Vorgaben: Planer fest claude:claude-sonnet-5-5; Obergrenze Stufe 1; Freigaben codex:gpt-6.1-sol; Gegenwert-Budget"), "{text}");
        // Ohne Vorgaben keine Zeile.
        let leer = erklaerung(
            &politik,
            preise(),
            None,
            None,
            "subscription",
            &Probelauf::default(),
        )
        .unwrap();
        assert!(!erklaerung_text(&leer).contains("Vorgaben:"));
    }
}
