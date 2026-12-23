//! Ausfuehrung von `kalnor run` inkl. Routing, Gateway und Bildanhaengen.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::AuftragEingereicht;
use kalnor_protocol::{NeuesEreignis, Payload, RunId, ZugriffArt};
use kalnor_provider::{
    AnbieterProfil, AuthArt, HttpClient, ProviderLaufSpez, STANDARD_KONTEXT_FENSTER_TOKENS,
    TIMEOUT_STANDARD, WerkzeugKind, Zugriff, provider_lauf, session_id_gueltig, sitzung_laden,
    sitzungs_verzeichnis,
};
use kalnor_runner::{
    Abbruch, AgyLaufSpez, AgyProfil, ClaudeLaufSpez, ClaudeProfil, CodexLaufSpez, CodexProfil,
    CodexSandbox, Huelle, PidDatei, agy_lauf, claude_lauf, codex_lauf,
};
use kalnor_sandbox::{
    Auftragsdeklaration, Entscheidung, Vertraulichkeitsklasse, backend_zulaessig,
};
use kalnor_workcopy::Arbeitskopie;
use serde_json::json;

use crate::anbieter::Anbieter;
use crate::backend::Backend;
use crate::cli::RunArgs;
use crate::huelle::Projektion;
use crate::zugriff::{self, Stufe};
use crate::{agy, codex, fehler::Fehler, fehlermeldung, konfig, lokal, routing};

use super::status::{ist_terminal_zustand, letzte_fehlerursache, letzter_assistent_text};
use super::workcopy::{
    arbeitskopie_fuer_run_in_ledger, offene_aenderungen_anzahl, worktree_fuer_run_in_ledger,
};
use super::{
    Daten, LEASE_MS, STANDARD_MODELL, STANDARD_TIMEOUT, daten_nur_lesen_unter, daten_oeffnen,
    daten_oeffnen_unter, prompt_von_stdin, schreibe_stderr, schreibe_stdout,
};

/// Was `run` vor jedem Seiteneffekt geklaert hat.
#[allow(clippy::large_enum_variant)]
enum LaufPlan {
    Claude {
        profil: ClaudeProfil,
        programm: PathBuf,
        cwd: PathBuf,
        huelle: Huelle,
    },
    Codex {
        profil: CodexProfil,
        programm: PathBuf,
        cwd: PathBuf,
        huelle: Huelle,
    },
    Agy {
        profil: AgyProfil,
        programm: PathBuf,
        cwd: PathBuf,
        huelle: Huelle,
        laufzeit: agy::AgyLaufLaufzeit,
    },
    Provider {
        profil: AnbieterProfil,
        programm: PathBuf,
        cwd: PathBuf,
        schluessel: String,
        max_runden: usize,
        kontext_fenster_tokens: usize,
        zugriff: Zugriff,
        sitzung: Option<String>,
        verlauf: Vec<serde_json::Value>,
        /// Verwalteter lokaler Server, der im Lauf (nach `run_started`) bei Bedarf startet.
        autostart: Option<lokal::Server>,
        /// `--allow-secret-files`: Lesewerkzeuge liefern auch Geheimnisdateien.
        geheimnisdateien: bool,
    },
}

/// Reasoning-Stufe des Vorlaufs (`--follows`), wenn nichts gewaehlt ist. Passt die
/// Stufe nicht zum Server des Folgelaufs, wird sie still verworfen.
pub(super) fn geerbte_reasoning(vorlauf: Option<&RunId>, modell: Option<&str>) -> Option<String> {
    let vorlauf = vorlauf?;
    let ledger =
        SqliteLedger::oeffnen_nur_lesen(konfig::daten_verzeichnis().ok()?.join("ledger.sqlite"))
            .ok()?;
    let stufe = ledger
        .ereignisse(vorlauf)
        .ok()?
        .into_iter()
        .find_map(|ereignis| match ereignis.payload {
            Payload::RunStarted(gestartet) => gestartet.reasoning,
            _ => None,
        })?;
    let ziel = lokal::aufloesen(modell).ok()?;
    lokal::reasoning_pruefen(&ziel.server, &stufe).ok()?;
    Some(stufe)
}

/// Ergebnis eines einzelnen `run`-Ausfuehrungsversuchs (fuer `--route auto` Sidestep).
struct RunVersuchErgebnis {
    exit_code: i32,
    run_id: RunId,
    ausfall_klasse: Option<kalnor_protocol::ereignis::FehlerKlasse>,
}

/// Fuehrt `kalnor run` aus und liefert den Exitcode.
pub fn run(args: RunArgs, abbruch: &Abbruch) -> Result<i32, Fehler> {
    if args.route.as_deref() == Some("auto") {
        return run_auto(args, abbruch);
    }
    if args.max_tier.is_some() {
        return Err(Fehler::Bedienung(
            "run: --max-tier gilt nur mit --route auto".to_owned(),
        ));
    }
    if args.budget_equiv_usd.is_some() {
        return Err(Fehler::Bedienung(
            "run: --budget-equiv-usd gilt nur mit --route auto".to_owned(),
        ));
    }
    if args.explain {
        return Err(Fehler::Bedienung(
            "run: --explain gilt nur mit --route auto".to_owned(),
        ));
    }
    run_einzelversuch(args, None, None, abbruch).map(|erg| erg.exit_code)
}

/// Fuehrt `kalnor run --route auto` aus: deterministische Wahl ueber den
/// 15-Filter-Router (`kette/router.rs`), optional `--explain`, und Sidestep-Failover
/// bei `rate_limited`/`overloaded`.
fn run_auto(args: RunArgs, abbruch: &Abbruch) -> Result<i32, Fehler> {
    if args.backend.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto wählt das Backend selbst; --backend nicht zusätzlich angeben"
                .to_owned(),
        ));
    }
    if args.modell.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto wählt das Modell selbst; --model nicht zusätzlich angeben"
                .to_owned(),
        ));
    }
    if args.step_grant_fd.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto ist nicht mit --step-grant-fd kombinierbar".to_owned(),
        ));
    }
    if args.resume.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto ist nicht mit --resume kombinierbar (Session gehört zu festem Backend/Modell)".to_owned(),
        ));
    }
    if !args.cwd.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "run: --cwd ist kein Verzeichnis: {}",
            args.cwd.display()
        )));
    }
    let cwd_kanonisch = std::fs::canonicalize(&args.cwd)?;
    let stufe = match args.zugriff.as_deref() {
        None | Some("read") => Stufe::Lesen,
        Some("none") => Stufe::Kein,
        Some("write") => Stufe::Schreiben,
        Some("exec") => Stufe::Ausfuehren,
        Some(wert) => {
            return Err(Fehler::Bedienung(format!(
                "run: ungültige Zugriffsstufe: {wert}"
            )));
        }
    };
    let budget_equiv_micro_usd = match args.budget_equiv_usd.as_deref() {
        Some(text) => Some(
            routing::usd_mikro_parsen(text)
                .map_err(|f| Fehler::Bedienung(format!("run: --budget-equiv-usd: {f}")))?,
        ),
        None => None,
    };

    let projekt_vertr = konfig::projekt_vertraulichkeit(&cwd_kanonisch)?;
    let mut datenklasse = if let Some(wert) = args.klasse.as_deref() {
        let gewaehlt = konfig::klasse_parsen(wert)?;
        if let Some((mindest, quelle)) = &projekt_vertr.mindest_klasse
            && !gewaehlt.darf_klasse(*mindest)
        {
            return Err(Fehler::Vertraulichkeit(format!(
                "run: Arbeitsordner {} verlangt mindestens Klasse {} ({}); \
                 --class {wert} darf sie nicht herabstufen",
                cwd_kanonisch.display(),
                konfig::klasse_name(*mindest),
                quelle
            )));
        }
        gewaehlt
    } else {
        projekt_vertr
            .mindest_klasse
            .map(|(k, _)| k)
            .or(projekt_vertr.standard_klasse)
            .unwrap_or(Vertraulichkeitsklasse::AboCli)
    };

    let prompt = if args.explain {
        None
    } else {
        let p = if args.prompt_stdin {
            prompt_von_stdin()?
        } else {
            args.prompt.join(" ")
        };
        if p.trim().is_empty() && args.bild_dateien.is_empty() && args.bild_anhaenge.is_empty() {
            return Err(Fehler::Bedienung(
                "run: Prompt oder Bildanhang fehlt".to_owned(),
            ));
        }
        if p.starts_with('-') {
            return Err(Fehler::Bedienung(
                "run: Prompt darf nicht mit '-' beginnen".to_owned(),
            ));
        }
        let (_, angehaengte_notizen, _) = crate::web::wissen::notiz_anhaenge::trennen_notizen(&p);
        let hat_private_notizen = angehaengte_notizen
            .iter()
            .any(|n| n.visibility != "oeffentlich" && !n.id.starts_with("public/"));
        if hat_private_notizen && datenklasse == Vertraulichkeitsklasse::ApiExtern {
            datenklasse = Vertraulichkeitsklasse::AboCli;
        }
        Some(p)
    };

    let klasse_name = konfig::klasse_name(datenklasse).to_owned();
    let daten_pfad = konfig::daten_verzeichnis()?;
    let mut planer = routing::AutoRoutePlaner::laden(
        &cwd_kanonisch,
        &daten_pfad,
        routing::AutoRouteOptionen {
            klasse: klasse_name.clone(),
            datenklasse,
            zugriff: stufe,
            max_tier: args.max_tier.clone(),
            budget_equiv_micro_usd,
            effort_override: args.effort.clone(),
        },
    )
    .map_err(|f| Fehler::Bedienung(format!("run: {f}")))?;

    if args.explain {
        let (text, gewaehlt) = planer
            .erklaeren_text()
            .map_err(|f| Fehler::Bedienung(format!("run: {f}")))?;
        schreibe_stdout(&text);
        return Ok(if gewaehlt { 0 } else { 1 });
    }

    let prompt = prompt.unwrap_or_default();
    let mut entscheidung = planer
        .waehle_initial()
        .map_err(|f| Fehler::Bedienung(format!("run: {f}")))?;

    loop {
        let Some(wahl) = entscheidung.wahl.clone() else {
            let grund = entscheidung
                .blockiert_grund
                .as_deref()
                .unwrap_or("no_candidate");
            schreibe_stderr(&format!(
                "run: --route auto blockiert: {grund} ({})",
                crate::kette::router_kontext::grund_text(grund)
            ));
            return Ok(1);
        };
        let routing_event = entscheidung.ereignis.clone();

        let mut versuch_args = args.clone();
        versuch_args.backend = Some(wahl.backend.name().to_owned());
        versuch_args.modell = wahl.model.clone();
        versuch_args.effort = wahl.effort.clone().or_else(|| args.effort.clone());
        versuch_args.klasse = Some(klasse_name.clone());
        versuch_args.prompt_stdin = false;
        versuch_args.prompt.clear();

        let erg = run_einzelversuch(versuch_args, Some(prompt.clone()), routing_event, abbruch)?;
        if erg.exit_code == 0 || abbruch.ist_gesetzt() {
            return Ok(erg.exit_code);
        }
        let Some(fehler_klasse) = erg.ausfall_klasse else {
            return Ok(erg.exit_code);
        };
        if !routing::ist_sidestep_klasse(fehler_klasse) {
            return Ok(erg.exit_code);
        }
        let naechste = planer
            .waehle_sidestep(&wahl, fehler_klasse, Some(erg.run_id.as_str().to_owned()))
            .map_err(|f| Fehler::Bedienung(format!("run: {f}")))?;
        if let Some(neu) = &naechste.wahl {
            schreibe_stderr(&format!(
                "run: Ausfall ({}) bei {} -> Ausweichen (Sidestep) auf {}",
                fehler_klasse.name(),
                wahl.id(),
                neu.id()
            ));
            entscheidung = naechste;
        } else {
            let grund = naechste
                .blockiert_grund
                .as_deref()
                .unwrap_or("no_candidate");
            schreibe_stderr(&format!(
                "run: Ausfall ({}) bei {}; kein Ausweichen möglich: {grund} ({})",
                fehler_klasse.name(),
                wahl.id(),
                crate::kette::router_kontext::grund_text(grund)
            ));
            return Ok(erg.exit_code);
        }
    }
}

fn run_einzelversuch(
    mut args: RunArgs,
    prompt_override: Option<String>,
    routing_event: Option<kalnor_protocol::ereignis::RoutingEntscheidung>,
    abbruch: &Abbruch,
) -> Result<RunVersuchErgebnis, Fehler> {
    let backend = Backend::fuer_aufruf(args.backend.as_deref())?;
    let stufe = stufe_parsen(backend, args.zugriff.as_deref())?;
    pruefe_backend_optionen(backend, &args, stufe)?;
    let jobbudget = crate::zeitplan::JobBudget::vorpruefen(
        backend,
        args.modell
            .as_deref()
            .or((backend == Backend::Claude).then_some(STANDARD_MODELL)),
    )?;
    // Recherche-Modus: dieselbe Auswahl wie jede andere (genau ein Server), vom Ledger lesbar.
    if args.recherche_browser {
        args.mcp = vec![crate::recherche::SERVER.to_owned()];
    }
    // Effort: `--effort` gilt fuer alle Backends, `--reasoning` ist bei local ein Alias.
    let effort = if backend == Backend::Lokal {
        crate::effort::zusammenfuehren(args.effort.as_deref(), args.reasoning.as_deref())?
    } else {
        args.effort.clone()
    };
    if let Some(stufe) = &effort {
        crate::effort::pruefen_modell(backend, args.modell.as_deref(), stufe)?;
    }
    args.effort = effort.clone();
    if backend == Backend::Lokal && effort.is_some() {
        args.reasoning = effort;
    }
    let provider_klasse = if backend.eintrag().is_some() {
        Some(provider_klasse(backend, args.klasse.as_deref())?)
    } else {
        None
    };
    if !args.cwd.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "run: --cwd ist kein Verzeichnis: {}",
            args.cwd.display()
        )));
    }
    let cwd_kanonisch = std::fs::canonicalize(&args.cwd)?;
    let projekt_vertr = konfig::projekt_vertraulichkeit(&cwd_kanonisch)?;
    let aufgeloeste_klasse = if let Some(klasse) = provider_klasse {
        if let Some((mindest, quelle)) = &projekt_vertr.mindest_klasse
            && let Some(ziel) = klasse
            && !ziel.darf_klasse(*mindest)
        {
            return Err(Fehler::Vertraulichkeit(format!(
                "run: Arbeitsordner {} verlangt mindestens Klasse {} ({}); \
                 --backend {} (Klasse external) ist hier unzulässig",
                cwd_kanonisch.display(),
                konfig::klasse_name(*mindest),
                quelle,
                backend.name()
            )));
        }
        klasse
    } else if let Some(wert) = args.klasse.as_deref() {
        let gewaehlt = konfig::klasse_parsen(wert)?;
        if let Some((mindest, quelle)) = &projekt_vertr.mindest_klasse
            && !gewaehlt.darf_klasse(*mindest)
        {
            return Err(Fehler::Vertraulichkeit(format!(
                "run: Arbeitsordner {} verlangt mindestens Klasse {} ({}); \
                 --class {wert} darf sie nicht herabstufen",
                cwd_kanonisch.display(),
                konfig::klasse_name(*mindest),
                quelle
            )));
        }
        Some(gewaehlt)
    } else {
        projekt_vertr
            .mindest_klasse
            .map(|(k, _)| k)
            .or(projekt_vertr.standard_klasse)
    };
    // Schrittfreigabe (Auftragsketten): vor dem Prompt einloesen, denn die Nonce
    // steht in der ersten Zeile von stdin, der Prompt folgt danach.
    let freigabe = match args.step_grant_fd {
        Some(fd) => Some(freigabe_fuer_run(
            &args,
            backend,
            stufe,
            fd,
            &cwd_kanonisch,
        )?),
        None => None,
    };
    // Kettenreservierung: Laeufe mit write/exec auf einen reservierten Ordner sind
    // abgelehnt, ausser dem Schrittlauf der reservierenden Kette.
    // Die geteilte Sperre haelt der Lauf bis zu seinem Ende; unter ihr wurde die
    // Reservierungsdatei geprueft. So kann keine Kette dazwischen reservieren.
    let _nutzung = if stufe.schreibt() {
        Some(
            crate::kette::reservierung::nutzung_beginnen(
                &konfig::daten_verzeichnis()?,
                &cwd_kanonisch,
                freigabe.as_ref().map(|f| f.chain_run_id()),
            )
            .map_err(|fehler| Fehler::Bedienung(format!("run: {fehler}")))?,
        )
    } else {
        None
    };
    let prompt = match prompt_override {
        Some(text) => text,
        None if args.prompt_stdin => prompt_von_stdin()?,
        None => args.prompt.join(" "),
    };
    if prompt.trim().is_empty() && args.bild_dateien.is_empty() && args.bild_anhaenge.is_empty() {
        return Err(Fehler::Bedienung(
            "run: Prompt oder Bildanhang fehlt".to_owned(),
        ));
    }
    if prompt.starts_with('-') {
        return Err(Fehler::Bedienung(
            "run: Prompt darf nicht mit '-' beginnen".to_owned(),
        ));
    }
    let (_, angehaengte_notizen, _) = crate::web::wissen::notiz_anhaenge::trennen_notizen(&prompt);
    let hat_private_notizen = angehaengte_notizen
        .iter()
        .any(|n| n.visibility != "oeffentlich" && !n.id.starts_with("public/"));
    if hat_private_notizen && backend.klasse() == Vertraulichkeitsklasse::ApiExtern {
        return Err(Fehler::Vertraulichkeit(format!(
            "run: --backend {} (Klasse external) darf keine privaten oder internen Wissensnotizen erhalten",
            backend.name()
        )));
    }
    let folgt_auf =
        match &args.folgt_auf {
            Some(wert) => Some(RunId::parse(wert).map_err(|_| {
                Fehler::Bedienung(format!("run: ungültige --follows-Lauf-ID: {wert}"))
            })?),
            None => None,
        };

    if matches!(args.stream.as_deref(), Some("on" | "always")) && !backend.ist_provider() {
        return Err(Fehler::Bedienung(format!(
            "run: --stream=on gibt es nur mit deepseek, kimi, local und Anbietern der Registry, nicht mit {}",
            backend.name()
        )));
    }

    // `--reasoning off` schaltet die geerbte Stufe des Vorlaufs ab.
    if args.reasoning.as_deref() == Some("off") {
        args.reasoning = None;
    } else if args.reasoning.is_none() && backend == Backend::Lokal {
        args.reasoning = geerbte_reasoning(folgt_auf.as_ref(), args.modell.as_deref());
    }

    let klasse = aufgeloeste_klasse;
    let deklaration = Auftragsdeklaration {
        klasse,
        daten_privat: true,
        inhalt_vertrauenswuerdig: true,
        exfiltrationsweg: false,
    };
    let backend_klasse = backend.klasse();
    let entscheidung = backend_zulaessig(backend_klasse, &deklaration)
        .map_err(|fehler| Fehler::Vertraulichkeit(fehler.to_string()))?;
    if entscheidung == Entscheidung::Nachfragen {
        schreibe_stderr("Vertraulichkeit: keine Klasse gesetzt; nachfragen (nutze subscription)");
    }

    let trampolin = std::env::current_exe()?;
    // Die Lauf-ID steht vor dem Plan fest: der Socket des Brokers (claude, codex)
    // und die Argumente der Huelle nennen sie.
    // Eine vorgegebene Lauf-ID gibt es nur ueber eine eingeloeste Schrittfreigabe.
    let run_id = match &freigabe {
        Some(freigabe) => freigabe
            .run_id()
            .map_err(|fehler| Fehler::Bedienung(format!("run: {fehler}")))?,
        None => RunId::neu()?,
    };
    let daten_pfad = konfig::daten_verzeichnis()?;
    let _folge_sperre = if args.unterhaltung_fortsetzen {
        let vorgaenger = folgt_auf.as_ref().ok_or_else(|| {
            Fehler::Bedienung("run: Für die Fortsetzung fehlt der Vorgänger.".to_owned())
        })?;
        let daten = daten_oeffnen_unter(&daten_pfad)?;
        Some(crate::unterhaltung::folge_beginnen(
            &daten.wurzel,
            &daten.ledger,
            vorgaenger,
        )?)
    } else {
        None
    };
    let geladene_bilder = if args.bild_dateien.is_empty() {
        lade_bild_anhaenge(&daten_pfad, &args.bild_anhaenge)?
    } else {
        bild_anzahl_pruefen(args.bild_dateien.len())?;
        args.bild_dateien
            .iter()
            .map(|pfad| lade_bild_datei(&cwd_kanonisch.join(pfad)))
            .collect::<Result<Vec<_>, _>>()?
    };
    let _bild_temp =
        if matches!(backend, Backend::Codex | Backend::Agy) && !geladene_bilder.is_empty() {
            let eintraege: Vec<(&str, &[u8])> = geladene_bilder
                .iter()
                .map(|b| (b.ext, b.daten.as_slice()))
                .collect();
            Some(codex::BildTempOrdner::anlegen(&run_id, &eintraege)?)
        } else {
            None
        };
    let gateway_plan = gateway_bauen(
        backend,
        &args,
        &run_id,
        &trampolin,
        stufe,
        freigabe.is_some(),
    )?;
    let gateway = gateway_plan.as_ref().map(|g| g.eintrag.clone());
    // claude, codex und agy laufen in einer Huelle mit Projektion (Git-Worktree oder Overlay).
    // Ein Verweis auf einen Schrittlauf ist keine Schrittfreigabe. Bereits vor
    // der Projektionswahl ablehnen, auch ohne Reservierung und bei --resume.
    let vorgaenger = if let Some(vorg) = &folgt_auf
        && let Ok(ro) = daten_nur_lesen_unter(&daten_pfad)
    {
        if ro
            .ledger
            .ereignisse(vorg)?
            .iter()
            .any(|e| matches!(&e.payload, Payload::RunStarted(g) if g.workcopy_id.is_some()))
        {
            return Err(Fehler::Bedienung(
                "run: --follows darf keine Ketten-Arbeitskopie ohne Schrittfreigabe übernehmen"
                    .to_owned(),
            ));
        }
        Some((vorg, ro.ledger))
    } else {
        None
    };
    let vorhandener_wt_id = if args.resume.is_none()
        && !backend.ist_provider()
        && let Some((vorg, ledger)) = &vorgaenger
    {
        worktree_fuer_run_in_ledger(&daten_pfad, ledger, vorg).map(|wt| wt.id().to_owned())
    } else {
        None
    };
    let vorhandene_ak_id = if freigabe.is_none()
        && vorhandener_wt_id.is_none()
        && let Some((vorg, ledger)) = &vorgaenger
        && !args.resume.as_deref().is_some_and(|s| {
            kalnor_workcopy::session_id_gueltig(s)
                && Arbeitskopie::oeffnen(&daten_pfad, s, &cwd_kanonisch).is_ok()
        }) {
        arbeitskopie_fuer_run_in_ledger(&daten_pfad, ledger, vorg, Some(&cwd_kanonisch))
            .map(|(id, _)| id)
    } else {
        None
    };
    let mut projektion = if backend.ist_provider() {
        None
    } else {
        Some(Projektion::vorbereiten_mit_modus(
            &daten_pfad,
            stufe,
            args.resume.as_deref(),
            &cwd_kanonisch,
            &run_id,
            freigabe.as_ref(),
            args.worktree,
            args.worktree_branch.as_deref(),
            vorhandener_wt_id.as_deref(),
            vorhandene_ak_id.as_deref(),
        )?)
    };
    let codex_ablage = match (&mut projektion, backend) {
        (Some(projektion), Backend::Codex) => {
            Some(projektion.codex_ablage(&daten_pfad, args.resume.as_deref(), &run_id)?)
        }
        _ => None,
    };
    let mut modell_prompt = crate::web::wissen::notiz_anhaenge::prompt_fuer_modell(&prompt);
    if modell_prompt.trim().is_empty() && !geladene_bilder.is_empty() {
        modell_prompt = "Beschreibe die angehängten Bilder.".to_owned();
    }
    if backend == Backend::Agy
        && let Some(bild_temp) = _bild_temp.as_ref()
    {
        modell_prompt
            .push_str("\n\n--- KALNOR-BILDANHAENGE (nur lesend, per read_file lesbar) ---\n");
        for pfad in bild_temp.pfade() {
            modell_prompt.push_str(&format!("- {}\n", pfad.display()));
        }
        modell_prompt.push_str("--- ENDE KALNOR-BILDANHAENGE ---");
    }
    let egress_proxy = if args.egress_proxy {
        #[cfg(target_os = "linux")]
        {
            Some(crate::egress::starte_runner_egress_unix(
                backend,
                &args.egress_erlaubt,
                &run_id,
            )?)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Some(crate::egress::starte_runner_egress(
                backend,
                &args.egress_erlaubt,
            )?)
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let egress_bridge = egress_proxy.as_ref().and_then(|p| {
        p.socket_pfad().map(|sock| crate::huelle::EgressBridgeSpec {
            host_socket: sock.to_path_buf(),
            bridge_exe: std::fs::canonicalize(&trampolin).unwrap_or_else(|_| trampolin.clone()),
        })
    });
    #[cfg(not(target_os = "linux"))]
    let egress_bridge: Option<crate::huelle::EgressBridgeSpec> = None;

    let mut plan = match lauf_plan(
        backend,
        &args,
        &run_id,
        &modell_prompt,
        gateway.as_ref(),
        stufe,
        projektion.as_ref(),
        codex_ablage.as_deref(),
        !geladene_bilder.is_empty(),
        _bild_temp.as_ref().map(codex::BildTempOrdner::ordner),
        _bild_temp
            .as_ref()
            .map_or(&[][..], codex::BildTempOrdner::pfade),
        egress_bridge.as_ref(),
    ) {
        Ok(plan) => plan,
        Err(fehler) => {
            if let Some(projektion) = &mut projektion {
                projektion.abbrechen();
            }
            return Err(fehler);
        }
    };
    if let LaufPlan::Provider {
        profil,
        sitzung,
        verlauf,
        ..
    } = &mut plan
        && let Some(session) = args.resume.as_deref()
    {
        if !session_id_gueltig(session) {
            return Err(Fehler::Bedienung(format!(
                "run: ungültige Session-ID: {session}"
            )));
        }
        let verzeichnis = sitzungs_verzeichnis(&konfig::daten_verzeichnis()?);
        let gespeichert = sitzung_laden(&verzeichnis, session)
            .map_err(|fehler| Fehler::Bedienung(format!("run: Session {session}: {fehler}")))?;
        if Backend::name_normalisiert(&gespeichert.anbieter) != profil.name {
            return Err(Fehler::Bedienung(format!(
                "run: Session {session} gehört zu {}, nicht zu {}",
                gespeichert.anbieter, profil.name
            )));
        }
        if gespeichert.modell != profil.modell {
            return Err(Fehler::Bedienung(format!(
                "run: Session {session} gehört zu Modell {}, nicht zu {}",
                gespeichert.modell, profil.modell
            )));
        }
        *sitzung = Some(session.to_owned());
        *verlauf = gespeichert.nachrichten;
    }

    if let Some(projektion) = &projektion {
        // Alle Pruefungen des Plans sind bestanden: jetzt entstehen Ordner.
        projektion.ablage_anlegen()?;
    }

    // MCP, Skills und Wissen: Auswahl, Einstufung und Trifecta-Regel vor jedem Seiteneffekt.
    let werkzeugsatz = if let LaufPlan::Provider { zugriff, .. } = &plan
        && *zugriff != Zugriff::Kein
    {
        let wissen_quellen = if args.wissen {
            Some(crate::wissen::quellen_laden().map_err(Fehler::Bedienung)?)
        } else if args.kein_wissen || freigabe.is_some() {
            None
        } else {
            crate::wissen::quellen_laden_optional()
        };
        crate::werkzeugsatz::Werkzeugsatz::vorbereiten(
            &crate::werkzeugsatz::Auswahl {
                mcp: args.mcp.clone(),
                mcp_schreiben: args.mcp_schreiben.clone(),
                risiko_erlauben: args.mcp_risiko,
                skills: crate::werkzeugsatz::SkillAuswahl::parsen(args.skills.as_deref()),
                lauf_hat_netz: false,
                skill_pfade_zeigen: zugriff.fuehrt_aus(),
                recherche: false,
                wissen: wissen_quellen,
            },
            backend.klasse(),
            trampolin.clone(),
        )?
        .map(|satz| {
            let satz = satz.mit_backend(backend.name()).mit_browser_ankern(&prompt);
            if hat_private_notizen {
                satz.markiere_privat_gelesen();
            }
            Arc::new(satz)
        })
    } else {
        None
    };
    let freigabe_modus = if args.freigabe_extern {
        kalnor_provider::FreigabeModus::Extern
    } else if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        kalnor_provider::FreigabeModus::Terminal
    } else {
        kalnor_provider::FreigabeModus::Ablehnen
    };

    let daten = daten_oeffnen()?;

    // Der Broker laeuft in diesem Prozess, ausserhalb jeder Modell-Sandbox: er
    // startet die echten MCP-Server (mit ihren Geheimnissen) und oeffnet den Socket,
    // zu dem claude bzw. codex nur ueber `kalnor mcp-proxy` kommen.
    let broker = match &gateway_plan {
        Some(g) => crate::broker::Broker::starten(crate::broker::BrokerEinstellung {
            prompt: &prompt,
            auswahl: &g.auswahl,
            klasse: backend.klasse(),
            run_id: run_id.clone(),
            daten: daten.wurzel.clone(),
            ordner: g.ordner.clone(),
            programm: trampolin.clone(),
            freigabe_extern: args.freigabe_extern,
            abbruch: abbruch.clone(),
            desktop: gateway_plan.as_ref().and_then(|g| g.desktop.clone()),
            ziel: gateway_plan.as_ref().and_then(|g| g.target.clone()),
            privat_vorbelastet: hat_private_notizen,
        })?,
        None => None,
    };
    let freigaben = broker.as_ref().map(|(_, e)| e.clone());

    let owner = konfig::lease_owner()?;
    let entscheidung_payload = match routing_event {
        Some(ereignis) => ereignis,
        None => {
            let policy_version = routing::routing_policy_version(&konfig::routing_start());
            routing::routing_entscheidung(policy_version, backend)
        }
    };
    daten.ledger.anhaengen(
        &run_id,
        &NeuesEreignis {
            schema_version: 0,
            ts: konfig::jetzt_ts(),
            actor_id: owner.clone(),
            payload: Payload::RoutingDecision(entscheidung_payload),
        },
    )?;
    // `task_submitted` folgt auf `routing_decision` und liegt vor dem Start
    // des Backends. `anhaengen` ist unabhaengig vom Lauf-Zustand; der Zustand
    // `queued` entsteht erst beim `starten` des Runners. So steht der Auftrag
    // auch dann im Ledger, wenn der Start selbst fehlschlaegt.
    daten.ledger.anhaengen(
        &run_id,
        &NeuesEreignis {
            schema_version: 0,
            ts: konfig::jetzt_ts(),
            actor_id: owner.clone(),
            payload: Payload::TaskSubmitted(AuftragEingereicht {
                prompt: prompt.clone(),
                // Ein Schrittlauf ist Mitglied seiner Kette: parent_run_id = Ketten-ID.
                parent_run_id: match &freigabe {
                    Some(freigabe) => Some(freigabe.chain_run_id().to_owned()),
                    None => folgt_auf.as_ref().map(|lauf| lauf.as_str().to_owned()),
                },
                access: Some(zugriff_art(backend, &args)),
            }),
        },
    )?;
    for (idx, bild) in geladene_bilder.iter().enumerate() {
        crate::bilder::ablegen_eingabe(&daten.wurzel, run_id.as_str(), idx + 1, &bild.daten)
            .map_err(Fehler::Bedienung)?;
    }
    // Fuer die Arbeitsflaeche (`kalnor web`): Die Lauf-ID steht sofort auf
    // stderr, damit der Server sie annehmen kann, ohne auf das Laufende zu
    // warten. Der Endzustand folgt weiterhin am Schluss.
    // Testhaken (nur in Debug-Builds): Sie halten den Start an dieser Stelle an
    // (Ereignisse im Ledger, Lauf noch nicht angelegt, Lauf-ID-Zeile noch nicht
    // geschrieben), ohne Frist und bis zum Abbruch. `KALNOR_WEB_TEST_START_GATE=<Datei>`
    // gibt den Start frei, sobald die Datei existiert; `KALNOR_WEB_TEST_START_HOLD` nie.
    // Tests treffen so diese Stelle sicher, auch unter Last (etwa einen Client-Abbruch
    // waehrend des Starts).
    if cfg!(debug_assertions) {
        let tor = std::env::var_os("KALNOR_WEB_TEST_START_GATE");
        let halten = std::env::var_os("KALNOR_WEB_TEST_START_HOLD").is_some();
        while (halten || tor.as_deref().is_some_and(|tor| !Path::new(tor).exists()))
            && !abbruch.ist_gesetzt()
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    schreibe_stderr(&format!("run: {run_id}"));

    #[cfg(target_os = "linux")]
    let egress_proxy_url: Option<String> = None;
    #[cfg(not(target_os = "linux"))]
    let egress_proxy_url = egress_proxy.as_ref().map(|p| p.url());

    let timeout = Duration::from_secs(args.timeout.unwrap_or(STANDARD_TIMEOUT));
    // Ein gescheiterter Autostart (nicht Abbruch, nicht Zeitlimit) behaelt den Exitcode 2 von
    // frueher, als er noch vor dem Lauf stattfand.
    let autostart_gescheitert = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ergebnis: Result<(), String> = match plan {
        LaufPlan::Claude {
            profil,
            programm,
            cwd,
            huelle,
        } => {
            let mut spez = ClaudeLaufSpez::neu(
                run_id.clone(),
                programm,
                trampolin.clone(),
                modell_prompt,
                profil,
            );
            spez.owner = owner.clone();
            spez.lease_ms = LEASE_MS;
            spez.actor_id = owner.clone();
            spez.arbeitsverzeichnis = cwd;
            spez.huelle = Some(huelle);
            spez.timeout = Some(timeout);
            spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
            spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
            spez.freigaben = freigaben.clone();
            spez.workcopy_id = freigabe.as_ref().map(|f| f.workcopy_id().to_owned());
            spez.egress_proxy_url = egress_proxy_url.clone();
            // Textdeltas (Paket R23) wie bei den Provider-Backends; Kettenschritte ohne.
            spez.live_wurzel = strom_entscheidung(
                args.stream.as_deref(),
                true,
                std::env::var("KALNOR_STREAM").ok().as_deref(),
                freigabe.is_some(),
            )
            .then(|| daten.wurzel.clone());
            spez.bilder = geladene_bilder
                .into_iter()
                .map(|b| kalnor_runner::BildDaten {
                    mime: b.mime.to_owned(),
                    daten: b.daten,
                })
                .collect();
            crate::zeitplan::cli_mit_budget(
                jobbudget.as_ref(),
                &daten.ledger,
                &run_id,
                abbruch,
                || claude_lauf(&daten.ledger, &spez, abbruch),
            )
        }
        LaufPlan::Codex {
            profil,
            programm,
            cwd,
            huelle,
        } => {
            let usage_basis = match profil.resume_id() {
                Some(session) => {
                    let stand = codex::usage_stand(daten.ledger.as_ref(), session);
                    if stand.is_none() {
                        schreibe_stderr(&format!(
                            "Hinweis: kein bekannter Usage-Stand fuer Sitzung {session}; \
                             die Verbrauchswerte dieses Laufs sind unknown"
                        ));
                    }
                    stand
                }
                None => None,
            };
            let mut spez = CodexLaufSpez::neu(
                run_id.clone(),
                programm,
                trampolin.clone(),
                modell_prompt,
                profil,
            );
            spez.bild_pfade = spez.profil.bild_pfade.clone();
            spez.owner = owner.clone();
            spez.lease_ms = LEASE_MS;
            spez.actor_id = owner.clone();
            spez.arbeitsverzeichnis = cwd;
            spez.huelle = Some(huelle);
            spez.usage_basis = usage_basis;
            spez.timeout = Some(timeout);
            spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
            spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
            spez.freigaben = freigaben.clone();
            spez.workcopy_id = freigabe.as_ref().map(|f| f.workcopy_id().to_owned());
            spez.egress_proxy_url = egress_proxy_url.clone();
            crate::zeitplan::cli_mit_budget(
                jobbudget.as_ref(),
                &daten.ledger,
                &run_id,
                abbruch,
                || codex_lauf(&daten.ledger, &spez, abbruch),
            )
        }
        LaufPlan::Agy {
            profil,
            programm,
            cwd,
            huelle,
            laufzeit: _laufzeit,
        } => {
            let mut spez = AgyLaufSpez::neu(
                run_id.clone(),
                programm,
                trampolin.clone(),
                modell_prompt.clone(),
                profil.clone(),
            );
            spez.owner = owner.clone();
            spez.lease_ms = LEASE_MS;
            spez.actor_id = owner.clone();
            spez.arbeitsverzeichnis = cwd;
            spez.huelle = Some(huelle);
            spez.dbus_adresse = Some(_laufzeit.dbus_adresse().to_owned());
            spez.timeout = Some(timeout);
            spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
            spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
            spez.freigaben = freigaben.clone();
            spez.workcopy_id = freigabe.as_ref().map(|f| f.workcopy_id().to_owned());
            spez.egress_proxy_url = egress_proxy_url.clone();
            if profil.stream_input {
                spez.stdin_daten = Some(kalnor_runner::agy_stream_eingabe_zeile(&modell_prompt)?);
            }
            crate::zeitplan::cli_mit_budget(
                jobbudget.as_ref(),
                &daten.ledger,
                &run_id,
                abbruch,
                || agy_lauf(&daten.ledger, &spez, abbruch),
            )
        }
        LaufPlan::Provider {
            profil,
            programm,
            cwd,
            schluessel,
            max_runden,
            kontext_fenster_tokens,
            zugriff,
            sitzung,
            verlauf,
            autostart,
            geheimnisdateien,
        } => {
            let cwd_kanonisch = cwd.clone();
            // Keine Doppel-Injektion bei Ketten-Provider-Schritten: traegt der User-Prompt
            // bereits abgegrenzte STANDARDS-/UI_PROFILE-Bloecke (oder handelt es sich um einen
            // fokussierten Ketten-Schritt), nicht noch einmal im System-Prompt anhaengen.
            let hat_standards_im_prompt = modell_prompt.contains("<<<BEGIN STANDARDS ");
            let hat_ui_im_prompt = modell_prompt.contains("<<<BEGIN UI_PROFILE ");
            let standards_guide = if hat_standards_im_prompt {
                None
            } else {
                let s = match crate::standards::laden_fuer_projekt(&cwd_kanonisch) {
                    Ok(g) => g.standards,
                    Err(fehler) => {
                        eprintln!(
                            "Hinweis: Standards nicht ladbar ({}); Standardregeln aktiv.",
                            crate::terminal::terminal_sicher_zeile(&fehler)
                        );
                        crate::standards::Standards::default()
                    }
                };
                let text = crate::standards::als_guide_text_fuer_projekt(&s, &cwd_kanonisch);
                (!text.is_empty()).then_some(text)
            };
            let mut spez = ProviderLaufSpez::neu(
                run_id.clone(),
                programm,
                modell_prompt,
                profil,
                schluessel,
                cwd,
            );
            spez.standards_guide = standards_guide;
            spez.ui_profil_in_system = !hat_ui_im_prompt;
            spez.owner = owner.clone();
            spez.lease_ms = LEASE_MS;
            spez.actor_id = owner.clone();
            spez.timeout = Some(timeout);
            spez.max_runden = max_runden;
            spez.kontext_fenster_tokens = kontext_fenster_tokens;
            spez.zugriff = zugriff;
            spez.geheimnisdateien_frei = geheimnisdateien;
            spez.sitzung = sitzung;
            spez.verlauf = verlauf;
            spez.sitzungs_verzeichnis = Some(daten.sitzungen_dir.clone());
            spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
            spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
            spez.daten_wurzel = Some(daten.wurzel.clone());
            // Geschuetzte Pfade im Arbeitsordner (etwa das Registry-Repo unter `~/dev`) sind in
            // der Huelle des Werkzeug-Kinds nicht sichtbar.
            spez.ausblenden = konfig::geschuetzte_pfade()?
                .into_iter()
                .map(|(_, pfad)| pfad)
                .collect();
            spez.bilder = geladene_bilder
                .into_iter()
                .map(|b| kalnor_provider::BildEingabe {
                    mime: b.mime.to_owned(),
                    daten: b.daten,
                })
                .collect();
            spez.workcopy_id = freigabe.as_ref().map(|f| f.workcopy_id().to_owned());
            spez.arbeitskopie_schluessel = vorhandene_ak_id;
            // Strom (Paket R23): der Standard kommt aus dem Profil. Kettenschritte streamen
            // nicht (Abweichung von E7): ein Abbruch nach dem ersten Token waere nicht mehr
            // wiederholbar, und `usage` unknown stoppte Ketten mit Budget; Ketten sollen
            // robust sein. Entsprechend gibt es dort keine Live-Datei.
            spez.strom = strom_entscheidung(
                args.stream.as_deref(),
                spez.profil.strom,
                std::env::var("KALNOR_STREAM").ok().as_deref(),
                freigabe.is_some(),
            );
            spez.live_wurzel = spez.strom.then(|| daten.wurzel.clone());
            // Kettenschritt mit Budget: Kosten-Gate vor jedem Request (Ueberhang hoechstens
            // eine laufende Anfrage).
            if let Some(rest) = freigabe
                .as_ref()
                .and_then(|f| f.inhalt().budget_rest_micro_usd)
            {
                spez.kosten_gate = Some(crate::kette::schritt::kosten_gate(
                    daten.ledger.clone(),
                    run_id.clone(),
                    konfig::preise_geladen().ok(),
                    rest,
                ));
            } else if let Some(budget) = &jobbudget {
                spez.kosten_gate = Some(budget.kosten_gate(daten.ledger.clone(), run_id.clone()));
            }
            if zugriff.fuehrt_aus() {
                spez.toolchain = konfig::toolchain_pfade()?;
            }
            if let Some(satz) = &werkzeugsatz {
                if zugriff.fuehrt_aus() {
                    // Skill-Ordner nur lesend in die Sandbox, damit Skripte laufen koennen.
                    for pfad in konfig::skill_pfade_pruefen(&satz.skill_ordner(), &cwd_kanonisch)? {
                        if !spez.toolchain.contains(&pfad) {
                            spez.toolchain.push(pfad);
                        }
                    }
                }
                let erweiterung: Arc<dyn kalnor_provider::LaufErweiterung> = satz.clone();
                spez.erweiterung = Some(erweiterung);
            }
            spez.freigabe_modus = freigabe_modus;
            if let Some(server) = autostart {
                let gescheitert = Arc::clone(&autostart_gescheitert);
                spez.vorstart = Some(Arc::new(move |abbruch, rest| {
                    let ergebnis = crate::llama::lauf::vor_lauf(&server, abbruch, rest);
                    if matches!(
                        ergebnis,
                        Err(kalnor_provider::ProviderFehler::LokalStart(_))
                    ) {
                        gescheitert.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    ergebnis
                }));
            }
            if !args.mcp.is_empty() || args.skills.is_some() {
                spez.auswahl = Some(kalnor_provider::AuswahlEintrag {
                    mcp: args.mcp.clone(),
                    mcp_write: args.mcp_schreiben.clone(),
                    allow_risk: args.mcp_risiko,
                    skills: match crate::werkzeugsatz::SkillAuswahl::parsen(args.skills.as_deref())
                    {
                        crate::werkzeugsatz::SkillAuswahl::Alle => json!("all"),
                        crate::werkzeugsatz::SkillAuswahl::Keine => json!("none"),
                        crate::werkzeugsatz::SkillAuswahl::Liste(l) => json!(l),
                    },
                });
            }
            // Testhaken: kurze Frist fuer offene Freigaben.
            if let Ok(wert) = std::env::var("KALNOR_TEST_APPROVAL_TIMEOUT_MS")
                && let Ok(ms) = wert.parse::<u64>()
            {
                spez.freigabe_frist = Duration::from_millis(ms);
            }
            let transport = Arc::new(HttpClient::neu(TIMEOUT_STANDARD, TIMEOUT_STANDARD));
            let ergebnis = provider_lauf(
                &daten.ledger,
                &spez,
                transport,
                WerkzeugKind::starten,
                abbruch,
            )
            .map(|_| ())
            .map_err(|fehler| fehler.to_string());
            kalnor_provider::freigabe::aufraeumen(&daten.wurzel, &run_id);
            ergebnis
        }
    };

    // Projektion abschliessen: eine neu angelegte Arbeitskopie bekommt die Session-ID
    // des Laufs als Namen, damit `changes`, `apply` und Folgeauftraege sie finden.
    if let Some(projektion) = &mut projektion {
        let session = session_des_laufs(&daten, &run_id);
        if let Some(hinweis) = projektion.abschliessen(session.as_deref()) {
            schreibe_stderr(&hinweis);
        }
    }

    // Broker beenden: Socket zu, Server samt Prozessgruppen beenden, Ordner weg.
    if let Some((broker, _)) = broker {
        broker.beenden();
    }
    if let Some(proxy) = egress_proxy {
        for ev in proxy.geblockte_ereignisse() {
            schreibe_stderr(&format!(
                "egress-proxy blockiert: {} {}:{} ({})",
                ev.methode, ev.host, ev.port, ev.grund
            ));
        }
    }
    kalnor_provider::freigabe::aufraeumen(&daten.wurzel, &run_id);

    let endzustand = match ergebnis {
        Ok(()) => match daten.ledger.zustand(&run_id) {
            Ok(zustand) => zustand.zustand,
            Err(fehler) => {
                schreibe_stderr(&format!("run: Zustand nicht lesbar: {fehler}"));
                "unbekannt".to_owned()
            }
        },
        Err(text) => {
            schreibe_stderr(&text);
            let zustand = daten
                .ledger
                .zustand(&run_id)
                .map(|wert| wert.zustand)
                .unwrap_or_else(|_| "unbekannt".to_owned());
            let ausfall_klasse = daten
                .ledger
                .ereignisse(&run_id)
                .ok()
                .and_then(|ev| letzte_fehlerursache(&ev))
                .map(|f| f.class);
            entferne_pid_datei(&daten.pid_dir, &run_id);
            schreibe_stderr(&format!("run: {run_id}"));
            schreibe_stderr(&format!("status: {zustand}"));
            schreibe_arbeitskopie_hinweis(&daten, &run_id);
            return Ok(RunVersuchErgebnis {
                exit_code: 1,
                run_id,
                ausfall_klasse,
            });
        }
    };
    entferne_pid_datei(&daten.pid_dir, &run_id);

    let ereignisse = match daten.ledger.ereignisse(&run_id) {
        Ok(ereignisse) => ereignisse,
        Err(fehler) => {
            schreibe_stderr(&format!("run: Ereignisse nicht lesbar: {fehler}"));
            schreibe_stderr(&format!("run: {run_id}"));
            schreibe_stderr(&format!("status: {endzustand}"));
            return Ok(RunVersuchErgebnis {
                exit_code: 1,
                run_id,
                ausfall_klasse: None,
            });
        }
    };
    schreibe_stderr(&format!("run: {run_id}"));
    schreibe_stderr(&format!("status: {endzustand}"));
    let fehlerursache = letzte_fehlerursache(&ereignisse);
    if let Some(ursache) = &fehlerursache {
        schreibe_stderr(&format!(
            "fehler: {}",
            fehlermeldung::meldung_jetzt(ursache)
        ));
    }
    schreibe_arbeitskopie_hinweis(&daten, &run_id);
    if let Some(text) = letzter_assistent_text(&ereignisse) {
        schreibe_stdout(&text);
    }
    let exit_code = if endzustand == "succeeded"
        && let Some(budget) = jobbudget
        && let Err(grund) = budget.pruefen(&ereignisse, true)
    {
        schreibe_stderr(&grund);
        1
    } else if endzustand == "succeeded" {
        0
    } else if autostart_gescheitert.load(std::sync::atomic::Ordering::Relaxed) {
        2
    } else {
        1
    };
    Ok(RunVersuchErgebnis {
        exit_code,
        run_id,
        ausfall_klasse: fehlerursache.map(|f| f.class),
    })
}

/// Loest die Schrittfreigabe von `run --step-grant-fd` ein und prueft alle
/// weiteren Optionen gegen sie. Jede Abweichung ist ein Startfehler (Exit 2).
///
/// Nur stdin (`0`) ist als Kanal vorgesehen, siehe `kette::freigabe`. Rolle,
/// Zugriff, Klasse, Backend und Modell der Freigabe sind bindend; der Lauf ist
/// frisch (kein `--resume`, kein `--follows`), ohne MCP und ohne Skills.
fn freigabe_fuer_run(
    args: &RunArgs,
    backend: Backend,
    stufe: Stufe,
    fd: u32,
    cwd: &Path,
) -> Result<crate::kette::freigabe::EingeloesteFreigabe, Fehler> {
    use crate::kette::freigabe::{Startwerte, freigabe_einloesen};
    let fehler = |text: &str| Fehler::Bedienung(format!("run: Schrittfreigabe: {text}"));
    if fd != 0 {
        return Err(fehler("--step-grant-fd unterstützt nur 0 (stdin)"));
    }
    if args.resume.is_some() || args.folgt_auf.is_some() {
        return Err(fehler(
            "ein Schrittlauf ist frisch (weder --resume noch --follows)",
        ));
    }
    if !args.mcp.is_empty()
        || !args.mcp_schreiben.is_empty()
        || args.mcp_risiko
        || args.befehle_netz
        || args.wissen
        || args.skills.as_deref() != Some("none")
    {
        return Err(fehler(
            "ein Schrittlauf läuft ohne MCP, ohne --allow-command-net, ohne --wissen und mit --skills none",
        ));
    }
    let (Some(klasse), Some(zugriff)) = (args.klasse.as_deref(), args.zugriff.as_deref()) else {
        return Err(fehler("--class und --access sind Pflicht"));
    };
    let start = Startwerte {
        basis: cwd.to_string_lossy().into_owned(),
        access: stufe.name().to_owned(),
        class: klasse.to_owned(),
        backend: backend.name().to_owned(),
        model: args.modell.clone(),
        effort: args.effort.clone(),
    };
    if zugriff != stufe.name() {
        return Err(fehler("--access"));
    }
    let daten = konfig::daten_verzeichnis()?;
    crate::kette::freigabe::test_pause_vor_einloesen();
    freigabe_einloesen(&daten, &mut std::io::stdin().lock(), &start)
        .map_err(|f| Fehler::Bedienung(format!("run: {f}")))
}

/// Ob die Optionen ein Gateway verlangen (nur bei claude, codex und agy): MCP-Server,
/// ausdruecklich gewaehlte Skills oder `--wissen`. Ohne Angabe bekommen sie nichts.
pub(super) fn gateway_benutzt(args: &RunArgs) -> bool {
    !args.mcp.is_empty()
        || args.wissen
        || args.skills.is_some()
            && crate::werkzeugsatz::SkillAuswahl::parsen(args.skills.as_deref())
                != crate::werkzeugsatz::SkillAuswahl::Keine
}

/// Gateway eines Laufs (claude, codex): Konfiguration fuer das Modell (nur der
/// Proxy), Auswahl und Ordner des Brokers.
struct GatewayPlan {
    eintrag: kalnor_runner::GatewayEintrag,
    auswahl: crate::werkzeugsatz::Auswahl,
    ordner: PathBuf,
    desktop: Option<crate::werkzeugsatz::DesktopSitzung>,
    target: Option<crate::werkzeugsatz::ZielSitzung>,
}

/// Baut das Gateway fuer claude, codex und agy; prueft vorher Auswahl, Einstufung,
/// Trifecta-Regel und die Ueberschneidung des Datenordners mit dem, was das Modell
/// schreiben kann (ohne etwas zu starten).
fn gateway_bauen(
    backend: Backend,
    args: &RunArgs,
    run_id: &RunId,
    programm: &Path,
    stufe: Stufe,
    freigabe_aktiv: bool,
) -> Result<Option<GatewayPlan>, Fehler> {
    if backend.ist_provider() {
        return Ok(None);
    }
    let benutzt = gateway_benutzt(args) || !args.mcp_schreiben.is_empty() || args.mcp_risiko;
    if !benutzt {
        return Ok(None);
    }
    // Netz fuer die Trifecta-Regel: nur codex auf `exec` mit `--allow-command-net`.
    let netz = zugriff::lauf_hat_netz(backend, stufe, args.befehle_netz);
    let skills = match args.skills.as_deref() {
        None => crate::werkzeugsatz::SkillAuswahl::Keine,
        wert => crate::werkzeugsatz::SkillAuswahl::parsen(wert),
    };
    let wissen = if args.wissen {
        Some(crate::wissen::quellen_laden().map_err(Fehler::Bedienung)?)
    } else if args.kein_wissen || args.recherche_browser || freigabe_aktiv {
        None
    } else {
        crate::wissen::quellen_laden_optional()
    };
    let auswahl = crate::werkzeugsatz::Auswahl {
        mcp: args.mcp.clone(),
        mcp_schreiben: args.mcp_schreiben.clone(),
        risiko_erlauben: args.mcp_risiko,
        skills,
        lauf_hat_netz: netz,
        skill_pfade_zeigen: false,
        recherche: args.recherche_browser,
        wissen,
    };
    let satz = crate::werkzeugsatz::Werkzeugsatz::vorbereiten(
        &auswahl,
        backend.klasse(),
        programm.to_path_buf(),
    )?;
    // Weder Server noch Skills (etwa `--skills all` ohne Skills im Katalog): kein Gateway.
    if satz.is_none() || !gateway_benutzt(args) {
        return Ok(None);
    }
    let cwd = std::fs::canonicalize(&args.cwd).unwrap_or_else(|_| args.cwd.clone());
    konfig::schreibwurzeln_pruefen(&cwd)?;
    let ordner = crate::broker::lauf_ordner(run_id)?;
    let desktop = match (&args.desktop_sitzung, args.desktop_minuten) {
        (Some(app), Some(minuten)) => Some(crate::werkzeugsatz::DesktopSitzung::neu(
            app, minuten, &ordner,
        )),
        _ => None,
    };
    let target = match (&args.target_sitzung, args.target_minuten) {
        (Some(spec), Some(minuten)) => {
            let (server, ziel) =
                crate::werkzeugsatz::ZielSitzung::parsen(spec).map_err(Fehler::Bedienung)?;
            Some(crate::werkzeugsatz::ZielSitzung::neu(
                &server, &ziel, minuten, &ordner,
            ))
        }
        _ => None,
    };
    Ok(Some(GatewayPlan {
        eintrag: kalnor_runner::GatewayEintrag {
            programm: programm.to_path_buf(),
            socket: crate::broker::socket_pfad(&ordner),
            mcp: args.mcp.clone(),
            mcp_write: args.mcp_schreiben.clone(),
            allow_risk: args.mcp_risiko,
            skills: args.skills.clone(),
        },
        auswahl,
        ordner,
        desktop,
        target,
    }))
}

/// Parst `--access` (Standard `read`) und prueft, dass die Stufe fuer das Backend
/// verfuegbar ist; ein gesperrter Grund steht in der Meldung.
fn stufe_parsen(backend: Backend, wert: Option<&str>) -> Result<Stufe, Fehler> {
    let Some(text) = wert else {
        return Ok(zugriff::STANDARD_STUFE);
    };
    let stufe = Stufe::parsen(text).ok_or_else(|| {
        Fehler::Bedienung(format!(
            "ungültiger Zugriff: {text} (erlaubt: none, read, write, exec)"
        ))
    })?;
    if let Some(grund) = zugriff::gesperrt_grund(backend, stufe) {
        return Err(Fehler::Bedienung(format!(
            "run: --access {text} ist für {} nicht verfügbar: {grund}",
            backend.name()
        )));
    }
    Ok(stufe)
}

/// Prueft, dass nur zusammenpassende Optionen gesetzt sind.
pub(super) fn pruefe_backend_optionen(
    backend: Backend,
    args: &RunArgs,
    stufe: Stufe,
) -> Result<(), Fehler> {
    if args.befehle_netz && (backend != Backend::Codex || stufe != Stufe::Ausfuehren) {
        return Err(Fehler::Bedienung(
            "run: --allow-command-net gilt nur für --backend codex mit --access exec".to_owned(),
        ));
    }
    if backend != Backend::Agy && args.agent.is_some() {
        return Err(Fehler::Bedienung(
            "run: --agent gilt nur für --backend agy".to_owned(),
        ));
    }
    if backend != Backend::Agy && args.stream_input {
        return Err(Fehler::Bedienung(
            "run: --stream-input gilt nur für --backend agy".to_owned(),
        ));
    }
    if let Some(tier) = args.service_tier.as_deref() {
        match (backend, tier) {
            (Backend::Codex, "fast" | "flex") | (Backend::Claude, "fast") => {}
            (Backend::Claude, "flex") => {
                return Err(Fehler::Bedienung(
                    "run: --service-tier flex gilt nur für --backend codex (claude kennt nur fast)"
                        .to_owned(),
                ));
            }
            _ => {
                return Err(Fehler::Bedienung(format!(
                    "run: --service-tier {tier} wird von {} nicht unterstützt",
                    backend.name()
                )));
            }
        }
    }
    if backend != Backend::Claude && args.fallback_model.is_some() {
        return Err(Fehler::Bedienung(
            "run: --fallback-model gilt nur für --backend claude".to_owned(),
        ));
    }
    if backend != Backend::Claude && args.max_budget_usd.is_some() {
        return Err(Fehler::Bedienung(
            "run: --max-budget-usd gilt nur für --backend claude".to_owned(),
        ));
    }
    if let Some(budget) = args.max_budget_usd.as_deref() {
        kalnor_runner::claude_pruefe_budget("max-budget-usd", budget)
            .map_err(|_| Fehler::Bedienung(format!("run: --max-budget-usd ungültig: {budget}")))?;
    }
    if let Some(fallback) = args.fallback_model.as_deref()
        && (fallback.is_empty() || fallback.starts_with('-'))
    {
        return Err(Fehler::Bedienung(format!(
            "run: --fallback-model ungültig: {fallback}"
        )));
    }
    if backend == Backend::Agy
        && (!args.bild_anhaenge.is_empty() || !args.bild_dateien.is_empty())
        && stufe == Stufe::Kein
    {
        return Err(Fehler::Bedienung(
            "run: Bildanhänge bei agy erfordern mindestens Lesezugriff (--access read, write oder exec)."
                .to_owned(),
        ));
    }
    if args.egress_proxy {
        let _ = crate::egress::politik_fuer_backend(backend, &args.egress_erlaubt)?;
    }
    if args.recherche_browser {
        if !matches!(backend, Backend::Claude | Backend::Codex) {
            return Err(Fehler::Bedienung(
                "run: --research-browser gibt es nur mit claude und codex".to_owned(),
            ));
        }
        if stufe != Stufe::Kein {
            return Err(Fehler::Bedienung(
                "run: --research-browser gilt nur mit --access none".to_owned(),
            ));
        }
        if !args.mcp.is_empty()
            || !args.mcp_schreiben.is_empty()
            || args.mcp_risiko
            || args.wissen
            || args.skills.as_deref().is_some_and(|s| s != "none")
            || !args.bild_anhaenge.is_empty()
            || !args.bild_dateien.is_empty()
        {
            return Err(Fehler::Bedienung(
                "run: --research-browser geht nicht zusammen mit --mcp, --mcp-write, \
                 --mcp-allow-risk, --wissen, Skills oder Bildanhängen"
                    .to_owned(),
            ));
        }
        return Ok(());
    }
    if let Some(app) = args.desktop_sitzung.as_deref() {
        if !matches!(backend, Backend::Claude | Backend::Codex) {
            return Err(Fehler::Bedienung(
                "run: --desktop-session gibt es nur mit claude und codex (Gateway)".to_owned(),
            ));
        }
        if backend.klasse() == Vertraulichkeitsklasse::ApiExtern {
            return Err(Fehler::Vertraulichkeit(
                "run: --desktop-session nie für die Klasse external".to_owned(),
            ));
        }
        crate::werkzeugsatz::DesktopSitzung::app_pruefen(app).map_err(Fehler::Bedienung)?;
        crate::werkzeugsatz::DesktopSitzung::sperre_pruefen(app).map_err(Fehler::Bedienung)?;
        if !matches!(args.desktop_minuten, Some(1..=60)) {
            return Err(Fehler::Bedienung(
                "run: --desktop-minutes muss 1 bis 60 sein".to_owned(),
            ));
        }
        let server = crate::werkzeugsatz::DESKTOP_SERVER;
        if !args.mcp.iter().any(|m| m == server) || !args.mcp_schreiben.iter().any(|m| m == server)
        {
            return Err(Fehler::Bedienung(format!(
                "run: --desktop-session braucht --mcp {server} und --mcp-write {server}"
            )));
        }
    }
    if let Some(spec) = args.target_sitzung.as_deref() {
        if backend.ist_provider() {
            return Err(Fehler::Bedienung(
                "run: --target-session gibt es nur mit Gateway-Backends (claude, codex, agy)"
                    .to_owned(),
            ));
        }
        if backend.klasse() == Vertraulichkeitsklasse::ApiExtern {
            return Err(Fehler::Vertraulichkeit(
                "run: --target-session nie für die Klasse external".to_owned(),
            ));
        }
        let (server, _) =
            crate::werkzeugsatz::ZielSitzung::parsen(spec).map_err(Fehler::Bedienung)?;
        if !matches!(args.target_minuten, Some(1..=60)) {
            return Err(Fehler::Bedienung(
                "run: --target-minutes muss 1 bis 60 sein".to_owned(),
            ));
        }
        if !args.mcp.iter().any(|m| m == &server)
            || !args.mcp_schreiben.iter().any(|m| m == &server)
        {
            return Err(Fehler::Bedienung(format!(
                "run: --target-session braucht --mcp {server} und --mcp-write {server}"
            )));
        }
    }
    if !backend.ist_provider() {
        // claude, codex und agy bekommen MCP und Skills nur ueber das Gateway.
        if !args.mcp_schreiben.is_empty() && !args.freigabe_extern {
            return Err(Fehler::Bedienung(
                "run: --mcp-write mit claude, codex oder agy braucht --approval-external: Freigaben \
                 entscheidet kalnor approve, die Arbeitsfläche oder der Chat"
                    .to_owned(),
            ));
        }
    }
    if !stufe.schreibt() && !args.mcp_schreiben.is_empty() {
        return Err(Fehler::Bedienung(format!(
            "run: --mcp-write braucht --access write oder exec; {} ist eine Schreibobergrenze \
             (schreibende MCP-Werkzeuge wären sonst ein Weg an der Stufe vorbei)",
            stufe.name()
        )));
    }
    if stufe == Stufe::Kein && (gateway_benutzt(args) || !args.mcp.is_empty()) {
        return Err(Fehler::Bedienung(
            "run: --access none heißt keine Werkzeuge; --mcp und --skills gehen erst ab read"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Loest das Programm eines Backends zu einem absoluten, kanonischen Pfad auf.
fn programm_pruefen(programm: &Path, name: &str) -> Result<PathBuf, Fehler> {
    codex::programm_aufloesen(programm, std::env::var_os("PATH").as_deref()).ok_or_else(|| {
        Fehler::Bedienung(format!(
            "run: {name}-Programm nicht gefunden: {}",
            programm.display()
        ))
    })
}

/// Baut Profil und Aufrufdetails des Backends; prueft alle Werte vor jedem
/// Seiteneffekt. `projektion` (claude, codex, agy) haengt das Projekt als Arbeitskopie
/// in die Huelle.
#[allow(clippy::too_many_arguments)]
fn lauf_plan(
    backend: Backend,
    args: &RunArgs,
    run_id: &RunId,
    prompt: &str,
    gateway: Option<&kalnor_runner::GatewayEintrag>,
    stufe: Stufe,
    projektion: Option<&Projektion>,
    codex_ablage: Option<&Path>,
    hat_bilder: bool,
    codex_bild_ordner: Option<&Path>,
    codex_bild_pfade: &[PathBuf],
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
) -> Result<LaufPlan, Fehler> {
    match backend {
        Backend::Claude => {
            let (tools, erlaubte_regeln) = zugriff::claude_werkzeuge(stufe);
            let profil = ClaudeProfil {
                model: args
                    .modell
                    .clone()
                    .unwrap_or_else(|| STANDARD_MODELL.to_owned()),
                tools,
                erlaubte_regeln,
                resume: args.resume.clone(),
                gateway: gateway.cloned(),
                // Bash laeuft nur in claudes Befehls-Sandbox, ohne Netz.
                befehle_sandbox: stufe.fuehrt_aus(),
                effort: args.effort.clone(),
                mit_bildern: hat_bilder,
                fast_mode: args.service_tier.as_deref() == Some("fast"),
                fallback_model: args.fallback_model.clone(),
                max_budget_usd: args.max_budget_usd.clone(),
            };
            pruefe_profilwerte(&profil)?;
            let cwd = std::fs::canonicalize(&args.cwd)?;
            let programm = programm_pruefen(&claude_programm(), "claude")?;
            let projektion = projektion
                .ok_or_else(|| Fehler::Bedienung("run: Projektion fehlt (claude)".to_owned()))?;
            let huelle = crate::huelle::claude_huelle(
                &profil,
                prompt,
                &cwd,
                &programm,
                projektion,
                &konfig::daten_verzeichnis()?,
                egress_bridge,
            )?;
            Ok(LaufPlan::Claude {
                profil,
                programm,
                cwd,
                huelle,
            })
        }
        Backend::Codex => {
            let sandbox = if stufe.schreibt() {
                CodexSandbox::WorkspaceWrite
            } else {
                CodexSandbox::ReadOnly
            };
            let programm = programm_pruefen(&codex::codex_programm(), "codex")?;
            let (lese_pfade, gesperrte_pfade) =
                codex::rechte_pfade(&programm, &codex::codex_home_fuer_lauf()?);
            let profil = CodexProfil {
                model: args.modell.clone(),
                sandbox,
                resume: args.resume.clone(),
                gateway: gateway.cloned(),
                // Befehle haben nur auf `exec` mit `--allow-command-net` Netz; `none` laeuft ohne Shell.
                befehle_netz: stufe.fuehrt_aus() && args.befehle_netz,
                ohne_shell: stufe == Stufe::Kein,
                lese_pfade,
                gesperrte_pfade,
                effort: args.effort.clone(),
                service_tier: args.service_tier.clone(),
                bild_pfade: codex_bild_pfade.to_vec(),
            };
            pruefe_codex_profilwerte(&profil)?;
            // `-C` und die Sandbox brauchen einen absoluten Pfad.
            let cwd = std::fs::canonicalize(&args.cwd)?;
            let projektion = projektion
                .ok_or_else(|| Fehler::Bedienung("run: Projektion fehlt (codex)".to_owned()))?;
            let ablage = codex_ablage
                .ok_or_else(|| Fehler::Bedienung("run: Sitzungsablage fehlt (codex)".to_owned()))?;
            let huelle = codex::huelle_fuer_lauf(
                &profil,
                prompt,
                &cwd,
                &programm,
                gateway,
                projektion,
                ablage,
                codex_bild_ordner,
                egress_bridge,
            )?;
            Ok(LaufPlan::Codex {
                profil,
                programm,
                cwd,
                huelle,
            })
        }
        Backend::Agy => {
            let modell =
                agy::modell_aufloesen_standard(args.modell.as_deref(), args.effort.as_deref());
            pruefe_agy_profilwerte(
                modell.as_deref(),
                args.effort.as_deref(),
                args.agent.as_deref(),
                args.resume.as_deref(),
            )?;
            let cwd = std::fs::canonicalize(&args.cwd)?;
            let programm = programm_pruefen(&agy::agy_programm(), "agy")?;
            let projektion = projektion
                .ok_or_else(|| Fehler::Bedienung("run: Projektion fehlt (agy)".to_owned()))?;
            let stream_input =
                args.stream_input || prompt.starts_with('-') || prompt.len() > 32 * 1024;
            let (huelle, profil, laufzeit) = agy::huelle_fuer_lauf(
                run_id,
                stufe,
                modell,
                args.effort.clone(),
                args.agent.clone(),
                args.resume.clone(),
                stream_input,
                prompt,
                &cwd,
                &programm,
                gateway,
                projektion,
                &konfig::daten_verzeichnis()?,
                codex_bild_ordner,
                egress_bridge,
            )?;
            Ok(LaufPlan::Agy {
                profil,
                programm,
                cwd,
                huelle,
                laufzeit,
            })
        }
        Backend::Anbieter(_) | Backend::Lokal => {
            let modell = args.modell.clone().unwrap_or_else(|| {
                backend
                    .standard_modell()
                    .unwrap_or_else(|| "unknown".to_owned())
            });
            if modell.starts_with('-') {
                return Err(Fehler::Bedienung(
                    "run: Modell darf nicht mit '-' beginnen".to_owned(),
                ));
            }
            // Die Ueberschreibung `KALNOR_PROVIDER_BASE_URL` gilt nur mit Loopback (E7): kein
            // stiller Rueckfall auf den Standard, Bedienfehler (Exit 2).
            kalnor_provider::basis_url_ueberschreibung_pruefen()
                .map_err(|text| Fehler::Bedienung(format!("run: {text}")))?;
            let mut autostart = None;
            let mut kontext_fenster_tokens = STANDARD_KONTEXT_FENSTER_TOKENS;
            let profil = match backend {
                Backend::Anbieter(_) => {
                    let eintrag = backend.eintrag().ok_or_else(|| {
                        Fehler::Bedienung(format!("run: Anbieter {} fehlt", backend.name()))
                    })?;
                    modell_pruefen(eintrag, args.modell.as_deref(), &modell)?;
                    if let Some(tokens) = eintrag
                        .models
                        .iter()
                        .find(|m| m.id == modell)
                        .and_then(|m| m.context_tokens)
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|&n| n > 0)
                    {
                        kontext_fenster_tokens = tokens;
                    }
                    if hat_bilder {
                        let vision = eintrag
                            .models
                            .iter()
                            .find(|m| m.id == modell)
                            .is_some_and(|m| m.vision);
                        if !vision {
                            return Err(Fehler::Bedienung(
                                "Das gewählte Modell unterstützt keine Bilder.".to_owned(),
                            ));
                        }
                    }
                    let mut profil = backend
                        .anbieter_profil(modell)
                        .map_err(|text| Fehler::Bedienung(format!("run: {text}")))?;
                    // `--effort` ist hier schon gegen `effort::stufen_fuer` geprueft
                    // (nur `anthropic_messages` kennt Stufen).
                    profil.reasoning_effort.clone_from(&args.effort);
                    profil
                }
                Backend::Lokal => {
                    let ziel = lokal::aufloesen(args.modell.as_deref())?;
                    // Der Autostart eines gestoppten verwalteten Servers gehoert zum Lauf
                    // (Lauf-ID, Ledger, Abbruch, Zeitlimit): er folgt in `run`, nicht hier.
                    autostart = ziel.server.managed.is_some().then(|| ziel.server.clone());
                    kontext_fenster_tokens = 64_000;
                    let mut profil = AnbieterProfil::lokal_server(
                        ziel.modell,
                        &ziel.server.name,
                        &ziel.server.kind,
                        ziel.server.v1_url(),
                    );
                    if let Some(stufe) = &args.reasoning {
                        lokal::reasoning_pruefen(&ziel.server, stufe)?;
                        profil.reasoning_effort = Some(stufe.clone());
                    }
                    profil
                }
                Backend::Claude | Backend::Codex | Backend::Agy => unreachable!(),
            };
            if args.reasoning.is_some() && backend != Backend::Lokal {
                return Err(Fehler::Bedienung(
                    "run: --reasoning gibt es nur mit --backend local".to_owned(),
                ));
            }
            let schluessel = provider_schluessel_fuer(&profil)?;
            let cwd = std::fs::canonicalize(&args.cwd)?;
            // Wie bei claude und codex: ein cwd in oder gleich einem geschuetzten Pfad (oder
            // $HOME) ist abgelehnt; enthaelt er einen, blendet die Huelle ihn aus.
            konfig::bindquellen_pruefen(
                &[("Arbeitsverzeichnis der Hülle".to_owned(), cwd.clone())],
                &konfig::geschuetzte_pfade()?,
                true,
                "Bindquelle der Lese-Hülle",
            )?;
            let programm = std::env::current_exe()?;
            let zugriff = zugriff_fuer_provider(stufe);
            let standard_runden = match zugriff {
                Zugriff::Kein | Zugriff::Lesen => 20,
                Zugriff::Schreiben => 30,
                Zugriff::Ausfuehren => 40,
            };
            let max_runden = args.max_runden.unwrap_or(standard_runden);
            Ok(LaufPlan::Provider {
                profil,
                programm,
                cwd,
                schluessel,
                max_runden,
                kontext_fenster_tokens,
                zugriff,
                sitzung: None,
                verlauf: Vec::new(),
                autostart,
                geheimnisdateien: args.geheimnisdateien,
            })
        }
    }
}

/// Raeumt Live-Dateien beendeter oder verwaister Laeufe auf (`recover`, Start der
/// Arbeitsflaeche). `zustand` liefert den Zustand eines Laufs oder `None` fuer einen
/// unbekannten Lauf; Dateien unbekannter Laeufe werden erst nach einem Tag geloescht.
pub(crate) fn live_aufraeumen(wurzel: &Path, zustand: impl Fn(&RunId) -> Option<String>) {
    for run_id in kalnor_provider::live::vorhandene(wurzel) {
        let weg = match zustand(&run_id) {
            Some(zustand) => ist_terminal_zustand(&zustand),
            None => std::fs::metadata(kalnor_provider::live::pfad(wurzel, &run_id))
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|zeit| zeit.elapsed().ok())
                .is_some_and(|alter| alter > Duration::from_secs(24 * 3600)),
        };
        if weg {
            kalnor_provider::live::loeschen(wurzel, &run_id);
        }
    }
}

/// Entscheidet, ob ein Provider-Lauf die Antwort als Strom holt: `--stream=on|always` und
/// `off|never` gehen vor; bei `auto` (oder ohne Angabe) gilt `KALNOR_STREAM` (`0`, `false`,
/// `off` bzw. `1`, `true`, `on`), sonst die Voreinstellung des Anbieters. Kettenschritte
/// (`kettenschritt`) streamen nie, auch nicht mit `--stream=on`.
pub(crate) fn strom_entscheidung(
    flag: Option<&str>,
    standard: bool,
    umgebung: Option<&str>,
    kettenschritt: bool,
) -> bool {
    if kettenschritt {
        return false;
    }
    match flag {
        Some("on" | "always") => true,
        Some("off" | "never") => false,
        _ => match umgebung.map(str::trim) {
            Some("0" | "false" | "off") => false,
            Some("1" | "true" | "on") => true,
            _ => standard,
        },
    }
}

/// Ein Modell muss im Registry-Eintrag stehen, ausser er erlaubt freie Modelle
/// (`allow_unlisted_models`); ohne Standardmodell und ohne `--model` ist das Modell leer.
pub(super) fn modell_pruefen(
    eintrag: &Anbieter,
    gewaehlt: Option<&str>,
    modell: &str,
) -> Result<(), Fehler> {
    if gewaehlt.is_none() && eintrag.standard_modell().is_none() {
        return Err(Fehler::Bedienung(format!(
            "run: Anbieter {} hat kein Standardmodell; gib --model an",
            eintrag.id
        )));
    }
    if !eintrag.allow_unlisted_models && !eintrag.models.iter().any(|m| m.id == modell) {
        let bekannt: Vec<&str> = eintrag.models.iter().map(|m| m.id.as_str()).collect();
        return Err(Fehler::Bedienung(format!(
            "run: Modell {modell} steht nicht in der Registry von {} (bekannt: {})",
            eintrag.id,
            bekannt.join(", ")
        )));
    }
    Ok(())
}

/// Prueft Codex-Profilwerte, bevor irgendein Seiteneffekt entsteht.
pub(super) fn pruefe_codex_profilwerte(profil: &CodexProfil) -> Result<(), Fehler> {
    let werte = [("Modell", profil.modell()), ("Session", profil.resume_id())];
    for (name, wert) in werte {
        if let Some(wert) = wert
            && wert.starts_with('-')
        {
            return Err(Fehler::Bedienung(format!(
                "run: {name} darf nicht mit '-' beginnen: {wert}"
            )));
        }
    }
    Ok(())
}

/// Prueft Agy-Profilwerte, bevor irgendein Seiteneffekt entsteht.
pub(super) fn pruefe_agy_profilwerte(
    modell: Option<&str>,
    effort: Option<&str>,
    agent: Option<&str>,
    conversation: Option<&str>,
) -> Result<(), Fehler> {
    for (name, wert) in [
        ("Modell", modell),
        ("Effort", effort),
        ("Agent", agent),
        ("Session", conversation),
    ] {
        if let Some(wert) = wert.filter(|w| !w.is_empty())
            && wert.starts_with('-')
        {
            return Err(Fehler::Bedienung(format!(
                "run: {name} darf nicht mit '-' beginnen: {wert}"
            )));
        }
    }
    if let Some(agent) = agent.filter(|w| !w.is_empty())
        && (agent.len() > 64
            || !agent
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
    {
        return Err(Fehler::Bedienung(
            "run: Agent darf höchstens 64 ASCII-Zeichen (A-Z, 0-9, ., _, -) enthalten".to_owned(),
        ));
    }
    Ok(())
}

/// Entfernt die PID-Datei eines beendeten Laufs, falls vorhanden.
/// Entfernt die PID-Datei eines Laufs, aber nur wenn seine Lauf-cgroup nachweislich weg
/// ist. Blieb sie nach einem fehlgeschlagenen Aufraeumen (Ueberlebende) bestehen, bleibt die
/// PID-Datei, damit `recover` (und der Ketten-Supervisor) sie findet. Eine nicht lesbare
/// PID-Datei bleibt ebenfalls.
pub(crate) fn entferne_pid_datei(pid_dir: &Path, run_id: &RunId) {
    let pfad = pid_dir.join(run_id.as_str());
    match PidDatei::lesen(&pfad) {
        Ok(pid) => {
            if kalnor_runner::LaufCgroup::aus_pfad(pid.cgroup_pfad).existiert() {
                return;
            }
        }
        Err(kalnor_runner::PidDateiFehler::Io(f)) if f.kind() == ErrorKind::NotFound => return,
        Err(_) => return,
    }
    let _ = std::fs::remove_file(pfad);
}

/// Durfte der Lauf Dateien aendern? Bei fehlender Angabe (Altbestand) ja.
pub(crate) fn hat_schreibrecht(ereignisse: &[kalnor_protocol::Ereignis]) -> bool {
    ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::TaskSubmitted(t) => Some(t.access),
            _ => None,
        })
        .is_none_or(|zugriff| {
            !matches!(
                zugriff,
                Some(kalnor_protocol::ZugriffArt::Kein | kalnor_protocol::ZugriffArt::Lesen)
            )
        })
}

/// Gibt auf stderr einen Hinweis aus, wenn der Lauf offene, uebernehmbare
/// Aenderungen in einer Arbeitskopie hinterlassen hat.
pub(super) fn schreibe_arbeitskopie_hinweis(daten: &Daten, run_id: &RunId) {
    // Laeufe ohne Schreibrecht (Planer, Review) aendern nichts; der Hinweis stimmt dort nicht.
    if !daten
        .ledger
        .ereignisse(run_id)
        .is_ok_and(|e| hat_schreibrecht(&e))
    {
        return;
    }
    if let Some(wt) = worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), run_id)
        && let Ok(st) = wt.status()
        && (st.commits_ahead > 0 || st.dirty_files > 0)
    {
        schreibe_stderr(&format!(
            "Hinweis: Aufgaben-Branch {} ({} Commits, {} geändert) - `kalnor worktree merge {run_id}` zum Übernehmen",
            st.branch, st.commits_ahead, st.dirty_files
        ));
        return;
    }
    let offen = offene_aenderungen_anzahl(daten, run_id);
    if offen > 0 {
        let einzel = if offen == 1 {
            "Änderung"
        } else {
            "Änderungen"
        };
        schreibe_stderr(&format!(
            "Hinweis: {offen} offene {einzel} - `kalnor changes {run_id}` zum Ansehen, `kalnor apply {run_id}` zum Übernehmen"
        ));
    }
}

/// Provider-Stufe zur gemeinsamen Zugriffsstufe.
pub(super) fn zugriff_fuer_provider(stufe: Stufe) -> Zugriff {
    match stufe {
        Stufe::Kein => Zugriff::Kein,
        Stufe::Lesen => Zugriff::Lesen,
        Stufe::Schreiben => Zugriff::Schreiben,
        Stufe::Ausfuehren => Zugriff::Ausfuehren,
    }
}

/// Bestimmt die Zugriffsstufe fuer `task_submitted` (fuer alle Backends gleich).
pub(super) fn zugriff_art(backend: Backend, args: &RunArgs) -> ZugriffArt {
    match stufe_parsen(backend, args.zugriff.as_deref()).unwrap_or(zugriff::STANDARD_STUFE) {
        Stufe::Kein => ZugriffArt::Kein,
        Stufe::Lesen => ZugriffArt::Lesen,
        Stufe::Schreiben => ZugriffArt::Schreiben,
        Stufe::Ausfuehren => ZugriffArt::Ausfuehren,
    }
}

/// Session-ID eines Laufs aus `run_started`.
fn session_des_laufs(daten: &Daten, run_id: &RunId) -> Option<String> {
    daten
        .ledger
        .ereignisse(run_id)
        .ok()?
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => gestartet.session_id.bekannt().cloned(),
            _ => None,
        })
        .filter(|session| !session.is_empty())
}

/// Prueft die Klasse eines Provider-Backends, bevor ein Seiteneffekt entsteht.
pub(super) fn provider_klasse(
    backend: Backend,
    klasse_flag: Option<&str>,
) -> Result<Option<Vertraulichkeitsklasse>, Fehler> {
    match klasse_flag {
        Some("external") => Ok(Some(Vertraulichkeitsklasse::ApiExtern)),
        Some(wert) => Err(Fehler::Vertraulichkeit(format!(
            "run: --backend {} verlangt --class external; gesetzt ist {wert}",
            backend.name()
        ))),
        None => Err(Fehler::Vertraulichkeit(format!(
            "run: --backend {} verlangt --class external; ohne --class wird abgelehnt",
            backend.name()
        ))),
    }
}

/// Prueft den Provider-Schluessel aus einem bereits gelesenen Umgebungswert.
pub(super) fn provider_schluessel_aus(
    profil: &AnbieterProfil,
    wert: Option<&str>,
) -> Result<String, Fehler> {
    wert.filter(|wert| !wert.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            Fehler::Provider(kalnor_provider::ProviderFehler::Bedienung(format!(
                "Umgebungsvariable {} fehlt oder ist leer; \
                 setze den Anbieter-Schluessel, bevor du kalnor run startest",
                profil.schluessel_variable
            )))
        })
}

/// Liefert den Schluessel eines Provider-Profils; lokale Dienste brauchen
/// keinen Schluessel.
fn provider_schluessel_fuer(profil: &AnbieterProfil) -> Result<String, Fehler> {
    if matches!(profil.auth, AuthArt::Kein) {
        return Ok(String::new());
    }
    let wert = crate::konfig::anbieter_schluessel(&profil.schluessel_variable);
    let schluessel = provider_schluessel_aus(profil, wert.as_deref())?;
    // Der Schluessel des aktiven Laufs wird auch ab 6 Zeichen geschwaerzt (Ledger, Rohstrom).
    kalnor_security::aktiven_schluessel_merken(&profil.schluessel_variable, &schluessel);
    // S7: Ein Kopfzeilenwert aus der Datei darf den Schluessel nie enthalten (er ginge sonst
    // auch dorthin, wo nur die Datei hinsieht, und in Fehlermeldungen des Anbieters).
    if profil
        .extra_headers
        .iter()
        .any(|(_, wert)| wert.contains(&schluessel))
    {
        return Err(Fehler::Provider(
            kalnor_provider::ProviderFehler::Bedienung(format!(
                "Anbieter {}: S7 verletzt: ein Wert in dialect.extra_headers enthält den Schlüssel aus {}",
                profil.name, profil.schluessel_variable
            )),
        ));
    }
    Ok(schluessel)
}

struct GeladenesBild {
    mime: &'static str,
    ext: &'static str,
    daten: Vec<u8>,
}

pub(crate) const MAX_BILD_ANHAENGE: usize = 10;

pub(super) fn bild_anzahl_pruefen(anzahl: usize) -> Result<(), Fehler> {
    if anzahl > MAX_BILD_ANHAENGE {
        return Err(Fehler::Bedienung(format!(
            "run: höchstens {MAX_BILD_ANHAENGE} Bildanhänge je Auftrag"
        )));
    }
    Ok(())
}

fn lade_bild_anhaenge(daten: &Path, ids: &[String]) -> Result<Vec<GeladenesBild>, Fehler> {
    bild_anzahl_pruefen(ids.len())?;
    let mut einmalig = std::collections::BTreeSet::new();
    let dir = daten.join("anhaenge");
    ids.iter()
        .map(|id| {
            if id.len() != 32
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || !einmalig.insert(id.as_str())
            {
                return Err(Fehler::Bedienung(format!(
                    "run: ungültige oder doppelte --image-attachment-ID: {id}"
                )));
            }
            lade_bild_datei(&dir.join(format!("{id}.orig")))
        })
        .collect()
}

fn lade_bild_datei(pfad: &Path) -> Result<GeladenesBild, Fehler> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let fehler = |grund: &dyn std::fmt::Display| {
        Fehler::Bedienung(format!("run: Bildanhang {}: {grund}", pfad.display()))
    };
    let datei = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(pfad)
        .map_err(|grund| fehler(&grund))?;
    let max = crate::bilder::BILD_MAX_BYTES as u64;
    let meta = datei.metadata()?;
    if !meta.is_file() || meta.len() > max {
        return Err(fehler(&"keine reguläre Datei oder größer als 5 MiB"));
    }
    let mut roh = Vec::new();
    datei.take(max + 1).read_to_end(&mut roh)?;
    let (daten, mime, ext) = crate::bilder::bereinigen(&roh).map_err(|grund| fehler(&grund))?;
    Ok(GeladenesBild { mime, ext, daten })
}

/// Prueft Profilwerte, bevor irgendein Seiteneffekt entsteht.
pub(super) fn pruefe_profilwerte(profil: &ClaudeProfil) -> Result<(), Fehler> {
    let mut werte = vec![("Modell", profil.model.as_str())];
    werte.extend(profil.tools.iter().map(|wert| ("Werkzeug", wert.as_str())));
    werte.extend(
        profil
            .erlaubte_regeln
            .iter()
            .map(|wert| ("Regel", wert.as_str())),
    );
    if let Some(session) = &profil.resume
        && !session.is_empty()
    {
        werte.push(("Session", session.as_str()));
    }
    for (name, wert) in werte {
        if wert.starts_with('-') {
            return Err(Fehler::Bedienung(format!(
                "run: {name} darf nicht mit '-' beginnen: {wert}"
            )));
        }
    }
    Ok(())
}

/// Pfad zum claude-Programm; `KALNOR_CLAUDE_BIN` ersetzt nur diesen Pfad.
pub(crate) fn claude_programm() -> PathBuf {
    std::env::var_os("KALNOR_CLAUDE_BIN")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("claude"))
}
