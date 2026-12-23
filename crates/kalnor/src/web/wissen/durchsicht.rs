//! Durchsicht: der Altbestand Notiz fuer Notiz, mit Pruefhinweisen („Warum jetzt“) und einer
//! waehlbaren Portion. Die Hinweise bilden die Befunde von `ai/scripts/wartung.py` nach (Prueffrist
//! `stale_after`, tote `[[Verweise]]`, offene KONFLIKT-Bloecke, Schemaverstoesse); `wartung.py`
//! selbst laeuft nicht, weil es ueber das ganze Repo und git-Dateilisten geht und seinen Bericht
//! nur als Text liefert. Der Stand (Portion, „Spaeter bis“, heute Durchgesehenes) liegt im
//! Kalnor-Datenverzeichnis, nie im Wissens-Repo.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};

use super::kopf;
use super::pflege::{Fehler, Zusatz, antwort, daten_wissen, mutieren, sperre};
use super::{AppState, Notiz, WissenFehler, alle_notizen, aufloesen, ausfuehren, wurzeln};

const STANDARD_PORTION: u32 = 10;
const SPAETER_TAGE: i64 = 30;
const MAX_BATCH: usize = 50;
const DATEI: &str = "durchsicht.v1.json";

#[derive(Debug, Clone)]
pub(super) struct Zustand {
    /// 0 heisst „alle“.
    pub portion: u32,
    pub spaeter: BTreeMap<String, String>,
    pub datum: String,
    pub erledigt: u32,
}

impl Default for Zustand {
    fn default() -> Self {
        Zustand {
            portion: STANDARD_PORTION,
            spaeter: BTreeMap::new(),
            datum: String::new(),
            erledigt: 0,
        }
    }
}

pub(super) fn heute() -> String {
    time::OffsetDateTime::now_utc().date().to_string()
}

fn datum_parsen(text: &str) -> Option<time::Date> {
    let t: Vec<&str> = text.split('-').collect();
    if t.len() != 3 {
        return None;
    }
    let monat = time::Month::try_from(t[1].parse::<u8>().ok()?).ok()?;
    time::Date::from_calendar_date(t[0].parse().ok()?, monat, t[2].parse().ok()?).ok()
}

impl Zustand {
    pub fn laden() -> Zustand {
        let mut z = Zustand::default();
        let Some(text) = daten_wissen().and_then(|d| std::fs::read_to_string(d.join(DATEI)).ok())
        else {
            return z;
        };
        let Ok(w) = serde_json::from_str::<Value>(&text) else {
            return z;
        };
        if let Some(p) = w.get("portion").and_then(Value::as_u64)
            && matches!(p, 0 | 10 | 25)
        {
            z.portion = p as u32;
        }
        if let Some(m) = w.get("spaeter").and_then(Value::as_object) {
            for (id, d) in m {
                if let Some(d) = d.as_str().filter(|d| kopf::iso_datum_gueltig(d)) {
                    z.spaeter.insert(id.clone(), d.to_owned());
                }
            }
        }
        let e = w.get("erledigt");
        z.datum = e
            .and_then(|e| e.get("datum"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        z.erledigt = e
            .and_then(|e| e.get("anzahl"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        z
    }

    pub fn speichern(&self) -> Result<(), String> {
        let ordner = daten_wissen().ok_or("Datenordner unbekannt")?;
        super::pflege::ordner_anlegen(&ordner)?;
        let w = json!({
            "version": 1,
            "portion": self.portion,
            "spaeter": self.spaeter,
            "erledigt": {"datum": self.datum, "anzahl": self.erledigt},
        });
        let text = serde_json::to_string_pretty(&w).map_err(|e| e.to_string())?;
        crate::kette::dateien::atomar_schreiben(&ordner.join(DATEI), text.as_bytes())
            .map_err(|e| e.to_string())
    }

    /// Zaehlt eine Entscheidung der Durchsicht fuer heute.
    pub fn erledigt_heute(&mut self, heute: &str) {
        if self.datum != heute {
            self.datum = heute.to_owned();
            self.erledigt = 0;
        }
        self.erledigt += 1;
    }

    pub fn heute_erledigt(&self, heute: &str) -> u32 {
        if self.datum == heute {
            self.erledigt
        } else {
            0
        }
    }
}

/// Zaehlt eine Entscheidung der Durchsicht (nach Bestaetigen, Verwerfen, Spaeter).
pub(super) fn entscheidung_zaehlen() {
    let mut z = Zustand::laden();
    z.erledigt_heute(&heute());
    let _ = z.speichern();
}

// ---------- Hinweise (wartung.py) ----------

/// Ziele aller `[[Verweise]]` im Text (Muster wie `wartung.py`: `[[Ziel#Abschnitt|Anzeige]]`).
pub(super) fn verweise(text: &str) -> Vec<String> {
    let b: Vec<char> = text.chars().collect();
    let mut aus = Vec::new();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] != '[' || b[i + 1] != '[' {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        let ziel_von = j;
        while j < b.len() && !matches!(b[j], ']' | '|' | '#') {
            j += 1;
        }
        let ziel: String = b[ziel_von..j].iter().collect();
        if b.get(j) == Some(&'#') {
            while j < b.len() && !matches!(b[j], ']' | '|') {
                j += 1;
            }
        }
        if b.get(j) == Some(&'|') {
            while j < b.len() && b[j] != ']' {
                j += 1;
            }
        }
        if !ziel.trim().is_empty() && b.get(j) == Some(&']') && b.get(j + 1) == Some(&']') {
            aus.push(ziel.trim().to_owned());
            i = j + 2;
        } else {
            i += 2;
        }
    }
    aus
}

fn tage_zwischen(von: &str, bis: &str) -> Option<i64> {
    Some((datum_parsen(bis)? - datum_parsen(von)?).whole_days())
}

fn mehrzahl(n: usize, einzahl: &str, mehr: &str) -> String {
    if n == 1 {
        format!("1 {einzahl}")
    } else {
        format!("{n} {mehr}")
    }
}

struct Eintrag {
    rang: u8,
    stand: String,
    zeile: Value,
    projekt: Option<String>,
}

fn pruefen(n: &Notiz, zusatz: &Zusatz, stems: &BTreeSet<String>, heute: &str) -> Option<Eintrag> {
    let geaendert = zusatz.seit_bestaetigung_geaendert(n);
    let mut gruende: Vec<(&str, String)> = Vec::new();
    if n.widerspruch {
        gruende.push(("conflict", "Widerspruch offen".into()));
    }
    if geaendert {
        let seit = zusatz
            .bestaetigt_am(n)
            .map(|d| format!(" am {}", datum_de(&d)))
            .unwrap_or_default();
        gruende.push(("changed", format!("Seit deiner Bestätigung{seit} geändert")));
    }
    if n.veraltet {
        let tage = tage_zwischen(&n.stale_after, heute).unwrap_or(0);
        gruende.push((
            "stale",
            format!(
                "Prüfdatum seit {} überschritten",
                mehrzahl(tage as usize, "Tag", "Tagen")
            ),
        ));
    }
    if n.entwurf && !n.widerspruch {
        gruende.push(("draft", "Entwurf, noch nie bestätigt".into()));
    }
    let rang = match gruende.first().map(|g| g.0) {
        Some("conflict") => 0,
        Some("changed") => 1,
        Some("stale") => 2,
        Some("draft") => 3,
        _ => return None,
    };
    let mut hinweise: Vec<String> = Vec::new();
    if n.veraltet {
        hinweise.push(
            gruende
                .iter()
                .find(|g| g.0 == "stale")
                .map(|g| g.1.clone())?,
        );
    }
    let tot = verweise(&n.text)
        .into_iter()
        .filter(|t| !stems.contains(t))
        .collect::<BTreeSet<_>>()
        .len();
    if tot > 0 {
        hinweise.push(format!(
            "{} ins Leere",
            if tot == 1 {
                "1 Verweis führt".to_owned()
            } else {
                format!("{tot} Verweise führen")
            }
        ));
    }
    if n.widerspruch {
        hinweise.push("Widerspruch offen".into());
    }
    if !n.kopf_fehler.is_empty() {
        hinweise.push("Kopfdaten unvollständig".into());
    }
    let mut zeile = angereichert_leicht(n, zusatz);
    zeile["why"] = json!(gruende[0].1);
    zeile["reasons"] = json!(
        gruende
            .iter()
            .map(|g| json!({"kind": g.0, "text": g.1}))
            .collect::<Vec<_>>()
    );
    zeile["hints"] = json!(hinweise);
    Some(Eintrag {
        rang,
        stand: n.stand.clone(),
        zeile,
        projekt: n.projekt.clone(),
    })
}

fn datum_de(iso: &str) -> String {
    let t: Vec<&str> = iso.split('-').collect();
    if t.len() == 3 {
        format!("{}.{}.{}", t[2], t[1], t[0])
    } else {
        iso.to_owned()
    }
}

fn angereichert_leicht(n: &Notiz, zusatz: &Zusatz) -> Value {
    let mut z = super::notiz_zeile(n);
    zusatz.anreichern(n, &mut z);
    z
}

/// Warteschlange der Durchsicht fuer ein Projekt (`None`: alle Projekte).
fn warteschlange(projekt: Option<&str>) -> Result<Value, WissenFehler> {
    let w = match wurzeln() {
        Ok(w) => w,
        Err(WissenFehler::NichtEingerichtet) => {
            return Ok(json!({"configured": false, "items": [], "line": null}));
        }
        Err(f) => return Err(f),
    };
    let notizen = alle_notizen(&w, true)?;
    let zusatz = Zusatz::laden();
    let heute = heute();
    let stems: BTreeSet<String> = notizen
        .iter()
        .filter(|n| n.art != "tagesnotiz")
        .map(|n| n.name.clone())
        .collect();
    let mut eintraege: Vec<Eintrag> = Vec::new();
    let mut zurueckgestellt = 0usize;
    for n in notizen.iter().filter(|n| n.art == "aktuell" && !n.zu_gross) {
        if let Some(p) = projekt
            && n.projekt.as_deref() != Some(p)
        {
            continue;
        }
        let Some(e) = pruefen(n, &zusatz, &stems, &heute) else {
            continue;
        };
        if zusatz.zurueckgestellt(n) {
            zurueckgestellt += 1;
            continue;
        }
        eintraege.push(e);
    }
    eintraege.sort_by(|a, b| {
        a.rang
            .cmp(&b.rang)
            .then_with(|| a.stand.cmp(&b.stand))
            .then_with(|| a.zeile["title"].as_str().cmp(&b.zeile["title"].as_str()))
    });
    let zahl = |r: u8| eintraege.iter().filter(|e| e.rang == r).count();
    let (widersprueche, geaendert, veraltet, entwuerfe) = (zahl(0), zahl(1), zahl(2), zahl(3));
    let dringend = widersprueche + geaendert;
    let bestand = veraltet + entwuerfe;
    let portion = zusatz.durchsicht.portion;
    let schon = zusatz.durchsicht.heute_erledigt(&heute) as usize;
    let grenze = if portion == 0 {
        usize::MAX
    } else {
        portion as usize
    };
    let rest_heute = if portion == 0 {
        usize::MAX
    } else {
        grenze.saturating_sub(schon)
    };
    let mut items: Vec<Value> = Vec::new();
    let mut dabei = 0usize;
    for e in &eintraege {
        if e.rang >= 2 {
            if dabei >= grenze {
                break;
            }
            dabei += 1;
        }
        items.push(e.zeile.clone());
    }
    let projekte: BTreeSet<&str> = eintraege
        .iter()
        .filter_map(|e| e.projekt.as_deref())
        .collect();
    Ok(json!({
        "configured": true,
        "portion": portion,
        "scope": projekt,
        "items": items,
        "projects": projekte,
        "counts": {
            "conflicts": widersprueche,
            "changed": geaendert,
            "stale": veraltet,
            "drafts": entwuerfe,
            "urgent": dringend,
            "stock": bestand,
            "postponed": zurueckgestellt,
        },
        "done_today": schon,
        "line": {
            "conflicts": widersprueche,
            "changed": geaendert,
            "stock": bestand.min(rest_heute),
        },
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct DurchsichtAbfrage {
    project: Option<String>,
}

/// `GET /api/knowledge/review?project=…`: Warteschlange der Durchsicht (alle Projekte ohne
/// `project`) mit Gruenden, Pruefhinweisen und den Zahlen fuer die Zeile im Arbeitsstand.
pub(in crate::web) async fn durchsicht_lesen(
    State(zustand): State<AppState>,
    abfrage: Result<Query<DurchsichtAbfrage>, QueryRejection>,
) -> Response {
    const PFAD: &str = "/api/knowledge/review";
    let Ok(Query(abfrage)) = abfrage else {
        return antwort(
            &zustand,
            "knowledge_review",
            Fehler::Ungueltig("Invalid query".into()),
        );
    };
    let projekt = abfrage
        .project
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty());
    if let Some(p) = &projekt
        && (p.len() > 64
            || !p
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    {
        return antwort(
            &zustand,
            "knowledge_review",
            Fehler::Ungueltig("Invalid project".into()),
        );
    }
    ausfuehren(&zustand, PFAD, move || warteschlange(projekt.as_deref())).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct EinstellungAnfrage {
    portion: String,
}

/// `POST /api/knowledge/review/settings` `{portion: "10"|"25"|"alle"}`.
pub(in crate::web) async fn durchsicht_einstellung(
    State(zustand): State<AppState>,
    koerper: Result<Json<EinstellungAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_review_settings",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_review_settings", move || {
        let portion = match a.portion.as_str() {
            "10" => 10,
            "25" => 25,
            "alle" => 0,
            _ => {
                return Err(Fehler::Ungueltig(
                    "Batch size must be 10, 25, or all".into(),
                ));
            }
        };
        let _s = sperre();
        let mut z = Zustand::laden();
        z.portion = portion;
        z.speichern().map_err(Fehler::Intern)?;
        Ok(json!({"ok": true, "portion": portion}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct SpaeterAnfrage {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    undo: bool,
    #[serde(default)]
    review: bool,
}

/// `POST /api/knowledge/later` `{id | ids, undo?, review?}`: stellt bis zu 50 Notizen
/// 30 Tage zurueck (oder nimmt das zurueck). Schreibt nur in den Datenordner, nie ins Wissens-Repo.
pub(in crate::web) async fn spaeter(
    State(zustand): State<AppState>,
    koerper: Result<Json<SpaeterAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_later",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_later", move || {
        if a.id.is_some() && !a.ids.is_empty() {
            return Err(Fehler::Ungueltig("Provide either id or ids.".into()));
        }
        let liste = match a.id {
            Some(id) => vec![id],
            None => a.ids,
        };
        if liste.is_empty() {
            return Err(Fehler::Ungueltig("No note specified.".into()));
        }
        if liste.len() > MAX_BATCH {
            return Err(Fehler::Ungueltig(format!(
                "At most {MAX_BATCH} notes at once."
            )));
        }
        let mut gesehen = BTreeSet::new();
        for id in &liste {
            if !gesehen.insert(id.as_str()) {
                return Err(Fehler::Ungueltig("Doppelte Notizkennung.".into()));
            }
        }
        let w = wurzeln()?;
        for id in &liste {
            aufloesen(&w, id, true)?;
        }
        let _s = sperre();
        let mut z = Zustand::laden();
        let heute = heute();
        let bis = if a.undo {
            for id in &liste {
                z.spaeter.remove(id);
            }
            if a.review && z.datum == heute {
                z.erledigt = z.erledigt.saturating_sub(liste.len() as u32);
            }
            None
        } else {
            let d = datum_parsen(&heute).ok_or_else(|| Fehler::Intern("Datum".into()))?
                + time::Duration::days(SPAETER_TAGE);
            let bis = d.to_string();
            for id in &liste {
                z.spaeter.insert(id.clone(), bis.clone());
                if a.review {
                    z.erledigt_heute(&heute);
                }
            }
            Some(bis)
        };
        // Abgelaufene Eintraege aufraeumen.
        z.spaeter.retain(|_, d| d.as_str() > heute.as_str());
        z.speichern().map_err(Fehler::Intern)?;
        Ok(json!({"ok": true, "until": bis, "count": liste.len()}))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verweise_wie_wartung() {
        let t = "[[a]] und [[b#Abschnitt|Anzeige]] [[ ]] [[c|x]] kein [[offen und [[d]]";
        assert_eq!(verweise(t), ["a", "b", "c", "offen und [[d"]);
    }

    #[test]
    fn tage() {
        assert_eq!(tage_zwischen("2026-10-01", "2026-11-10"), Some(40));
        assert_eq!(tage_zwischen("x", "2026-11-10"), None);
    }
}
