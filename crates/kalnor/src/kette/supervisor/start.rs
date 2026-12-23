//! Router-Vorlauf, Kontingent-/Startpruefung, Sperrverwaltung und Abbruch-Waechter.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kalnor_ledger::SqliteLedger;
use kalnor_ledger::preise::PreisTabelle;
use kalnor_lifecycle::Ablaeufe;
use kalnor_protocol::ereignis::KettenSchritt;
use kalnor_protocol::{FehlerKlasse, LaufFehler, RunId, Wert};
use kalnor_runner::Abbruch;

use crate::befehle::Daten;
use crate::fehler::Fehler;
use crate::kette::dateien::abbruch_angefordert;
use crate::kette::rollen::{Rolle, Rollen};
use crate::kette::router::{
    Anfrage, Anlass, Ausgaben, Entscheidung as RouterEntscheidung, Ergebnis as RouterErgebnis,
    KontingentQuelle, Merkmale, RouterSchritt, Sperre, Wahl, waehle,
};
use crate::kette::router_kontext::{self, KettenKontext, grund_text};

use super::*;

/// Modus auto, vor der Reservierung: Politik laden, Messwerte und Kontingent-Snapshot
/// einmal holen (Router-Spec "Ausblick P4"). Jeder Fehler ist ein Startfehler.
pub(super) fn router_vorlauf(
    daten: &Daten,
    optionen: &Optionen,
    pins: [Option<Rolle>; 3],
    preise: &PreisTabelle,
) -> Result<KettenKontext, Fehler> {
    let politik = router_kontext::politik_laden().map_err(bedienung)?;
    let messung = router_kontext::messwerte(Some(daten.ledger.as_ref()), preise, &politik)
        .map_err(|f| bedienung(format!("Messwerte für den Router nicht lesbar: {f}")))?;
    let kontingente = kontingente_vor_start(&daten.wurzel).map_err(bedienung)?;
    Ok(KettenKontext {
        politik,
        klasse: optionen.klasse.clone(),
        zugriff: optionen.zugriff.clone(),
        merkmale: Merkmale::default(),
        kontingente,
        messung,
        pins,
        effort_override: optionen.efforts.clone(),
        max_tier: optionen.max_tier,
        allow_escalation: optionen.allow_escalation.clone(),
        budget_micro_usd: optionen.budget_micro_usd,
        budget_equiv_micro_usd: optionen.budget_equiv_micro_usd,
    })
}

/// Zulaessige Kontingentstatus (Vertrag `chain_started.router.quota_status`).
pub(super) const KONTINGENT_STATUS: [&str; 5] = ["ok", "low", "empty", "exhausted", "unknown"];

/// Kontingent-Snapshot einmal vor dem Kettenstart (Entscheidung O8): ueber
/// `Kontingente::laden(false)`, das je Backend `quota_observed` schreibt und bis 10 s je
/// Anbieter abfragt. Testhaken (nur mit `debug_assertions`):
/// `KALNOR_CHAIN_TEST_QUOTA` mit einem JSON-Objekt `{"<backend>": "<status>"}` ersetzt
/// die Abfrage (keine Netzabfrage, kein `codex app-server` in Tests).
pub(super) fn kontingente_vor_start(
    daten: &Path,
) -> Result<(BTreeMap<String, String>, KontingentQuelle), String> {
    if cfg!(debug_assertions)
        && let Ok(text) = std::env::var("KALNOR_CHAIN_TEST_QUOTA")
    {
        let vorgabe: BTreeMap<String, String> = serde_json::from_str(&text)
            .map_err(|f| format!("KALNOR_CHAIN_TEST_QUOTA: kein JSON-Objekt: {f}"))?;
        let (mut status, _) = router_kontext::kontingent_status(None);
        for (backend, wert) in vorgabe {
            if !KONTINGENT_STATUS.contains(&wert.as_str()) {
                return Err(format!(
                    "KALNOR_CHAIN_TEST_QUOTA: unbekannter Status {wert}"
                ));
            }
            if let Some(eintrag) = status.get_mut(&backend) {
                *eintrag = wert;
            }
        }
        return Ok((status, KontingentQuelle::Snapshot { observed_at: 0 }));
    }
    let snapshot = crate::kontingente::Kontingente::neu(daten.to_path_buf())
        .laden(false)
        .map_err(|f| format!("Kontingente für den Router nicht abfragbar: {f}"))?;
    Ok(router_kontext::kontingent_status(Some(&snapshot)))
}

/// Anfrage an den Router.
pub(super) fn anfrage(
    schritt: RouterSchritt,
    versuch: u64,
    runde: Option<u64>,
    anlass: Anlass,
    umsetzer: Option<Wahl>,
    klasse: Option<&str>,
) -> Anfrage {
    Anfrage {
        schritt,
        versuch,
        runde,
        anlass,
        umsetzer,
        klasse_erzwungen: klasse.map(str::to_owned),
    }
}

/// Wahl einer Entscheidung (gewaehlt oder gepinnt) oder ihr Blockgrund.
pub(super) fn wahl_oder_grund(e: &RouterEntscheidung) -> Result<Wahl, &'static str> {
    match e.ergebnis() {
        RouterErgebnis::Gewaehlt(w) | RouterErgebnis::Gepinnt(w) => Ok(w.clone()),
        RouterErgebnis::Blockiert(g) => Err(g),
    }
}

/// Umsetzer und Reviewer der ersten Runde, oder die erste nicht besetzbare Rolle mit
/// ihrem Blockgrund.
pub(super) type Paar = Result<(Wahl, Wahl), (&'static str, &'static str)>;

/// Ausgang der Startbesetzung: Rollen oder je Rolle der Blockgrund.
pub(super) struct Besetzung {
    pub(super) plan: Result<Wahl, &'static str>,
    /// Je Arbeitsklasse (`routine`, `hard`) das Paar der ersten Runde.
    pub(super) arbeit: Vec<(&'static str, Paar)>,
}

impl Besetzung {
    fn ermitteln(kk: &KettenKontext, preise: &PreisTabelle) -> Result<Besetzung, String> {
        let k = kk.kontext(preise, Ausgaben::default())?;
        let p = &kk.politik;
        let plan = waehle(
            p,
            &k,
            &anfrage(RouterSchritt::Plan, 1, None, Anlass::Initial, None, None),
        )?;
        let mut arbeit = Vec::new();
        for klasse in ["routine", "hard"] {
            let umsetzer = waehle(
                p,
                &k,
                &anfrage(
                    RouterSchritt::Implement,
                    1,
                    None,
                    Anlass::Initial,
                    None,
                    Some(klasse),
                ),
            )?;
            let paar = match wahl_oder_grund(&umsetzer) {
                Err(g) => Err(("implement", g)),
                Ok(u) => {
                    let reviewer = waehle(
                        p,
                        &k,
                        &anfrage(
                            RouterSchritt::Review,
                            1,
                            Some(1),
                            Anlass::Initial,
                            Some(u.clone()),
                            Some(klasse),
                        ),
                    )?;
                    wahl_oder_grund(&reviewer)
                        .map(|r| (u, r))
                        .map_err(|g| ("review", g))
                }
            };
            arbeit.push((klasse, paar));
        }
        Ok(Besetzung {
            plan: wahl_oder_grund(&plan),
            arbeit,
        })
    }

    /// Plan besetzbar und mindestens eine Arbeitsklasse mit Umsetzer und Reviewer.
    fn rollen(&self, klasse: &str) -> Option<Rollen> {
        let plan = self.plan.as_ref().ok()?;
        let (umsetzer, reviewer) = self.arbeit.iter().find_map(|(_, p)| p.as_ref().ok())?;
        Some(Rollen {
            klasse: klasse.to_owned(),
            plan: plan.rolle(),
            implement: umsetzer.rolle(),
            review: reviewer.rolle(),
        })
    }

    /// Die nicht besetzbaren Rollen samt Grund, fuer die Meldung.
    fn gruende(&self) -> (Vec<&'static str>, String) {
        let mut rollen: Vec<&'static str> = Vec::new();
        let mut teile: Vec<String> = Vec::new();
        if let Err(g) = &self.plan {
            rollen.push("plan");
            teile.push(format!("plan: {g} ({})", grund_text(g)));
        } else {
            for (klasse, paar) in &self.arbeit {
                if let Err((rolle, g)) = paar {
                    if !rollen.contains(rolle) {
                        rollen.push(rolle);
                    }
                    teile.push(format!("{klasse}: {rolle} {g} ({})", grund_text(g)));
                }
            }
        }
        (rollen, teile.join("; "))
    }
}

/// Startpruefung im Modus auto (Router-Spec "Ausblick P4", O4, O10): Der Planer muss
/// besetzbar sein, und fuer mindestens eine Arbeitsklasse Umsetzer und Reviewer der
/// ersten Runde (die Arbeitsklasse steht erst nach dem Plan fest). Liefert die
/// Startbesetzung fuer `chain_started.roles`. Ein Startfehler nennt den Grund; liegt
/// er an erschoepften Kontingenten (ohne Kontingentstatus waere eine Besetzung
/// moeglich), nennt er die Auswege.
pub(super) fn startpruefung(kk: &KettenKontext, preise: &PreisTabelle) -> Result<Rollen, String> {
    let besetzung = Besetzung::ermitteln(kk, preise)?;
    if let Some(rollen) = besetzung.rollen(&kk.klasse) {
        return Ok(rollen);
    }
    let (rollen, gruende) = besetzung.gruende();
    let mut ohne_kontingent = kk.clone();
    let (alle_unbekannt, _) = router_kontext::kontingent_status(None);
    ohne_kontingent.kontingente.0 = alle_unbekannt;
    if Besetzung::ermitteln(&ohne_kontingent, preise)?
        .rollen(&kk.klasse)
        .is_some()
    {
        return Err(format!(
            "Der Router findet wegen erschöpfter Kontingente keine zulässige Besetzung \
             ({gruende}). Auswege: --route fixed, feste Rollen (--plan, --implement, \
             --review) oder --class external"
        ));
    }
    let gepinnt: Vec<&str> = rollen
        .iter()
        .copied()
        .filter(|r| {
            let i = ["plan", "implement", "review"]
                .iter()
                .position(|x| x == r)
                .unwrap_or(0);
            kk.pins[i].is_some()
        })
        .collect();
    // Die Obergrenze gilt fuer alle Rollen, auch fuer den Reviewer: eine zu niedrige
    // `--max-tier` laesst keinen Umsetzer mit Reviewer uebrig. Der Zusatz kommt nur, wenn
    // die Kette ohne die Obergrenze besetzbar waere (Ursache ist dann die Obergrenze).
    let obergrenze = match kk.max_tier {
        Some(stufe) => {
            let mut ohne_grenze = kk.clone();
            ohne_grenze.max_tier = None;
            if Besetzung::ermitteln(&ohne_grenze, preise)?
                .rollen(&kk.klasse)
                .is_some()
            {
                format!(
                    ". Die Obergrenze --max-tier (Stufe {stufe}) gilt auch für den Reviewer: \
                     erhöhe sie oder lass sie weg"
                )
            } else {
                String::new()
            }
        }
        None => String::new(),
    };
    if gepinnt.is_empty() {
        Err(format!(
            "Der Router kann die Rolle {} nicht besetzen ({gruende}). Gib sie fest an \
             ({}) oder nutze --route fixed{obergrenze}",
            rollen.join(" und "),
            rollen
                .iter()
                .map(|r| format!("--{r} BACKEND:MODELL"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    } else {
        Err(format!(
            "Die feste Rolle {} ist im Router-Modus nicht zulässig ({gruende}). Ausweg: eine \
             andere feste Rolle oder --route fixed{obergrenze}",
            gepinnt
                .iter()
                .map(|r| format!("--{r}"))
                .collect::<Vec<_>>()
                .join(" und ")
        ))
    }
}

/// Chain-Ende fuer eine blockierte Entscheidung im Lauf (nach dem Start): Budget-
/// gruende enden wie ein erschoepftes Budget (`timeout`, `budget`), unbekannte
/// bisherige Kosten wie `unknown_cost`, alles andere mit `error`.
pub(super) fn blockiert_ende(name: &str, grund: &'static str) -> KettenEnde {
    let text = format!(
        "Der Router kann den Schritt {name} nicht besetzen: {grund} ({})",
        grund_text(grund)
    );
    match grund {
        "over_budget_usd" | "over_budget_equiv" | "no_reviewer_in_budget" => {
            KettenEnde::Timeout("budget", text)
        }
        "unknown_cost_usd" | "unknown_cost_equiv" => KettenEnde::Timeout("unknown_cost", text),
        _ => KettenEnde::Fehler(text),
    }
}

/// Rollenwahl eines Schrittlaufs: fest (Modus fixed) oder als Anfrage an den Router,
/// die erst unmittelbar vor der Schrittfreigabe entschieden wird (Modus auto).
#[derive(Debug, Clone)]
pub(super) enum RollenWahl {
    Fest(Rolle),
    Router(Anfrage),
}

/// Wie lange eine Sperre der Sperrliste gilt (Entwurf 4.5, Sperrliste).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SperrBis {
    /// Bis zu diesem Zeitpunkt (`rate_limited`: `cooldown_ms`; `quota_window`: `resets_at`).
    Zeit(Instant),
    /// Bis zum Ende des laufenden Schritts (`overloaded`, `context_length`); der naechste
    /// Schritt darf den Eintrag wieder nehmen.
    Schritt(u64),
    /// Bis zum Kettenende (`billing`, `quota_window` ohne bekannten Reset).
    Kettenende,
}

/// Ein Eintrag der Sperrliste mit Ablauf. Der Router liest keine Uhr: er bekommt nur die
/// gerade gueltigen [`Sperre`]n.
#[derive(Debug, Clone)]
pub(super) struct Gesperrt {
    pub(super) sperre: Sperre,
    pub(super) bis: SperrBis,
}

/// Ein gescheiterter Schrittlauf mit strukturierter Ursache (Auto-Modus), auf dem der
/// Ausfallpfad entscheidet. `ende` ist das Kettenende, wenn es nicht weitergeht.
#[derive(Debug, Clone)]
pub(super) struct AusfallInfo {
    pub(super) step: KettenSchritt,
    pub(super) attempt: u64,
    pub(super) step_run_id: String,
    pub(super) failure: LaufFehler,
    pub(super) wahl: Option<Wahl>,
    pub(super) ende: KettenEnde,
}

/// Aufschlag auf die Wartezeit nach einem Fenster-Reset (Sekundenraster von `resets_at`).
pub(super) const RESET_AUFSCHLAG: Duration = Duration::from_secs(1);
/// Abkuehlzeit einer `rate_limited`-Sperre ohne Angabe in der Politik.
pub(super) const ABKUEHLUNG_STANDARD: Duration = Duration::from_secs(60);

/// Ablauf der Sperre nach einem Ausfall (Entwurf 4.5): `billing` bis Kettenende,
/// `quota_window` bis `resets_at` (`reset` ist die Wartezeit dorthin; ohne Angabe bis
/// Kettenende), `rate_limited` mindestens so lange wie `Retry-After` und die Abkuehlzeit,
/// alle anderen Klassen fuer den Rest des Schritts `schritt_nr`.
pub(super) fn sperr_ende(
    f: &LaufFehler,
    abkuehlung_ms: Option<u64>,
    reset: Option<Duration>,
    schritt_nr: u64,
    jetzt: Instant,
) -> SperrBis {
    match f.class {
        FehlerKlasse::Billing => SperrBis::Kettenende,
        FehlerKlasse::QuotaWindow => match (&f.resets_at, reset) {
            (Wert::Bekannt(_), Some(d)) => SperrBis::Zeit(jetzt + d),
            _ => SperrBis::Kettenende,
        },
        FehlerKlasse::RateLimited => {
            let retry = match f.retry_after_ms {
                Wert::Bekannt(ms) => Duration::from_millis(ms),
                Wert::Unbekannt => Duration::ZERO,
            };
            let kuehl = abkuehlung_ms.map_or(ABKUEHLUNG_STANDARD, Duration::from_millis);
            SperrBis::Zeit(jetzt + retry.max(kuehl))
        }
        _ => SperrBis::Schritt(schritt_nr),
    }
}

/// Restzeit, die nach einem Warten mindestens bleiben muss: 5 Minuten oder 20 % der
/// Kettenzeit, je nachdem was mehr ist (siehe [`Kette::mindest_rest`]).
pub(super) fn mindest_rest_von(kettenzeit: Duration) -> Duration {
    (kettenzeit / 5).max(Duration::from_secs(300))
}

/// Testhaken (nur mit `debug_assertions`): `KALNOR_CHAIN_TEST_FAILURE` ist ein JSON-Array
/// aus Objekten `{"try": n, "class": "<klasse>", "retry_after_ms": ms, "resets_at": unix_s}`.
/// Der n-te Schrittlauf der Kette (1-basiert, jeder Versuch zaehlt) gilt dann als
/// gescheitert mit dieser Ursache, auch wenn das Kind erfolgreich war; sein Antwortskript
/// wird dabei verbraucht. So entstehen `overloaded` und `quota_window` ohne Wartezeiten und
/// ohne Anbieter, die diese Klassen liefern.
pub(super) fn test_ausfall(
    versuch: u64,
    backend: &str,
    modell: Option<&str>,
) -> Option<LaufFehler> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let text = std::env::var("KALNOR_CHAIN_TEST_FAILURE").ok()?;
    let liste: Vec<serde_json::Value> = serde_json::from_str(&text).ok()?;
    let eintrag = liste.iter().find(|e| e["try"].as_u64() == Some(versuch))?;
    let klasse = FehlerKlasse::aus_name(eintrag["class"].as_str()?)?;
    let mut f = LaufFehler::neu(klasse, backend);
    f.model = modell.map_or(Wert::Unbekannt, |m| Wert::Bekannt(m.to_owned()));
    if let Some(ms) = eintrag["retry_after_ms"].as_u64() {
        f.retry_after_ms = Wert::Bekannt(ms);
    }
    if let Some(s) = eintrag["resets_at"].as_u64() {
        f.resets_at = Wert::Bekannt(s);
    }
    Some(f)
}

/// Testhaken (nur mit `debug_assertions`): `KALNOR_CHAIN_TEST_WAIT_MS` ersetzt die
/// tatsaechliche Schlafzeit des Wartens; Entscheidung und Ereignis `chain_wait` behalten die
/// berechnete Zeit.
pub(super) fn test_wartezeit() -> Option<Duration> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let ms: u64 = std::env::var("KALNOR_CHAIN_TEST_WAIT_MS")
        .ok()?
        .parse()
        .ok()?;
    Some(Duration::from_millis(ms))
}

/// Hintergrundfaden: Abbruchmarke der Kette in das Abbruch-Handle uebersetzen und die
/// Lease der Kette verlaengern. Geht die Lease verloren, bricht die Kette ab.
pub(super) fn waechter_starten(
    ledger: Arc<SqliteLedger>,
    daten: PathBuf,
    run_id: RunId,
    owner: String,
    epoche: u64,
    abbruch: Abbruch,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let intervall = Duration::from_millis(LEASE_MS / 3);
        let mut naechste = Instant::now() + intervall;
        while !stop.load(Ordering::Relaxed) {
            if abbruch_angefordert(&daten, run_id.as_str()) {
                abbruch.ausloesen();
            }
            if Instant::now() >= naechste {
                naechste = Instant::now() + intervall;
                if Ablaeufe::neu(ledger.as_ref())
                    .lease_erneuern(&run_id, &owner, epoche, LEASE_MS)
                    .is_err()
                {
                    abbruch.ausloesen();
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    })
}
