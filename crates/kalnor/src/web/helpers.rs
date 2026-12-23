//! Pure ledger, activity, formatting, and validation helpers shared across `web` submodules.

use super::*;

pub(super) fn ledger_lesen(daten: &Path) -> Result<Option<SqliteLedger>, String> {
    match SqliteLedger::oeffnen_nur_lesen(daten.join("ledger.sqlite")) {
        Ok(ledger) => Ok(Some(ledger)),
        Err(LedgerFehler::Fehlt { .. }) => Ok(None),
        Err(fehler) => Err(fehler.to_string()),
    }
}

pub(super) fn lauf_start(
    ereignisse: &[Ereignis],
) -> Option<&kalnor_protocol::ereignis::LaufGestartet> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
}

pub(super) fn externer_backend_name(name: &str) -> &str {
    Backend::name_normalisiert(name)
}

pub(super) fn lauf_meta(ereignisse: &[Ereignis]) -> (String, Wert<String>, Wert<String>) {
    match lauf_start(ereignisse) {
        Some(gestartet) => (
            externer_backend_name(&gestartet.backend).to_owned(),
            gestartet.model.clone(),
            gestartet.cwd.clone(),
        ),
        None => ("unknown".to_owned(), Wert::Unbekannt, Wert::Unbekannt),
    }
}

/// `run_finished.failure` des Laufs mit deutscher Meldung (`message`); `null` ohne Fehlerursache.
pub(super) fn fehler_json(ereignisse: &[Ereignis]) -> Value {
    let Some(ursache) = crate::befehle::letzte_fehlerursache(ereignisse) else {
        return Value::Null;
    };
    let mut wert = serde_json::to_value(&ursache).unwrap_or(Value::Null);
    wert["message"] = json!(crate::fehlermeldung::meldung_jetzt(&ursache));
    wert
}

pub(super) fn dauer_ms(ereignisse: &[Ereignis], zustand: &str) -> Option<i64> {
    if !ist_terminal_zustand(zustand) {
        return None;
    }
    let von = konfig::parse_ts(&ereignisse.first()?.ts).ok()?;
    // Die Dauer endet mit `run_finished`. Spaeter angehaengte Ereignisse
    // (Uebernehmen, Verwerfen, Aufloesen) verlaengern sie nicht.
    let ende = ereignisse
        .iter()
        .rev()
        .find(|ereignis| matches!(ereignis.payload, Payload::RunFinished(_)))
        .or_else(|| ereignisse.last())?;
    let bis = konfig::parse_ts(&ende.ts).ok()?;
    i64::try_from((bis - von).whole_milliseconds()).ok()
}

pub(super) fn vorgaenger_id(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(aufgabe) => aufgabe.parent_run_id.clone(),
            _ => None,
        })
}

/// Ist der Lauf `id` eine Kette (Backend `chain`)?
pub(super) fn ist_ketten_lauf(ledger: &SqliteLedger, id: &str) -> bool {
    RunId::parse(id)
        .ok()
        .and_then(|run| ledger.ereignisse(&run).ok())
        .is_some_and(|e| crate::kette::anzeige::ist_kette(&e))
}

/// Die Kette, zu der ein Schrittlauf gehoert (`parent_run_id` ist eine Kette), sonst `None`.
pub(super) fn ketten_eltern(ledger: &SqliteLedger, ereignisse: &[Ereignis]) -> Option<String> {
    vorgaenger_id(ereignisse).filter(|eltern| ist_ketten_lauf(ledger, eltern))
}

/// Vorlauf einer Unterhaltung (`--follows`). Schrittlaeufe einer Kette sind keine
/// Folgeauftraege: ihr `parent_run_id` ist die Kette (siehe `ketten_eltern`).
pub(super) fn folge_vorgaenger(ledger: &SqliteLedger, ereignisse: &[Ereignis]) -> Option<String> {
    vorgaenger_id(ereignisse).filter(|eltern| !ist_ketten_lauf(ledger, eltern))
}

pub(super) fn auftrags_zugriff(ereignisse: &[Ereignis]) -> Value {
    let Some(access) = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(aufgabe) => aufgabe.access,
            _ => None,
        })
    else {
        return Value::Null;
    };
    match access {
        ZugriffArt::Kein => json!("none"),
        ZugriffArt::Lesen => json!("read"),
        ZugriffArt::Schreiben => json!("write"),
        ZugriffArt::Ausfuehren => json!("exec"),
    }
}

/// Liefert die Ereignisse des juengsten Laufs in `kette` (bis einschliesslich `aktueller_id`),
/// der ein `run_started` besitzt. Hat der aktuelle Lauf selbst `run_started`, werden dessen
/// Ereignisse direkt geliehen (kein Zusatz-Query).
pub(super) fn kette_start_ereignisse<'a>(
    ledger: &SqliteLedger,
    kette: &[String],
    aktueller_id: &str,
    aktuelle_ereignisse: &'a [Ereignis],
) -> std::borrow::Cow<'a, [Ereignis]> {
    if lauf_start(aktuelle_ereignisse).is_some() {
        return std::borrow::Cow::Borrowed(aktuelle_ereignisse);
    }
    let ende = kette
        .iter()
        .position(|id| id == aktueller_id)
        .unwrap_or(kette.len());
    for id in kette[..ende].iter().rev() {
        let Ok(rid) = RunId::parse(id) else {
            continue;
        };
        if let Ok(ereignisse) = ledger.ereignisse(&rid)
            && lauf_start(&ereignisse).is_some()
        {
            return std::borrow::Cow::Owned(ereignisse);
        }
    }
    std::borrow::Cow::Borrowed(aktuelle_ereignisse)
}

pub(super) fn lauf_fortsetzbar(daten: &Path, ereignisse: &[Ereignis], zustand: &str) -> bool {
    ist_terminal_zustand(zustand)
        && lauf_start(ereignisse).is_some_and(|gestartet| {
            gestartet.session_id.bekannt().is_some_and(|session| {
                !session.is_empty()
                    && (!Backend::parsen(Some(Backend::name_normalisiert(&gestartet.backend)))
                        .is_ok_and(Backend::ist_provider)
                        || (kalnor_workcopy::session_id_gueltig(session)
                            && daten
                                .join("sessions")
                                .join(format!("{session}.json"))
                                .is_file()))
            })
        })
}

pub(super) fn folge_konflikt(grund: &str) -> Response {
    folge_konflikt_mit_text(grund, "Lauf nicht fortsetzbar")
}

pub(super) fn folge_konflikt_mit_text(grund: &str, text: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error": text, "reason": grund, "code": grund})),
    )
        .into_response()
}

pub(super) fn token_gesamt(tokens: &TokenSummen) -> Value {
    let mut bekannt = 0_u64;
    let mut unbekannt = 0_u64;
    for feld in [
        &tokens.input_uncached,
        &tokens.cache_read,
        &tokens.cache_write,
        &tokens.output,
        &tokens.reasoning,
    ] {
        bekannt = bekannt.saturating_add(feld.bekannt);
        unbekannt = unbekannt.saturating_add(feld.unbekannt);
    }
    json!({"known": bekannt, "unknown": unbekannt})
}

pub(super) fn token_kennzahlen(
    ereignisse: &[Ereignis],
    tokens: &TokenSummen,
) -> Result<Value, String> {
    let dauer_ms_summe: u64 = ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Usage(nutzung) => nutzung
                .duration_ms
                .as_ref()
                .and_then(|wert| wert.bekannt())
                .copied(),
            _ => None,
        })
        .sum();
    let anfragen = ereignisse
        .iter()
        .filter(|ereignis| matches!(ereignis.payload, Payload::Usage(_)))
        .count() as u64;
    let ausgabe_pro_s = if dauer_ms_summe > 0 {
        Some(tokens.output.bekannt as f64 * 1000.0 / dauer_ms_summe as f64)
    } else {
        None
    };
    crate::befehle::bericht_json(&json!({
        "input": tokens.input_uncached,
        "cache_read": tokens.cache_read,
        "cache_write": tokens.cache_write,
        "output": tokens.output,
        "reasoning": tokens.reasoning,
        "output_per_s": ausgabe_pro_s,
        "requests": anfragen,
    }))
    .map_err(|fehler| fehler.to_string())
}

struct BeziehungsDaten {
    ist_kette: HashSet<String>,
    /// `run_id` -> `(parent_run_id, ts, title_preview)`
    kinder_roh: HashMap<String, (String, String, String)>,
}

fn beziehungs_daten(ledger: &SqliteLedger) -> Result<BeziehungsDaten, String> {
    let ereignisse = ledger
        .beziehungs_ereignisse()
        .map_err(|fehler| fehler.to_string())?;
    let mut ist_kette = HashSet::new();
    let mut kinder_roh: HashMap<String, (String, String, String)> = HashMap::new();
    let mut frueheste_ts: HashMap<String, String> = HashMap::new();
    for e in &ereignisse {
        let rid = e.run_id.as_str();
        frueheste_ts
            .entry(rid.to_owned())
            .or_insert_with(|| e.ts.clone());
        match &e.payload {
            Payload::RunStarted(g) if g.backend == "chain" => {
                ist_kette.insert(rid.to_owned());
            }
            Payload::TaskSubmitted(aufgabe) => {
                if let Some(eltern) = &aufgabe.parent_run_id {
                    let ts = frueheste_ts
                        .get(rid)
                        .cloned()
                        .unwrap_or_else(|| e.ts.clone());
                    let vorschau = auftrags_titel_aus_prompt(&aufgabe.prompt)
                        .map(|t| kalnor_security::filtern(&t))
                        .unwrap_or_default();
                    kinder_roh
                        .entry(rid.to_owned())
                        .or_insert_with(|| (eltern.clone(), ts, vorschau));
                }
            }
            _ => {}
        }
    }
    Ok(BeziehungsDaten {
        ist_kette,
        kinder_roh,
    })
}

/// Vorfahrenkette von der Wurzel bis einschliesslich `run_id` (`[wurzel, ..., run_id]`).
pub(crate) fn vorfahren_ids(ledger: &SqliteLedger, run_id: &RunId) -> Result<Vec<String>, String> {
    let mut ids = vec![run_id.as_str().to_owned()];
    let mut aktuell = run_id.clone();
    loop {
        let ereignisse = ledger
            .ereignisse(&aktuell)
            .map_err(|fehler| fehler.to_string())?;
        let Some(vorgaenger) = folge_vorgaenger(ledger, &ereignisse) else {
            break;
        };
        let Ok(vorgaenger_id) = RunId::parse(&vorgaenger) else {
            break;
        };
        if ids.iter().any(|id| id == &vorgaenger) {
            break;
        }
        if ledger.zustand(&vorgaenger_id).is_err() {
            break;
        }
        ids.push(vorgaenger);
        aktuell = vorgaenger_id;
    }
    ids.reverse();
    Ok(ids)
}

/// Der adressierte Lauf bestimmt den Zweig. Nur unterhalb dieses Laufs
/// waehlt die Aufloesung jeweils das juengste direkte Kind.
pub(crate) fn kette_ids(ledger: &SqliteLedger, run_id: &RunId) -> Result<Vec<String>, String> {
    let mut ids = vorfahren_ids(ledger, run_id)?;
    let zustaende = ledger
        .alle_zustaende()
        .map_err(|fehler| fehler.to_string())?;
    let daten = beziehungs_daten(ledger)?;
    let mut kinder = Vec::new();
    for lauf in zustaende {
        let rid = lauf.run_id.as_str();
        if let Some((eltern, ts, _)) = daten.kinder_roh.get(rid)
            && !daten.ist_kette.contains(eltern)
        {
            kinder.push((eltern.clone(), ts.clone(), rid.to_owned()));
        }
    }
    while let Some((_, _, kind)) = kinder
        .iter()
        .filter(|(eltern, _, kind)| ids.last() == Some(eltern) && !ids.contains(kind))
        .max_by_key(|(_, ts, kind)| (ts, kind))
    {
        ids.push(kind.clone());
    }
    Ok(ids)
}

/// Loest den Gespraechspfad (optional gezielt ueber `branch`) sowie alle Verzweigungspunkte
/// (`branches`, Geschwister mit >= 2 Kindern am selben `parent_run_id`) auf.
pub(super) fn kette_und_zweige(
    ledger: &SqliteLedger,
    run_id: &RunId,
    branch: Option<&RunId>,
) -> Result<(Vec<String>, Vec<ZweigEintrag>), DetailFehler> {
    let vorfahren_basis = vorfahren_ids(ledger, run_id).map_err(DetailFehler::Intern)?;
    let wurzel = vorfahren_basis
        .first()
        .cloned()
        .ok_or_else(|| DetailFehler::Intern("Unterhaltung leer".to_owned()))?;

    let vorfahren_zweig = if let Some(branch_id) = branch {
        if ledger.zustand(branch_id).is_err() {
            return Err(DetailFehler::Ungueltig("Invalid input: branch"));
        }
        let pfad = vorfahren_ids(ledger, branch_id).map_err(DetailFehler::Intern)?;
        if pfad.first() != Some(&wurzel) {
            return Err(DetailFehler::Ungueltig(
                "Branch does not belong to this conversation",
            ));
        }
        Some(pfad)
    } else {
        None
    };

    let zustaende = ledger
        .alle_zustaende()
        .map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?;
    let daten = beziehungs_daten(ledger).map_err(DetailFehler::Intern)?;
    let mut kinder_nach_eltern: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    for lauf in zustaende {
        let rid = lauf.run_id.as_str();
        if let Some((eltern, ts, vorschau)) = daten.kinder_roh.get(rid)
            && !daten.ist_kette.contains(eltern)
        {
            kinder_nach_eltern.entry(eltern.clone()).or_default().push((
                ts.clone(),
                rid.to_owned(),
                vorschau.clone(),
            ));
        }
    }
    for liste in kinder_nach_eltern.values_mut() {
        liste.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    }

    let mut ids = vorfahren_zweig.unwrap_or(vorfahren_basis);
    while let Some((_, kind, _)) = ids
        .last()
        .and_then(|aktuell| kinder_nach_eltern.get(aktuell))
        .and_then(|liste| liste.iter().rev().find(|(_, kind, _)| !ids.contains(kind)))
    {
        ids.push(kind.clone());
    }

    let mut branches = Vec::new();
    let mut besucht = std::collections::HashSet::new();
    let mut stapel = std::collections::VecDeque::new();
    besucht.insert(wurzel.clone());
    stapel.push_back(wurzel);
    while let Some(eltern) = stapel.pop_front() {
        let Some(kinder) = kinder_nach_eltern.get(&eltern) else {
            continue;
        };
        if kinder.len() >= 2 {
            let total = kinder.len();
            for (i, (ts, child_id, vorschau)) in kinder.iter().enumerate() {
                branches.push(ZweigEintrag {
                    parent_run_id: eltern.clone(),
                    run_id: child_id.clone(),
                    index: i + 1,
                    total,
                    created_at: ts.clone(),
                    title_preview: vorschau.clone(),
                });
            }
        }
        for (_, child_id, _) in kinder {
            if besucht.insert(child_id.clone()) {
                stapel.push_back(child_id.clone());
            }
        }
    }

    Ok((ids, branches))
}

pub(super) fn auftrag(ereignisse: &[Ereignis]) -> Option<&str> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(aufgabe) => Some(aufgabe.prompt.as_str()),
            _ => None,
        })
}

/// Erzeugt die gekürzte Vorschau aus dem eigentlichen Auftrag für Desktop und CLI.
pub(crate) fn auftrags_titel_aus_prompt(roh: &str) -> Option<String> {
    verlaufsauftrag(roh)
        .eingabe
        .lines()
        .find(|zeile| !zeile.trim().is_empty())
        .map(|zeile| kuerzen_zeichen(zeile, 120))
}

pub(super) fn auftrags_titel(ereignisse: &[Ereignis]) -> Option<String> {
    auftrags_titel_aus_prompt(auftrag(ereignisse)?)
}

pub(super) fn zeitraum_json(
    bericht: &ZeitraumBericht,
    gemeldet: &FeldSumme,
) -> Result<Value, String> {
    crate::befehle::bericht_json(&json!({
        "run_count": bericht.anzahl_laeufe,
        "request_count": bericht.anzahl_requests,
        "duplicates_discarded": bericht.verworfen_duplikate,
        "tokens": bericht.tokens,
        "cost": bericht.kosten,
        "reported_run_cost": gemeldet,
    }))
    .map_err(|fehler| fehler.to_string())
}

pub(super) fn kuerzen_zeichen(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut gekuerzt: String = text.chars().take(max.saturating_sub(3)).collect();
    gekuerzt.push_str("...");
    gekuerzt
}

#[derive(Default)]
struct AufgabenZustand {
    id: String,
    titel: String,
    active_form: Option<String>,
    status: String,
}

pub(super) fn normalisiere_aufgaben_status(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" => "done",
        "in_progress" | "running" | "working" => "in_progress",
        "skipped" | "cancelled" | "canceled" => "skipped",
        "failed" | "error" => "failed",
        _ => "pending",
    }
}

pub(super) fn swarm_anzahl_aus_add(input: &Value) -> u64 {
    if let Some(n) = input.get("n").and_then(Value::as_u64)
        && n > 1
    {
        return n.min(20);
    }
    if let Some(tasks) = input.get("tasks").and_then(Value::as_array)
        && !tasks.is_empty()
    {
        return (tasks.len() as u64).min(20);
    }
    1
}

pub(super) fn arbeitslabel_fuer_aufruf(name: &str, input: &Value) -> String {
    let text = match name {
        "send_message" | "SendMessage" | "send_input" => {
            let ziel = input
                .get("Recipient")
                .or_else(|| input.get("to"))
                .or_else(|| input.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Subagent");
            format!("Nachricht an {ziel}")
        }
        "swarm" => {
            let aktion = input.get("action").and_then(Value::as_str).unwrap_or("");
            let ziel = input
                .get("name")
                .or_else(|| input.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (aktion, ziel) {
                ("add", Some(z)) => format!("Schwarm: {z}"),
                ("title", Some(z)) => format!("Schwarm: {z}"),
                ("kill", Some(z)) => format!("Beendet {z}"),
                _ => "Schwarm-Aktion".to_owned(),
            }
        }
        "invoke_subagent" | "Agent" | "Task" | "spawn_agent" | "collab_agent" => {
            let rolle = input
                .get("Role")
                .or_else(|| input.get("role"))
                .or_else(|| input.get("description"))
                .or_else(|| input.get("name"))
                .or_else(|| input.get("subagent_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Subagent");
            format!("Subagent: {rolle}")
        }
        "execute_command" | "run_command" => {
            let cmd = input
                .get("CommandLine")
                .or_else(|| input.get("command"))
                .or_else(|| input.get("befehl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match cmd {
                Some(c) => format!("$ {c}"),
                None => "Befehl läuft".to_owned(),
            }
        }
        _ => name.to_owned(),
    };
    kuerzen_zeichen(&text, 96)
}

pub(super) fn aktivitaets_kurzstand(ereignisse: &[Ereignis], lauf_aktiv: bool) -> Value {
    let kollaboration = codex_kollaboration::Projektion::lesen(ereignisse);
    let fertige_calls: std::collections::HashSet<&str> = ereignisse
        .iter()
        .filter_map(|ev| match kollaboration.payload(ev) {
            Payload::ToolResult(erg) if !erg.call_id.is_empty() => Some(erg.call_id.as_str()),
            _ => None,
        })
        .collect();

    let mut aufgaben: Vec<AufgabenZustand> = Vec::new();
    let mut naechste_task_id: u64 = 1;
    let mut subagents_total = kollaboration.anzahl();
    let mut subagents_active = if lauf_aktiv { kollaboration.aktiv() } else { 0 };
    let mut swarm_aktive: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut swarm_messages = kollaboration.nachrichten();
    let mut letzter_laufender_aufruf: Option<String> = None;
    let mut letzter_aufruf_label: Option<String> = None;

    for ev in ereignisse {
        let Payload::ToolCall(aufruf) = kollaboration.payload(ev) else {
            continue;
        };
        let name = aufruf.name.as_str();
        let input = &aufruf.input;
        let call_fertig =
            !aufruf.call_id.is_empty() && fertige_calls.contains(aufruf.call_id.as_str());
        let label = arbeitslabel_fuer_aufruf(name, input);
        letzter_set(&mut letzter_aufruf_label, label.clone());
        if !call_fertig {
            letzter_set(&mut letzter_laufender_aufruf, label);
        }

        if kollaboration.eigener_aufruf(name) {
            continue;
        }
        match name {
            "update_steps" | "update_plan" => {
                if let Some(steps) = input.get("steps").and_then(Value::as_array) {
                    aufgaben.clear();
                    for (idx, step) in steps.iter().enumerate() {
                        let Some(obj) = step.as_object() else {
                            continue;
                        };
                        let titel = obj
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let status = normalisiere_aufgaben_status(
                            obj.get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("pending"),
                        )
                        .to_owned();
                        aufgaben.push(AufgabenZustand {
                            id: format!("s-{}", idx + 1),
                            titel,
                            active_form: None,
                            status,
                        });
                    }
                }
            }
            "TodoWrite" => {
                if let Some(todos) = input.get("todos").and_then(Value::as_array) {
                    aufgaben.clear();
                    for (idx, todo) in todos.iter().enumerate() {
                        let Some(obj) = todo.as_object() else {
                            continue;
                        };
                        let titel = obj
                            .get("content")
                            .or_else(|| obj.get("title"))
                            .or_else(|| obj.get("subject"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let active_form = obj
                            .get("activeForm")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let status = normalisiere_aufgaben_status(
                            obj.get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("pending"),
                        )
                        .to_owned();
                        aufgaben.push(AufgabenZustand {
                            id: obj
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("t-{}", idx + 1)),
                            titel,
                            active_form,
                            status,
                        });
                    }
                }
            }
            "TaskCreate" => {
                let id = input
                    .get("taskId")
                    .or_else(|| input.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let s = naechste_task_id.to_string();
                        naechste_task_id = naechste_task_id.saturating_add(1);
                        s
                    });
                let titel = input
                    .get("subject")
                    .or_else(|| input.get("title"))
                    .or_else(|| input.get("description"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                let active_form = input
                    .get("activeForm")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let status = normalisiere_aufgaben_status(
                    input
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending"),
                )
                .to_owned();
                aufgaben.push(AufgabenZustand {
                    id,
                    titel,
                    active_form,
                    status,
                });
            }
            "TaskUpdate" => {
                let ziel_id =
                    input
                        .get("taskId")
                        .or_else(|| input.get("id"))
                        .and_then(|v| match v {
                            Value::String(s) => Some(s.trim().to_owned()),
                            Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        });
                if let Some(ziel) = ziel_id
                    && let Some(eintrag) = aufgaben.iter_mut().find(|a| a.id == ziel)
                {
                    if let Some(status) = input.get("status").and_then(Value::as_str) {
                        if status.trim().eq_ignore_ascii_case("deleted") {
                            aufgaben.retain(|a| a.id != ziel);
                            continue;
                        }
                        eintrag.status = normalisiere_aufgaben_status(status).to_owned();
                    }
                    if let Some(titel) = input
                        .get("subject")
                        .or_else(|| input.get("title"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        eintrag.titel = titel.to_owned();
                    }
                    if let Some(af) = input
                        .get("activeForm")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        eintrag.active_form = Some(af.to_owned());
                    }
                }
            }
            "TaskStop" => {
                let ziel_id = input
                    .get("task_id")
                    .or_else(|| input.get("taskId"))
                    .or_else(|| input.get("id"))
                    .and_then(|v| match v {
                        Value::String(s) => Some(s.trim().to_owned()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    });
                if let Some(ziel) = ziel_id
                    && let Some(eintrag) = aufgaben.iter_mut().find(|a| a.id == ziel)
                {
                    eintrag.status = "skipped".to_owned();
                }
            }
            "subagent_info" => {
                let anzahl = input
                    .get("subagents")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
                    .unwrap_or(1);
                subagents_total = subagents_total.saturating_add(anzahl);
                if lauf_aktiv && !call_fertig {
                    subagents_active = subagents_active.saturating_add(anzahl);
                }
            }
            "invoke_subagent" | "Agent" | "Task" | "spawn_agent" | "collab_agent" => {
                let anzahl = input
                    .get("subagents")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
                    .unwrap_or(1);
                subagents_total = subagents_total.saturating_add(anzahl);
                if lauf_aktiv && !call_fertig {
                    subagents_active = subagents_active.saturating_add(anzahl);
                }
                swarm_messages = swarm_messages.saturating_add(1);
            }
            "send_message" | "SendMessage" | "send_input" | "manage_subagents" => {
                swarm_messages = swarm_messages.saturating_add(1);
            }
            "swarm" => {
                let aktion = input.get("action").and_then(Value::as_str).unwrap_or("");
                match aktion {
                    "add" => {
                        let anzahl = swarm_anzahl_aus_add(input);
                        subagents_total = subagents_total.saturating_add(anzahl);
                        let basis = input
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("worker");
                        if anzahl > 1 {
                            for i in 1..=anzahl {
                                swarm_aktive.insert(format!("{basis}-{i}"));
                            }
                        } else {
                            swarm_aktive.insert(basis.to_owned());
                        }
                        swarm_messages = swarm_messages.saturating_add(1);
                    }
                    "kill" => {
                        if let Some(ziel) = input.get("name").and_then(Value::as_str) {
                            swarm_aktive.remove(ziel.trim());
                        }
                        swarm_messages = swarm_messages.saturating_add(1);
                    }
                    "model" | "title" => {
                        swarm_messages = swarm_messages.saturating_add(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if lauf_aktiv {
        subagents_active = subagents_active.saturating_add(swarm_aktive.len() as u64);
    }

    let tasks_total = aufgaben.len() as u64;
    let tasks_done = aufgaben.iter().filter(|a| a.status == "done").count() as u64;
    let active_task = aufgaben
        .iter()
        .find(|a| a.status == "in_progress")
        .and_then(|a| {
            let text = a.active_form.as_deref().unwrap_or(a.titel.as_str()).trim();
            if text.is_empty() {
                None
            } else {
                Some(kuerzen_zeichen(text, 96))
            }
        });

    let working_label = if lauf_aktiv {
        active_task
            .clone()
            .or(letzter_laufender_aufruf)
            .or(letzter_aufruf_label)
    } else {
        None
    };

    json!({
        "tasks_done": tasks_done,
        "tasks_total": tasks_total,
        "active_task": active_task,
        "subagents_total": subagents_total,
        "subagents_active": subagents_active,
        "swarm_messages": swarm_messages,
        "working_label": working_label,
    })
}

pub(super) fn letzter_set(ziel: &mut Option<String>, wert: String) {
    if !wert.is_empty() {
        *ziel = Some(wert);
    }
}

pub(super) fn pruefe_cwd(wert: &str, home: &Path, daten: &Path) -> Result<PathBuf, String> {
    let pfad = Path::new(wert);
    if !pfad.is_absolute() {
        return Err("cwd muss ein absoluter Pfad sein".to_owned());
    }
    if pfad
        .components()
        .any(|teil| matches!(teil, std::path::Component::ParentDir))
    {
        return Err("cwd darf kein .. enthalten".to_owned());
    }
    let home_kanonisch =
        std::fs::canonicalize(home).map_err(|_| "HOME ist nicht kanonisierbar".to_owned())?;
    let daten_kanonisch = std::fs::canonicalize(daten)
        .map_err(|_| "KALNOR_DATA ist nicht kanonisierbar".to_owned())?;
    let kanonisch = std::fs::canonicalize(pfad)
        .map_err(|_| "cwd ist kein existierendes Verzeichnis".to_owned())?;
    if !kanonisch.is_dir() {
        return Err("cwd ist kein Verzeichnis".to_owned());
    }
    if kanonisch == home_kanonisch {
        return Err("cwd darf nicht $HOME sein".to_owned());
    }
    if !kanonisch.starts_with(&home_kanonisch) {
        return Err("cwd muss unter $HOME liegen".to_owned());
    }
    let relativ = kanonisch
        .strip_prefix(&home_kanonisch)
        .map_err(|_| "cwd liegt nicht unter $HOME".to_owned())?;
    if relativ.components().any(|teil| {
        matches!(teil, std::path::Component::Normal(name) if name.to_string_lossy().starts_with('.'))
    }) {
        return Err("cwd enthaelt einen versteckten Pfadbestandteil".to_owned());
    }
    if kanonisch == daten_kanonisch || kanonisch.starts_with(&daten_kanonisch) {
        return Err("cwd darf nicht KALNOR_DATA sein oder darin liegen".to_owned());
    }
    // Dieselben geschuetzten Pfade, an denen `kalnor run` spaeter abbricht (Huelle,
    // Schreibwurzeln): hier vorab, damit der Dialog den Grund nennt statt nur
    // "Start fehlgeschlagen". Abgelehnt wird nur ein cwd in oder gleich einem geschuetzten
    // Pfad; enthaelt der Ordner einen, blendet die Huelle ihn aus.
    let geschuetzt = crate::konfig::geschuetzte_pfade()
        .map_err(|_| "geschützte Pfade nicht bestimmbar".to_owned())?;
    for (name, pfad) in &geschuetzt {
        let pfad = std::fs::canonicalize(pfad).unwrap_or_else(|_| pfad.clone());
        if kanonisch.starts_with(&pfad) {
            return Err(format!(
                "{CWD_GESCHUETZT_PRAEFIX}: {name} ({})",
                pfad.display()
            ));
        }
    }
    Ok(kanonisch)
}

pub(super) fn umgebung_gesetzt(variable: &str) -> bool {
    std::env::var(variable).is_ok_and(|wert| !wert.is_empty())
}

pub(super) fn zufalls_hex(anzahl_bytes: usize) -> Result<String, WebFehler> {
    Ok(kalnor_security::crypto::random_hex(anzahl_bytes)?)
}
