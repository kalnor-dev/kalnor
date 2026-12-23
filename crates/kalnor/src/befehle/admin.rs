//! Anbieter-, Einstellungs-, Lokalmodell-, Nutzungs- und Kontingentbefehle.

use crate::{fehler::Fehler, konfig, lokal};

use super::jetzt_unix;

/// `kalnor provider list|show|check`: Anbieter-Registry, nur lesend, ohne Netz.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck, wenn die Registry nicht geladen werden kann oder der Anbieter unbekannt ist.
pub fn provider(args: crate::cli::ProviderArgs) -> Result<i32, Fehler> {
    use crate::anbieter::{Ansicht, pruefung_fehler_json};
    use crate::cli::ProviderBefehl;
    let ansicht = match Ansicht::laden() {
        Ok(ansicht) => ansicht,
        Err(text) => {
            // `check` meldet eine ungueltige Registry als Bericht (Exitcode 2); list und show
            // brechen mit der Meldung ab. Kein Rueckfall auf die eingebettete Registry.
            if let ProviderBefehl::Check(check) = &args.befehl {
                if check.json {
                    println!("{}", pruefung_fehler_json(&text));
                } else {
                    println!(
                        "Registry: FEHLER {}\nErgebnis: nicht in Ordnung",
                        crate::terminal::meldung_sicher(&text)
                    );
                }
                return Ok(2);
            }
            return Err(Fehler::Bedienung(text));
        }
    };
    match args.befehl {
        ProviderBefehl::List(liste) => {
            if liste.json {
                println!("{}", ansicht.liste_json());
            } else {
                print!("{}", ansicht.liste_text());
            }
            Ok(0)
        }
        ProviderBefehl::Show(zeige) => {
            if !ansicht
                .registry
                .eintraege()
                .iter()
                .any(|e| e.anbieter.id == zeige.id)
            {
                let bekannt: Vec<&str> = ansicht
                    .registry
                    .eintraege()
                    .iter()
                    .map(|e| e.anbieter.id.as_str())
                    .collect();
                return Err(Fehler::Bedienung(format!(
                    "provider show: unbekannter Anbieter (bekannt: {})",
                    bekannt.join(", ")
                )));
            }
            if zeige.json {
                if let Some(wert) = ansicht.zeige_json(&zeige.id) {
                    println!("{wert}");
                }
            } else if let Some(text) = ansicht.zeige_text(&zeige.id) {
                print!("{text}");
            }
            Ok(0)
        }
        ProviderBefehl::Check(check) => {
            if check.json {
                println!("{}", ansicht.pruefung_json());
            } else {
                print!("{}", ansicht.pruefung_text());
            }
            Ok(if ansicht.pruefung_json()["ok"] == true {
                0
            } else {
                2
            })
        }
    }
}

/// `kalnor settings [help|check]`: Lagebild der Einstellungen. Nur lesend; `check` fragt genau
/// ein Backend ab und schreibt dafuer eine Beobachtung ins Ledger.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei unbekanntem Backend, Datenordner- oder Unterbefehlsfehler.
pub fn settings(args: crate::cli::SettingsArgs) -> Result<i32, Fehler> {
    use crate::cli::SettingsBefehl;
    use crate::einstellungen::uebersicht;
    use crate::kontingente::{ProbeKategorie, pruefen};
    match args.befehl {
        None => {
            let lagebild = uebersicht::erzeugen(&konfig::daten_verzeichnis_lesend()?, args.refresh);
            if args.json {
                println!("{}", lagebild.json);
            } else {
                print!("{}", lagebild.text());
            }
            Ok(0)
        }
        Some(SettingsBefehl::Help(hilfe)) => {
            let unbekannt = || {
                Fehler::Bedienung(format!(
                    "settings help: unbekanntes Backend (bekannt: {})",
                    uebersicht::hilfe_namen().join(", ")
                ))
            };
            if hilfe.json {
                println!(
                    "{}",
                    uebersicht::hilfe_json(&hilfe.backend).ok_or_else(unbekannt)?
                );
            } else {
                print!(
                    "{}",
                    uebersicht::hilfe_text(&hilfe.backend).ok_or_else(unbekannt)?
                );
            }
            Ok(0)
        }
        Some(SettingsBefehl::Adopt(plan)) => crate::einstellungen::befehl::adopt(&plan),
        Some(SettingsBefehl::Apply(apply)) => crate::einstellungen::befehl::apply(&apply),
        Some(SettingsBefehl::History(verlauf)) => crate::einstellungen::befehl::history(&verlauf),
        Some(SettingsBefehl::Undo(zurueck)) => crate::einstellungen::befehl::undo(&zurueck),
        Some(SettingsBefehl::Optimize(opt)) => crate::einstellungen::befehl::optimize(&opt),
        Some(SettingsBefehl::Hardware(hw)) => {
            let bild = crate::einstellungen::hardware::erkennen_gespeichert(hw.gpu, hw.refresh);
            if hw.json {
                println!("{}", bild.json());
            } else {
                print!("{}", bild.text());
            }
            Ok(0)
        }
        Some(SettingsBefehl::Check(check)) => {
            if !uebersicht::backend_bekannt(&check.backend) {
                return Err(Fehler::Bedienung(format!(
                    "settings check: unbekanntes Backend (bekannt: {})",
                    uebersicht::hilfe_namen().join(", ")
                )));
            }
            let daten = konfig::daten_verzeichnis_lesend()?;
            match pruefen(&daten, &check.backend) {
                Ok(ergebnis) => {
                    if check.json {
                        println!("{}", uebersicht::probe_json(&ergebnis));
                    } else {
                        println!(
                            "{}: {} ({})",
                            ergebnis.backend,
                            uebersicht::probe_text(&ergebnis),
                            ergebnis.kategorie.name()
                        );
                    }
                    Ok(i32::from(ergebnis.kategorie != ProbeKategorie::Ok))
                }
                Err(ablehnung) => {
                    if matches!(
                        ablehnung,
                        crate::kontingente::ProbeAblehnung::NichtUnterstuetzt
                    ) {
                        if check.json {
                            println!("{}", uebersicht::ablehnung_json(&check.backend, ablehnung));
                            return Ok(2);
                        }
                        return Err(Fehler::Bedienung(format!(
                            "settings check: {}",
                            uebersicht::ablehnung_text(&check.backend, ablehnung)
                        )));
                    }
                    if check.json {
                        println!("{}", uebersicht::ablehnung_json(&check.backend, ablehnung));
                    } else {
                        println!(
                            "{}: {} ({})",
                            check.backend,
                            uebersicht::ablehnung_text(&check.backend, ablehnung),
                            ablehnung.code()
                        );
                    }
                    Ok(1)
                }
            }
        }
    }
}

/// Menschenlesbare Kurzform der Kontingentwerte (Guthaben, Fenster, lokal).
/// Lesbarer Name eines Claude-Fensters; unbekannte Schluessel werden abgeleitet.
pub(super) fn fenster_anzeigename(schluessel: &str) -> String {
    let (basis, rest) = match schluessel.split_once('_') {
        Some(("seven", rest)) => match rest.strip_prefix("day") {
            Some(modell) => ("Woche", modell.trim_start_matches('_')),
            None => return schluessel.to_owned(),
        },
        _ => match schluessel {
            "five_hour" => return "5 h".to_owned(),
            _ => return schluessel.replace('_', " "),
        },
    };
    if rest.is_empty() {
        return basis.to_owned();
    }
    let modell: Vec<String> = rest
        .split('_')
        .map(|teil| {
            let mut zeichen = teil.chars();
            zeichen.next().map_or_else(String::new, |erstes| {
                erstes.to_uppercase().collect::<String>() + zeichen.as_str()
            })
        })
        .collect();
    format!("{basis} · {}", modell.join(" "))
}

pub(crate) fn kontingent_werte_text(werte: &serde_json::Value, jetzt: u64) -> String {
    let mut teile = Vec::new();
    kontingent_fenster_anhaengen(werte, jetzt, &mut teile);
    kontingent_guthaben_anhaengen(werte, &mut teile);
    kontingent_server_anhaengen(werte, &mut teile);
    if teile.is_empty() {
        "keine Werte".to_owned()
    } else {
        teile.join(", ")
    }
}

fn kontingent_reset_text(wert: Option<&serde_json::Value>, jetzt: u64) -> String {
    match wert.and_then(serde_json::Value::as_u64) {
        Some(zeit) if zeit > jetzt => {
            let minuten = (zeit - jetzt) / 60;
            if minuten >= 24 * 60 {
                format!("Reset in {} Tg.", minuten / (24 * 60))
            } else if minuten >= 60 {
                format!("Reset in {} h {} min", minuten / 60, minuten % 60)
            } else {
                format!("Reset in {minuten} min")
            }
        }
        Some(_) => "Reset vorbei".to_owned(),
        None => "Reset unbekannt".to_owned(),
    }
}

fn kontingent_betrag_text(wert: Option<&serde_json::Value>, waehrung: &str) -> String {
    match wert.and_then(serde_json::Value::as_u64) {
        Some(mikro) => format!(
            "{},{:02} {waehrung}",
            mikro / 1_000_000,
            (mikro % 1_000_000) / 10_000
        ),
        None => format!("unbekannt {waehrung}"),
    }
}

fn kontingent_fenster_anhaengen(werte: &serde_json::Value, jetzt: u64, teile: &mut Vec<String>) {
    use serde_json::Value;
    for (schluessel, name) in [("primary", "5 h"), ("secondary", "Woche")] {
        if let Some(fenster) = werte.get(schluessel) {
            let prozent = fenster
                .get("used_per_mille")
                .and_then(Value::as_u64)
                .map_or("?".to_owned(), |promille| (promille / 10).to_string());
            teile.push(format!(
                "{name}: {prozent} % ({})",
                kontingent_reset_text(fenster.get("resets_at"), jetzt)
            ));
        }
    }
    if let Some(plan) = werte.get("plan_type").and_then(Value::as_str) {
        teile.push(format!("Plan {plan}"));
    }
    for topf in werte
        .get("buckets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = topf.get("id").and_then(Value::as_str).unwrap_or("?");
        if id == "codex" {
            continue;
        }
        let name = topf.get("name").and_then(Value::as_str).unwrap_or(id);
        for (schluessel, kurz) in [("primary", "5 h"), ("secondary", "Woche")] {
            if let Some(promille) = topf
                .pointer(&format!("/{schluessel}/used_per_mille"))
                .and_then(Value::as_u64)
            {
                teile.push(format!("{name} {kurz}: {} %", promille / 10));
            }
        }
    }
    for fenster in werte
        .get("windows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(schluessel) = fenster.get("window").and_then(Value::as_str) else {
            continue;
        };
        let prozent = fenster
            .get("utilization")
            .and_then(Value::as_u64)
            .map_or("?".to_owned(), |promille| (promille / 10).to_string());
        teile.push(format!(
            "{}: {prozent} % ({})",
            fenster_anzeigename(schluessel),
            kontingent_reset_text(fenster.get("resets_at"), jetzt)
        ));
    }
    if let Some(liste) = werte.as_array() {
        for fenster in liste {
            let status = fenster.get("status").and_then(Value::as_str).unwrap_or("?");
            teile.push(format!(
                "{status} ({})",
                kontingent_reset_text(fenster.get("resets_at"), jetzt)
            ));
        }
    }
}

fn kontingent_guthaben_anhaengen(werte: &serde_json::Value, teile: &mut Vec<String>) {
    use serde_json::Value;
    if let Some(guthaben) = werte.get("balances").and_then(Value::as_array) {
        for eintrag in guthaben {
            let waehrung = eintrag
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or("?");
            teile.push(format!(
                "Guthaben {}",
                kontingent_betrag_text(eintrag.get("total_balance"), waehrung)
            ));
        }
    }
    if let Some(verfuegbar) = werte.get("available_balance") {
        let waehrung = werte.get("currency").and_then(Value::as_str).unwrap_or("?");
        teile.push(format!(
            "Guthaben {}",
            kontingent_betrag_text(Some(verfuegbar), waehrung)
        ));
    }
    if werte.get("buckets").is_none()
        && werte.get("primary").is_none()
        && let Some(credits) = werte.get("credits").and_then(|c| {
            c.as_u64().or_else(|| {
                c.get("balance").and_then(|b| {
                    b.as_u64()
                        .or_else(|| b.as_str().and_then(|s| s.parse::<u64>().ok()))
                })
            })
        })
    {
        teile.push(format!("{} Credits", crate::bericht::zahl_de(credits)));
    }
}

fn kontingent_server_anhaengen(werte: &serde_json::Value, teile: &mut Vec<String>) {
    use serde_json::Value;
    if let Some(server) = werte.get("servers").and_then(Value::as_array) {
        for eintrag in server {
            let name = eintrag.get("name").and_then(Value::as_str).unwrap_or("?");
            if eintrag.get("reachable").and_then(Value::as_bool) == Some(true) {
                let geladen = eintrag
                    .get("loaded")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                teile.push(format!("{name}: erreichbar, {geladen} geladen"));
            } else {
                teile.push(format!("{name}: nicht erreichbar"));
            }
        }
    } else if werte.get("reachable").and_then(Value::as_bool) == Some(true) {
        let anzahl = werte
            .get("models")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        teile.push(format!("erreichbar, {anzahl} Modell(e) geladen"));
    }
}

pub(super) fn hinzu_wort(hinzu: lokal::Hinzu) -> &'static str {
    match hinzu {
        lokal::Hinzu::Neu => "eingetragen",
        lokal::Hinzu::Ersetzt => "ersetzt",
    }
}

/// Fuehrt `kalnor local list|add|remove` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigen Parametern, unbekanntem Server oder Dateisystem-/Laufzeitfehlern.
pub fn local(args: crate::cli::LocalArgs) -> Result<i32, Fehler> {
    use crate::cli::LocalBefehl;
    match args.befehl {
        LocalBefehl::List(liste) => {
            let stati = lokal::status_alle()?;
            if liste.json {
                println!(
                    "{}",
                    crate::terminal::json_zeile(&lokal::liste_json(&stati))?
                );
            } else {
                print!("{}", lokal::liste_text(&stati));
            }
        }
        LocalBefehl::Add(neu) => {
            if let Some(verwaltet) = neu.verwaltet.verwaltet()? {
                if neu.kind.as_deref().is_some_and(|art| art != "llamacpp") {
                    return Err(Fehler::Bedienung(
                        "local add: --model gibt es nur mit --kind llamacpp".to_owned(),
                    ));
                }
                if lokal::startliste_noetig() {
                    let server = crate::llama::befehl::verwalteten_server(
                        &neu.name,
                        neu.url,
                        verwaltet,
                        &[],
                    )?;
                    return crate::einstellungen::befehl::startliste_anlegen(server, neu.yes);
                }
                let (server, hinzu) = crate::llama::befehl::verwalteten_anlegen(
                    &neu.name,
                    neu.url,
                    verwaltet,
                    neu.replace,
                )?;
                // Name und Art sind validiert; der Pfadteil der Adresse ist es nicht.
                println!(
                    "local: {} (llamacpp, verwaltet) {}: {}",
                    server.name,
                    hinzu_wort(hinzu),
                    crate::terminal::terminal_sicher_zeile(&server.base_url)
                );
                return Ok(0);
            }
            let server = lokal::Server {
                name: neu.name,
                kind: neu.kind.unwrap_or_default(),
                base_url: neu.url.unwrap_or_default(),
                managed: None,
            };
            if lokal::startliste_noetig() {
                return crate::einstellungen::befehl::startliste_anlegen(server, neu.yes);
            }
            let hinzu = lokal::hinzufuegen(server.clone(), neu.replace)?;
            println!(
                "local: {} ({}) {}",
                server.name,
                server.kind,
                hinzu_wort(hinzu)
            );
        }
        LocalBefehl::Remove(weg) => {
            // Ein laufender verwalteter Server wird zuerst angehalten.
            if crate::llama::lauf::server_laden(&weg.name).is_ok_and(|s| s.managed.is_some()) {
                crate::llama::lauf::stop(&weg.name)?;
            }
            if lokal::entfernen(&weg.name)? {
                println!("local: {} entfernt", weg.name);
            } else {
                return Err(Fehler::Bedienung(format!(
                    "local: Server {} nicht in {}",
                    weg.name,
                    lokal::DATEI
                )));
            }
        }
        andere => return crate::llama::befehl::ausfuehren(andere),
    }
    Ok(0)
}

/// Datum `JJJJ-MM-TT` als deutsches `TT.MM.JJJJ`.
pub(super) fn tag_de(tag: &str) -> String {
    match tag.split('-').collect::<Vec<_>>().as_slice() {
        [j, m, t] => format!("{t}.{m}.{j}"),
        _ => tag.to_owned(),
    }
}

/// Fuehrt `kalnor usage check|import|archive|forget` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigen Eingaben, fehlender Bestaetigung, Archiv-, Sync- oder Serialisierungsfehlern.
pub fn usage(args: crate::cli::UsageArgs) -> Result<i32, Fehler> {
    use crate::cli::UsageBefehl;
    match args.befehl {
        UsageBefehl::Check(a) => crate::usage_check::ausfuehren(&a.datei, a.json),
        UsageBefehl::Import(a) => usage_import(a),
        UsageBefehl::Archive(a) => usage_archive(a),
        UsageBefehl::Forget(a) => usage_forget(a),
        UsageBefehl::Sync(a) => usage_sync(a),
        UsageBefehl::ImportLedger(a) => usage_import_ledger(a),
    }
}

fn usage_index() -> Result<std::path::PathBuf, Fehler> {
    konfig::daten_verzeichnis().map(|dir| dir.join("extern-usage.sqlite"))
}

fn usage_fehler(text: String) -> Fehler {
    Fehler::Bedienung(format!("usage: {text}"))
}

fn usage_import(a: crate::cli::UsageImportArgs) -> Result<i32, Fehler> {
    use crate::verbrauch_archiv as archiv;
    let index = usage_index()?;
    let bytes = archiv::lies_datei(&a.datei).map_err(usage_fehler)?;
    let ergebnis = archiv::importiere_bytes(&index, &bytes).map_err(usage_fehler)?;
    if a.json {
        println!("{}", serde_json::to_string(&ergebnis)?);
    } else {
        println!("Maschine: {}", ergebnis.machine);
        println!(
            "Zeilen: {} gelesen, {} gespeichert (je Agent, Tag und Modell)",
            crate::bericht::zahl_de(ergebnis.rows),
            crate::bericht::zahl_de(ergebnis.stored_rows)
        );
        println!(
            "Zeitraum: {} bis {}",
            tag_de(&ergebnis.from),
            tag_de(&ergebnis.to)
        );
        for (agent, summe) in &ergebnis.agents {
            println!(
                "  {agent}: {} Anfragen",
                crate::bericht::zahl_de(summe.requests)
            );
        }
    }
    Ok(0)
}

fn usage_archive(a: crate::cli::UsageArchiveArgs) -> Result<i32, Fehler> {
    let index = usage_index()?;
    let liste =
        match crate::extern_verbrauch::ExternIndex::oeffnen_lesend(&index).map_err(usage_fehler)? {
            Some(idx) => idx.archiv_liste().map_err(usage_fehler)?,
            None => Vec::new(),
        };
    if a.json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({"machines": liste}))?
        );
    } else if liste.is_empty() {
        println!("Kein Archiv importiert.");
    } else {
        for m in &liste {
            println!(
                "{}  {} bis {}  {} Zeilen  importiert {}",
                m.machine,
                tag_de(&m.from),
                tag_de(&m.to),
                crate::bericht::zahl_de(m.stored_rows),
                m.imported_at
            );
        }
    }
    Ok(0)
}

fn usage_forget(a: crate::cli::UsageForgetArgs) -> Result<i32, Fehler> {
    use crate::verbrauch_archiv as archiv;
    let index = usage_index()?;
    if !archiv::maschinenname_gueltig(&a.maschine) {
        return Err(usage_fehler("Maschinenname ungültig".to_owned()));
    }
    if !a.yes {
        return Err(usage_fehler(format!(
            "Archivzeilen von {} werden dauerhaft entfernt; zur Bestätigung --yes angeben",
            a.maschine
        )));
    }
    if !index.is_file() {
        return Err(usage_fehler(format!(
            "Maschine {} nicht im Archiv",
            a.maschine
        )));
    }
    let mut idx = crate::extern_verbrauch::ExternIndex::oeffnen(&index).map_err(usage_fehler)?;
    if idx.archiv_entfernen(&a.maschine).map_err(usage_fehler)? == 0 {
        return Err(usage_fehler(format!(
            "Maschine {} nicht im Archiv",
            a.maschine
        )));
    }
    println!("usage: Archiv von {} entfernt", a.maschine);
    Ok(0)
}

fn usage_sync(a: crate::cli::UsageSyncArgs) -> Result<i32, Fehler> {
    let konfig = match (a.path, a.machine) {
        (Some(pfad), maschine) => {
            let machine_id = match maschine {
                Some(m) => {
                    if !crate::usage_sync::maschine_gueltig(&m) {
                        return Err(usage_fehler(format!("Maschinenname ungültig: {m}")));
                    }
                    m
                }
                None => crate::usage_sync::aktuelle_maschine(),
            };
            let basis_git = crate::usage_sync::konfig_laden()
                .ok()
                .flatten()
                .is_some_and(|k| k.git_sync);
            crate::usage_sync::UsageSyncKonfig {
                pfad,
                machine_id,
                git_sync: basis_git,
            }
        }
        (None, maschine) => {
            let mut cfg = crate::usage_sync::konfig_laden()
                .map_err(usage_fehler)?
                .ok_or_else(|| {
                    usage_fehler(
                        "Kein `usage_sync` in `sources.json` konfiguriert und kein `--path` angegeben"
                            .to_owned(),
                    )
                })?;
            if let Some(m) = maschine {
                if !crate::usage_sync::maschine_gueltig(&m) {
                    return Err(usage_fehler(format!("Maschinenname ungültig: {m}")));
                }
                cfg.machine_id = m;
            }
            cfg
        }
    };
    let preise = konfig::preise_geladen()?;
    let daten = konfig::daten_verzeichnis()?;
    let ergebnis = crate::usage_sync::sync_ausfuehren(
        &daten,
        &konfig,
        a.from_ledger.as_deref(),
        a.no_git,
        &preise,
    )
    .map_err(usage_fehler)?;
    if a.json {
        println!("{}", serde_json::to_string(&ergebnis)?);
    } else {
        println!(
            "usage sync ({}): {} Zeilen in {} Datei(en) exportiert; {} fremde Maschine(n) ({} Zeilen) importiert",
            ergebnis.machine,
            ergebnis.exported_rows,
            ergebnis.exported_files,
            ergebnis.imported_machines.len(),
            ergebnis.imported_rows
        );
    }
    Ok(0)
}

fn usage_import_ledger(a: crate::cli::UsageImportLedgerArgs) -> Result<i32, Fehler> {
    let index = usage_index()?;
    let machine = a
        .machine
        .unwrap_or_else(|| format!("{}-historie", crate::usage_sync::aktuelle_maschine()));
    let preise = konfig::preise_geladen()?;
    let ergebnis = crate::usage_sync::import_ledger_in_archiv(&index, &a.datei, &machine, &preise)
        .map_err(usage_fehler)?;
    if a.json {
        println!("{}", serde_json::to_string(&ergebnis)?);
    } else {
        println!(
            "usage import-ledger ({}): {} Anfragen ({} Tageszeilen, {} bis {}) ins Verbrauchsarchiv übernommen",
            ergebnis.machine,
            crate::bericht::zahl_de(ergebnis.requests),
            crate::bericht::zahl_de(ergebnis.stored_rows),
            tag_de(&ergebnis.from),
            tag_de(&ergebnis.to)
        );
    }
    Ok(0)
}

/// Fuehrt `kalnor statusline` aus; scheitert nie.
///
/// # Errors
///
/// Gibt aktuell keinen Fehler zurueck (Signatur einheitlich mit den uebrigen Befehlen).
pub fn statusline() -> Result<i32, Fehler> {
    Ok(crate::statusline::ausfuehren())
}

pub(super) fn kontingent_zeile_ausgeben(
    eintrag: &crate::kontingente::BackendKontingent,
    jetzt: u64,
) {
    let status = match eintrag.status.as_str() {
        "ok" => "verfügbar",
        "low" => "knapp",
        "empty" => "leer",
        "exhausted" => "ausgeschöpft",
        _ => "unbekannt",
    };
    let alter = eintrag
        .age_seconds
        .map(|sekunden| format!("{sekunden} s alt"))
        .unwrap_or_else(|| "Alter unbekannt".to_owned());
    let grund = eintrag
        .error
        .as_deref()
        .map(|fehler| format!(" | {fehler}"))
        .unwrap_or_default();
    // Werte (Plan, Limitnamen, Waehrung) und Fehlertext stammen von Anbietern
    // und Codex: einzeilig filtern.
    println!(
        "{:<9} {:<13} {}  ({}, {}){}",
        eintrag.backend,
        status,
        crate::terminal::terminal_sicher_zeile(&kontingent_werte_text(&eintrag.values, jetzt)),
        eintrag.source,
        alter,
        crate::terminal::terminal_sicher_zeile(&grund)
    );
}

/// Fuehrt `kalnor quota` aus und gibt Kontingente fuer Backends und MCP-Dienste aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck, wenn Datenverzeichnis, Kontingentabfrage oder JSON-Ausgabe fehlschlaegt.
pub fn quota(args: crate::cli::QuotaArgs) -> Result<i32, Fehler> {
    let daten = konfig::daten_verzeichnis()?;
    let snapshot = crate::kontingente::Kontingente::neu(daten)
        .laden(args.refresh)
        .map_err(|fehler| Fehler::Bedienung(fehler.to_string()))?;
    // Ein Speicherproblem verhindert die Anzeige nicht, bleibt aber nie still (stderr; im JSON
    // zusaetzlich das Feld `hinweise`).
    for hinweis in &snapshot.hinweise {
        eprintln!(
            "Hinweis: {}",
            crate::terminal::terminal_sicher_zeile(hinweis)
        );
    }
    if args.json {
        println!("{}", serde_json::to_string(&snapshot)?);
    } else {
        let jetzt = jetzt_unix();
        for backend in &snapshot.backends {
            kontingent_zeile_ausgeben(backend, jetzt);
        }
        if !snapshot.services.is_empty() {
            println!();
            println!("MCP-Dienste");
            for service in &snapshot.services {
                kontingent_zeile_ausgeben(service, jetzt);
            }
        }
    }
    Ok(0)
}
