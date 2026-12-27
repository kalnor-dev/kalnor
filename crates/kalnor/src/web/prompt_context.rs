//! Conversation prompt context assembly, compact-prompt detection, and research toggles.

use super::*;

/// Startmarke des Metadatenblocks fuer zusaetzliche Leseordner im Prompt.
pub(super) const LESEORDNER_START: &str = "--- KALNOR-LESEORDNER ---";
/// Endmarke des Metadatenblocks fuer zusaetzliche Leseordner im Prompt.
pub(super) const LESEORDNER_ENDE: &str = "--- ENDE KALNOR-LESEORDNER ---";

/// Getrennte Nutzereingabe und Metadaten. Nur die Eingabe darf beim
/// Wiederholen, beim Export oder in einem neuen Abschnitt erneut erscheinen.
pub(crate) struct Verlaufsauftrag<'a> {
    pub(crate) eingabe: &'a str,
    pub(crate) anhaenge: Vec<String>,
    pub(crate) lese_ordner: Vec<String>,
    pub(super) notizen: wissen::notiz_anhaenge::Verlaufsnotizen<'a>,
}

/// Baut den klar abgegrenzten Metadatenblock fuer zusaetzliche, nur lesend eingebundene Ordner.
pub(super) fn baue_leseordner_block(ordner: &[crate::huelle::LeseOrdner]) -> String {
    if ordner.is_empty() {
        return String::new();
    }
    let mut text = String::from("\n\n");
    text.push_str(LESEORDNER_START);
    text.push_str(
        "\nAdditional read-only folders mounted for this run (do not try to modify them):\n",
    );
    for eintrag in ordner {
        let modus = if eintrag.rekursiv {
            "including subfolders"
        } else {
            "top-level files only; subfolders hidden"
        };
        text.push_str(&format!("- {} ({modus})\n", eintrag.pfad.display()));
    }
    text.push_str(LESEORDNER_ENDE);
    text
}

/// Trennt einen angehaengten Leseordner-Block sauber vom inneren Auftragstext.
pub(super) fn trennen_leseordner(text: &str) -> (&str, Vec<String>) {
    let start = format!("\n\n{LESEORDNER_START}\n");
    let Some((davor, rest)) = text.split_once(&start) else {
        return (text, Vec::new());
    };
    let koerper = rest
        .split_once(&format!("\n{LESEORDNER_ENDE}"))
        .map_or(rest, |(inhalt, _)| inhalt);
    let eintraege = koerper
        .lines()
        .filter_map(|zeile| zeile.strip_prefix("- "))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    (davor, eintraege)
}

/// Strips any `[Referenced conversations] ... [/Referenced conversations]` suffix.
fn ohne_referenz_kontext(text: &str) -> &str {
    let start = format!("\n\n{}\n", btw::REF_KONTEXT_START);
    text.split_once(&start).map_or(text, |(davor, _)| davor)
}

/// Entfernt die Bloecke in umgekehrter Reihenfolge zum Aufbau in start_lauf.
/// Die erste Projektmarke begrenzt auch Anweisungen mit verschachtelter Marke.
pub(crate) fn verlaufsauftrag(roh: &str) -> Verlaufsauftrag<'_> {
    let notizen = wissen::notiz_anhaenge::verlaufsnotizen(roh);
    let projekt_start = format!("\n\n{}\n", verwaltung::PROJEKT_KONTEXT_START);
    let ohne_projekt = notizen
        .prompt
        .split_once(&projekt_start)
        .map_or(notizen.prompt, |(davor, _)| davor);
    let ohne_refs = ohne_referenz_kontext(ohne_projekt);
    let (ohne_ordner, lese_ordner) = trennen_leseordner(ohne_refs);
    let (sauber, anhaenge) = anhaenge::trennen(ohne_ordner);
    let eingabe = if sauber.starts_with(KONTEXT_KOPF_PRAEFIX) {
        sauber
            .rsplit_once(&format!("\n{KONTEXT_ANFRAGE_MARKE}\n"))
            .map_or("", |(_, rest)| rest)
    } else {
        sauber
    };
    Verlaufsauftrag {
        eingabe,
        anhaenge,
        lese_ordner,
        notizen,
    }
}

/// Entfernt Notiz-, Projekt- und Anhang-Huelle und liefert den inneren Auftragstext.
pub(super) fn bereinige_auftrag_huelle(roh: &str) -> &str {
    let notizen = wissen::notiz_anhaenge::verlaufsnotizen(roh);
    let projekt_start = format!("\n\n{}\n", verwaltung::PROJEKT_KONTEXT_START);
    let ohne_projekt = notizen
        .prompt
        .split_once(&projekt_start)
        .map_or(notizen.prompt, |(davor, _)| davor);
    let ohne_refs = ohne_referenz_kontext(ohne_projekt);
    let (ohne_ordner, _) = trennen_leseordner(ohne_refs);
    let (sauber, _) = anhaenge::trennen(ohne_ordner);
    sauber
}

/// Prueft, ob ein Roh-Auftrag eine Kontext-Bruecke (`KONTEXT_KOPF_PRAEFIX`) enthaelt.
pub(super) fn roh_hat_kontext_kopf(roh: &str) -> bool {
    bereinige_auftrag_huelle(roh).starts_with(KONTEXT_KOPF_PRAEFIX)
}

/// Erkennt, ob ein Roh-Auftrag aus dem Ledger ein Komprimierungs-Auftrag (`/compact`) ist.
/// Prueft ausschliesslich das exakte Ende des Brueckenkopfes unmittelbar vor
/// `KONTEXT_ANFRAGE_MARKE`, sodass fruehere Zuege oder Nutzertext mit `[Komprimierung]`
/// nicht faelschlich als Checkpoint gelten.
pub(super) fn ist_compact_auftrag(roh: &str) -> bool {
    let sauber = bereinige_auftrag_huelle(roh);
    if !sauber.starts_with(KONTEXT_KOPF_PRAEFIX) {
        return false;
    }
    sauber
        .rsplit_once(&format!("\n{KONTEXT_ANFRAGE_MARKE}\n"))
        .and_then(|(kopf, _)| kopf.strip_suffix('\n'))
        .is_some_and(|kopf| kopf.ends_with(COMPACT_PROMPT_ANWEISUNG))
}

pub(super) fn baue_gespraechskontext(
    ledger: &SqliteLedger,
    kette: &[String],
    ziel_backend: Backend,
    ziel_modell: Option<&str>,
) -> Result<String, String> {
    let mut zuege: Vec<String> = Vec::new();
    let ziel_extern = modelle::klasse_name(ziel_backend) == "external";
    let mut interne_antworten = false;
    let mut bisher_nur_lokal = true;
    for id in kette {
        let Ok(run_id) = RunId::parse(id) else {
            continue;
        };
        let Ok(lauf) = ledger.zustand(&run_id) else {
            continue;
        };
        if !ist_terminal_zustand(&lauf.zustand) {
            continue;
        }
        let ereignisse = ledger
            .ereignisse_gefiltert(&run_id)
            .map_err(|fehler| fehler.to_string())?;
        let roh = auftrag(&ereignisse).unwrap_or_default();
        let lauf_backend = lauf_start(&ereignisse)
            .and_then(|start| Backend::parsen(Some(externer_backend_name(&start.backend))).ok());
        let ist_online = lauf_backend.is_some_and(|backend| backend != Backend::Lokal);
        // Wurde beim Wechsel Lokal -> Online bewusst `skip_context` gewaehlt (frischer
        // Online-Abschnitt ohne Kontext-Bruecke), darf der zurueckgehaltene lokale Verlauf
        // auch bei spaeteren Kontext-Bruecken nicht nachtraeglich abfliessen.
        if ist_online {
            if bisher_nur_lokal && !zuege.is_empty() && !roh_hat_kontext_kopf(roh) {
                zuege.clear();
            }
            bisher_nur_lokal = false;
        }
        let teile = verlaufsauftrag(roh);
        let nutzer = kalnor_security::filtern(teile.eingabe.trim());
        // Auch spaetere Antworten derselben Sitzung koennen interne Notizen
        // zitieren. Erst ein bereits externer Abschnitt beginnt ohne sie.
        if ziel_extern {
            let externer_abschnitt =
                lauf_backend.is_some_and(|backend| modelle::klasse_name(backend) == "external");
            interne_antworten = teile.notizen.intern || (interne_antworten && !externer_abschnitt);
        }
        let assistent = letzter_assistent_text(&ereignisse)
            .filter(|_| !interne_antworten)
            .map(|t| kalnor_security::filtern(t.trim()))
            .unwrap_or_default();
        // Abgeschlossener Compact-Checkpoint mit gueltiger Zusammenfassung:
        // alle aelteren Runden davor verwerfen und ab hier nur die kompakte
        // Zusammenfassung plus alle spaeteren Zuege weitergeben.
        if lauf.zustand == "succeeded" && ist_compact_auftrag(roh) && !assistent.is_empty() {
            zuege.clear();
            zuege.push(format!("[Compressed conversation state]\n{assistent}"));
            continue;
        }
        if nutzer.is_empty() && assistent.is_empty() {
            continue;
        }
        let mut teil = String::new();
        if !nutzer.is_empty() {
            teil.push_str("Nutzer: ");
            teil.push_str(&nutzer);
        }
        if !assistent.is_empty() {
            if !teil.is_empty() {
                teil.push('\n');
            }
            teil.push_str("Assistent: ");
            teil.push_str(&assistent);
        }
        zuege.push(teil);
    }
    let modell_info = ziel_modell.map(|m| format!(" ({m})")).unwrap_or_default();
    let kopf = format!(
        "{KONTEXT_KOPF_PRAEFIX}new section with {}{modell_info}]",
        ziel_backend.name()
    );
    if zuege.is_empty() {
        return Ok(kopf);
    }
    let hinweis_gekuerzt = "[... older turns truncated ...]";
    let reserve = kopf.chars().count() + hinweis_gekuerzt.chars().count() + 16;
    let budget = MAX_KONTEXT_ZEICHEN.saturating_sub(reserve);
    let mut ausgewaehlt: Vec<String> = Vec::new();
    let mut gesamt_zeichen = 0_usize;
    let mut gekuerzt = false;
    for zug in zuege.iter().rev() {
        let laenge = zug.chars().count();
        let trenner = if ausgewaehlt.is_empty() { 0 } else { 2 };
        if gesamt_zeichen + trenner + laenge <= budget {
            ausgewaehlt.push(zug.clone());
            gesamt_zeichen += trenner + laenge;
        } else if ausgewaehlt.is_empty() && budget > 0 {
            ausgewaehlt.push(kuerzen_zeichen(zug, budget));
            gekuerzt = zuege.len() > 1;
            break;
        } else {
            gekuerzt = true;
            break;
        }
    }
    ausgewaehlt.reverse();
    let mut aus = kopf;
    if gekuerzt {
        aus.push('\n');
        aus.push_str(hinweis_gekuerzt);
    }
    aus.push_str("\n\n");
    aus.push_str(&ausgewaehlt.join("\n\n"));
    Ok(aus)
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)]
pub(super) async fn notizen_fuer_auftrag(
    zustand: &AppState,
    pfad: &str,
    prompt: String,
    notes: Vec<String>,
    withheld_notes: Vec<String>,
    backend: Backend,
    klasse: &'static str,
    bestehende_zeichen: usize,
    auto_knowledge: bool,
) -> Result<(String, bool), Response> {
    let mut auto_ids = Vec::new();
    if auto_knowledge && notes.len() < 10 {
        let prompt_suche = prompt.clone();
        let mut ausschl = notes.clone();
        ausschl.extend(withheld_notes.iter().cloned());
        if let Ok(gefunden) = tokio::task::spawn_blocking(move || {
            wissen::auto_kontext_notizen(&prompt_suche, klasse, &ausschl)
        })
        .await
        {
            for id in gefunden {
                if notes.len() + auto_ids.len() >= 10 {
                    break;
                }
                auto_ids.push(id);
            }
        }
    }
    if notes.is_empty() && withheld_notes.is_empty() && auto_ids.is_empty() {
        return Ok((prompt, false));
    }
    let mit_auto = !auto_ids.is_empty();
    let mut gesamt_notes = notes.clone();
    gesamt_notes.extend(auto_ids);
    let prompt_auto = prompt.clone();
    let withheld_auto = withheld_notes.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        wissen::notiz_anhaenge::vorbereiten_notizen(
            &prompt_auto,
            &gesamt_notes,
            &withheld_auto,
            backend,
            klasse,
            bestehende_zeichen,
        )
    })
    .await;
    match ergebnis {
        Ok(Ok(vorbereitet)) => Ok((vorbereitet.prompt, true)),
        Ok(Err(_)) if mit_auto => {
            // Auto-attached notes must never break a user's prompt (e.g. due to size budget).
            if notes.is_empty() && withheld_notes.is_empty() {
                return Ok((prompt, false));
            }
            let fallback = tokio::task::spawn_blocking(move || {
                wissen::notiz_anhaenge::vorbereiten_notizen(
                    &prompt,
                    &notes,
                    &withheld_notes,
                    backend,
                    klasse,
                    bestehende_zeichen,
                )
            })
            .await;
            match fallback {
                Ok(Ok(vorbereitet)) => Ok((vorbereitet.prompt, true)),
                Ok(Err(fehler)) => {
                    Err(wissen::notiz_anhaenge::fehlerantwort(zustand, pfad, fehler))
                }
                Err(_) => Err(json_fehler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    MELDUNG_SERVERFEHLER,
                )),
            }
        }
        Ok(Err(fehler)) => Err(wissen::notiz_anhaenge::fehlerantwort(zustand, pfad, fehler)),
        Err(_) => Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        )),
    }
}

/// Regeln des Recherche-Modus beim Start: nur Gespraech ohne Projekt, nur eingeschaltet, nur
/// claude und codex (Gateway), keine anderen Werkzeuge und KEINE Anhaenge (ueber URLs koennten
/// private Dokumente abfliessen). Ergebnis im Fehlerfall: Status, Audit-Grund, Meldung.
pub(super) fn recherche_start_pruefen(
    ohne_projekt: bool,
    backend: Backend,
    andere_werkzeuge: bool,
    anhaenge: bool,
) -> Result<(), (StatusCode, &'static str, &'static str)> {
    if !ohne_projekt {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser with project",
            "Invalid input: research_browser is only available in conversations without a project",
        ));
    }
    if !allgemein::recherche_erlaubt() {
        return Err((
            StatusCode::FORBIDDEN,
            "research without project disabled",
            "Browser research is disabled for conversations without a project. Enable it under Settings -> Interface.",
        ));
    }
    if !matches!(backend, Backend::Claude | Backend::Codex) {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser backend",
            "Invalid input: browser research is only supported with claude and codex",
        ));
    }
    if andere_werkzeuge {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser with tools",
            "Invalid input: browser research cannot be combined with mcp or skills",
        ));
    }
    if anhaenge {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser with attachments",
            "Attachments and browser research cannot be combined: attachment contents could leak through URLs. Remove the attachments or disable browser research.",
        ));
    }
    Ok(())
}

pub(super) fn recherche_vorlauf_aktiv(
    gestartet: &kalnor_protocol::ereignis::LaufGestartet,
) -> bool {
    gestartet.mcp.as_deref() == Some(&[crate::recherche::SERVER.to_owned()][..])
        && gestartet.mcp_write.as_ref().is_none_or(Vec::is_empty)
}

/// Recherche im Folgeauftrag: `Ok(None)` heisst "nicht geerbt"; `Ok(Some(an))` mit Recherche, `an`
/// ist die aktuelle Einstellung. Geerbt wird sie vom Vorlauf (Zugriff none mit genau dem
/// Recherche-Server, nur so entsteht diese Kombination). Mitten im Gespraech einschalten geht nie
/// (`Err`): der bisherige Verlauf koennte private Inhalte (etwa Anhaenge) enthalten. Ist die
/// Einstellung inzwischen aus, bekommt der Folgeauftrag keinen Browser.
pub(super) fn recherche_folge_status(
    vorher: bool,
    gewuenscht: Option<bool>,
) -> Result<Option<bool>, ()> {
    match (vorher, gewuenscht) {
        (true, None | Some(true)) => Ok(Some(allgemein::recherche_erlaubt())),
        (false, Some(true)) => Err(()),
        _ => Ok(None),
    }
}
