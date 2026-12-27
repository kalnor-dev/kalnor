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
        /// Zusaetzliche, nur lesend eingebundene Ordner.
        lese_ordner: Vec<crate::huelle::LeseOrdner>,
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
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigen Parametern, Vertraulichkeitsverstoesen, Datenordner- oder Laufzeitfehlern.
pub fn run(args: RunArgs, abbruch: &Abbruch) -> Result<i32, Fehler> {
    if args.route.as_deref() == Some("auto") {
        return run_auto(args, abbruch);
    }
    if args.max_tier.is_some() {
        return Err(Fehler::Bedienung(
            "run: --max-tier is only valid with --route auto".to_owned(),
        ));
    }
    if args.budget_equiv_usd.is_some() {
        return Err(Fehler::Bedienung(
            "run: --budget-equiv-usd is only valid with --route auto".to_owned(),
        ));
    }
    if args.explain {
        return Err(Fehler::Bedienung(
            "run: --explain is only valid with --route auto".to_owned(),
        ));
    }
    run_einzelversuch(args, None, None, abbruch).map(|erg| erg.exit_code)
}

/// Fuehrt `kalnor run --route auto` aus: deterministische Wahl ueber den
/// 15-Filter-Router (`kette/router.rs`), optional `--explain`, und Sidestep-Failover
/// bei `rate_limited`/`overloaded`.
fn run_auto(args: RunArgs, abbruch: &Abbruch) -> Result<i32, Fehler> {
    let (cwd_kanonisch, stufe, budget_equiv_micro_usd, mut datenklasse) =
        run_auto_validieren(&args)?;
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
                "run: missing prompt or image attachment".to_owned(),
            ));
        }
        if p.starts_with('-') {
            return Err(Fehler::Bedienung(
                "run: prompt must not start with '-'".to_owned(),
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

    run_auto_schleife(
        &args,
        &klasse_name,
        &prompt.unwrap_or_default(),
        &mut planer,
        abbruch,
    )
}

fn run_auto_validieren(
    args: &RunArgs,
) -> Result<(PathBuf, Stufe, Option<u64>, Vertraulichkeitsklasse), Fehler> {
    if args.backend.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto selects the backend automatically; do not pass --backend".to_owned(),
        ));
    }
    if args.modell.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto selects the model automatically; do not pass --model".to_owned(),
        ));
    }
    if args.step_grant_fd.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto cannot be combined with --step-grant-fd".to_owned(),
        ));
    }
    if args.resume.is_some() {
        return Err(Fehler::Bedienung(
            "run: --route auto cannot be combined with --resume (session belongs to a fixed backend/model)".to_owned(),
        ));
    }
    if !args.cwd.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "run: --cwd is not a directory: {}",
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
                "run: invalid access level: {wert}"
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
    let datenklasse = if let Some(wert) = args.klasse.as_deref() {
        let gewaehlt = konfig::klasse_parsen(wert)?;
        if let Some((mindest, quelle)) = &projekt_vertr.mindest_klasse
            && !gewaehlt.darf_klasse(*mindest)
        {
            return Err(Fehler::Vertraulichkeit(format!(
                "run: working directory {} requires at least class {} ({}); \
                 --class {wert} cannot downgrade it",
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
    Ok((cwd_kanonisch, stufe, budget_equiv_micro_usd, datenklasse))
}

fn run_auto_schleife(
    args: &RunArgs,
    klasse_name: &str,
    prompt: &str,
    planer: &mut routing::AutoRoutePlaner,
    abbruch: &Abbruch,
) -> Result<i32, Fehler> {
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
        versuch_args.klasse = Some(klasse_name.to_owned());
        versuch_args.prompt_stdin = false;
        versuch_args.prompt.clear();

        let erg = run_einzelversuch(
            versuch_args,
            Some(prompt.to_owned()),
            routing_event,
            abbruch,
        )?;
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
                "run: failure ({}) on {} -> sidestep to {}",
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
                "run: failure ({}) on {}; no sidestep possible: {grund} ({})",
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
    let vor = run_vorbereiten(&mut args, prompt_override)?;
    let _nutzung = run_nutzung_beginnen(&vor)?;
    let _folge_sperre = run_folge_sperre_beginnen(&args, &vor)?;
    let (geladene_bilder, _bild_temp) = run_bilder_laden(
        &vor.daten_pfad,
        &vor.cwd_kanonisch,
        &args,
        vor.backend,
        &vor.run_id,
    )?;
    let gateway_plan = gateway_bauen(
        vor.backend,
        &args,
        &vor.run_id,
        &vor.trampolin,
        vor.stufe,
        vor.freigabe.is_some(),
    )?;
    let gateway = gateway_plan.as_ref().map(|g| g.eintrag.clone());
    let (mut projektion, vorhandene_ak_id, codex_ablage) = run_projektion_bauen(
        &vor.daten_pfad,
        &vor.cwd_kanonisch,
        vor.backend,
        vor.stufe,
        &args,
        &vor.run_id,
        vor.freigabe.as_ref(),
        vor.folgt_auf.as_ref(),
    )?;
    let modell_prompt = run_modell_prompt(
        &vor.prompt,
        &geladene_bilder,
        vor.backend,
        _bild_temp.as_ref(),
    );
    let egress_proxy = run_egress_proxy_starten(&args, vor.backend, &vor.run_id)?;
    let egress_bridge = run_egress_bridge_bauen(egress_proxy.as_ref(), &vor.trampolin);
    let mut plan = run_plan_vorbereiten(
        vor.backend,
        &args,
        &vor.run_id,
        &modell_prompt,
        gateway.as_ref(),
        vor.stufe,
        &mut projektion,
        codex_ablage.as_deref(),
        &geladene_bilder,
        _bild_temp.as_ref(),
        egress_bridge.as_ref(),
    )?;
    run_provider_resume_laden(&mut plan, args.resume.as_deref())?;
    if let Some(projektion) = &projektion {
        projektion.ablage_anlegen()?;
    }
    let werkzeugsatz = run_werkzeugsatz_bauen(
        &plan,
        &args,
        vor.backend,
        &vor.prompt,
        vor.hat_private_notizen,
        vor.freigabe.is_some(),
        &vor.trampolin,
        &vor.daten_pfad,
        &vor.run_id,
    )?;
    let freigabe_modus = run_freigabe_modus(&args);
    run_ausfuehren_und_beenden(
        vor,
        args,
        routing_event,
        gateway_plan,
        projektion,
        vorhandene_ak_id,
        modell_prompt,
        geladene_bilder,
        egress_proxy,
        plan,
        werkzeugsatz,
        freigabe_modus,
        abbruch,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_ausfuehren_und_beenden(
    vor: RunVorbereitet,
    args: RunArgs,
    routing_event: Option<kalnor_protocol::ereignis::RoutingEntscheidung>,
    gateway_plan: Option<GatewayPlan>,
    mut projektion: Option<Projektion>,
    vorhandene_ak_id: Option<String>,
    modell_prompt: String,
    geladene_bilder: Vec<GeladenesBild>,
    egress_proxy: Option<kalnor_sandbox::EgressProxy>,
    plan: LaufPlan,
    werkzeugsatz: Option<Arc<crate::werkzeugsatz::Werkzeugsatz>>,
    freigabe_modus: kalnor_provider::FreigabeModus,
    abbruch: &Abbruch,
) -> Result<RunVersuchErgebnis, Fehler> {
    let daten = daten_oeffnen()?;
    let broker = run_broker_starten(
        &gateway_plan,
        &vor.prompt,
        vor.backend,
        &vor.run_id,
        &daten.wurzel,
        &vor.trampolin,
        args.freigabe_extern,
        abbruch,
        vor.hat_private_notizen,
    )?;
    let freigaben = broker.as_ref().map(|(_, e)| e.clone());
    let owner = konfig::lease_owner()?;
    run_start_ereignisse_schreiben(
        &daten,
        &vor.run_id,
        &owner,
        vor.backend,
        routing_event,
        &vor.prompt,
        vor.freigabe.as_ref(),
        vor.folgt_auf.as_ref(),
        &args,
        &geladene_bilder,
    )?;
    run_test_start_gate(abbruch);
    schreibe_stderr(&format!("run: {}", vor.run_id));
    #[cfg(target_os = "linux")]
    let egress_proxy_url: Option<String> = None;
    #[cfg(not(target_os = "linux"))]
    let egress_proxy_url = egress_proxy.as_ref().map(|p| p.url());
    let timeout = Duration::from_secs(args.timeout.unwrap_or(STANDARD_TIMEOUT));
    let autostart_gescheitert = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lauf_ctx = RunLaufKontext {
        daten: &daten,
        run_id: &vor.run_id,
        owner: &owner,
        trampolin: &vor.trampolin,
        modell_prompt,
        timeout,
        freigaben,
        freigabe: vor.freigabe.as_ref(),
        vorhandene_ak_id,
        egress_proxy_url,
        geladene_bilder,
        jobbudget: vor.jobbudget.as_ref(),
        args: &args,
        werkzeugsatz: werkzeugsatz.as_ref(),
        freigabe_modus,
        autostart_gescheitert: &autostart_gescheitert,
        abbruch,
    };
    let ergebnis = run_plan_ausfuehren(plan, lauf_ctx)?;
    run_ressourcen_schliessen(&daten, &vor.run_id, &mut projektion, broker, egress_proxy);
    run_ergebnis_ausgeben(
        &daten,
        vor.run_id,
        ergebnis,
        vor.jobbudget,
        &autostart_gescheitert,
    )
}

fn run_nutzung_beginnen(
    vor: &RunVorbereitet,
) -> Result<Option<crate::kette::reservierung::Nutzungssperre>, Fehler> {
    if !vor.stufe.schreibt() {
        return Ok(None);
    }
    Ok(Some(
        crate::kette::reservierung::nutzung_beginnen(
            &vor.daten_pfad,
            &vor.cwd_kanonisch,
            vor.freigabe.as_ref().map(|f| f.chain_run_id()),
        )
        .map_err(|fehler| Fehler::Bedienung(format!("run: {fehler}")))?,
    ))
}

fn run_folge_sperre_beginnen(
    args: &RunArgs,
    vor: &RunVorbereitet,
) -> Result<Option<std::fs::File>, Fehler> {
    if !args.unterhaltung_fortsetzen {
        return Ok(None);
    }
    let vorgaenger = vor.folgt_auf.as_ref().ok_or_else(|| {
        Fehler::Bedienung("run: missing predecessor run for continuation.".to_owned())
    })?;
    let daten = daten_oeffnen_unter(&vor.daten_pfad)?;
    Ok(Some(crate::unterhaltung::folge_beginnen(
        &daten.wurzel,
        &daten.ledger,
        vorgaenger,
    )?))
}

fn run_egress_proxy_starten(
    args: &RunArgs,
    backend: Backend,
    run_id: &RunId,
) -> Result<Option<kalnor_sandbox::EgressProxy>, Fehler> {
    if !args.egress_proxy {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Some(crate::egress::starte_runner_egress_unix(
            backend,
            &args.egress_erlaubt,
            run_id,
        )?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = run_id;
        Ok(Some(crate::egress::starte_runner_egress(
            backend,
            &args.egress_erlaubt,
        )?))
    }
}

fn run_egress_bridge_bauen(
    egress_proxy: Option<&kalnor_sandbox::EgressProxy>,
    trampolin: &Path,
) -> Option<crate::huelle::EgressBridgeSpec> {
    #[cfg(target_os = "linux")]
    {
        egress_proxy.and_then(|p| {
            p.socket_pfad().map(|sock| crate::huelle::EgressBridgeSpec {
                host_socket: sock.to_path_buf(),
                bridge_exe: std::fs::canonicalize(trampolin)
                    .unwrap_or_else(|_| trampolin.to_path_buf()),
            })
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (egress_proxy, trampolin);
        None
    }
}

fn run_freigabe_modus(args: &RunArgs) -> kalnor_provider::FreigabeModus {
    if args.freigabe_extern {
        kalnor_provider::FreigabeModus::Extern
    } else if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        kalnor_provider::FreigabeModus::Terminal
    } else {
        kalnor_provider::FreigabeModus::Ablehnen
    }
}

struct RunLaufKontext<'a> {
    daten: &'a Daten,
    run_id: &'a RunId,
    owner: &'a str,
    trampolin: &'a Path,
    modell_prompt: String,
    timeout: Duration,
    freigaben: Option<kalnor_runner::FreigabeEmpfaenger>,
    freigabe: Option<&'a crate::kette::freigabe::EingeloesteFreigabe>,
    vorhandene_ak_id: Option<String>,
    egress_proxy_url: Option<String>,
    geladene_bilder: Vec<GeladenesBild>,
    jobbudget: Option<&'a crate::zeitplan::JobBudget>,
    args: &'a RunArgs,
    werkzeugsatz: Option<&'a Arc<crate::werkzeugsatz::Werkzeugsatz>>,
    freigabe_modus: kalnor_provider::FreigabeModus,
    autostart_gescheitert: &'a Arc<std::sync::atomic::AtomicBool>,
    abbruch: &'a Abbruch,
}

struct RunVorbereitet {
    backend: Backend,
    stufe: Stufe,
    jobbudget: Option<crate::zeitplan::JobBudget>,
    cwd_kanonisch: PathBuf,
    freigabe: Option<crate::kette::freigabe::EingeloesteFreigabe>,
    prompt: String,
    hat_private_notizen: bool,
    folgt_auf: Option<RunId>,
    trampolin: PathBuf,
    run_id: RunId,
    daten_pfad: PathBuf,
}

fn run_vorbereiten(
    args: &mut RunArgs,
    prompt_override: Option<String>,
) -> Result<RunVorbereitet, Fehler> {
    let backend = Backend::fuer_aufruf(args.backend.as_deref())?;
    let stufe = stufe_parsen(backend, args.zugriff.as_deref())?;
    pruefe_backend_optionen(backend, args, stufe)?;
    let jobbudget = crate::zeitplan::JobBudget::vorpruefen(
        backend,
        args.modell
            .as_deref()
            .or((backend == Backend::Claude).then_some(STANDARD_MODELL)),
    )?;
    if args.recherche_browser {
        args.mcp = vec![crate::recherche::SERVER.to_owned()];
    }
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
    let (cwd_kanonisch, aufgeloeste_klasse) = run_klasse_aufloesen(args, backend)?;
    let freigabe = match args.step_grant_fd {
        Some(fd) => Some(freigabe_fuer_run(args, backend, stufe, fd, &cwd_kanonisch)?),
        None => None,
    };
    let (prompt, hat_private_notizen, folgt_auf) =
        run_prompt_und_kontext(args, backend, prompt_override, aufgeloeste_klasse)?;
    let trampolin = std::env::current_exe()?;
    let run_id = match &freigabe {
        Some(freigabe) => freigabe
            .run_id()
            .map_err(|fehler| Fehler::Bedienung(format!("run: {fehler}")))?,
        None => RunId::neu()?,
    };
    let daten_pfad = konfig::daten_verzeichnis()?;
    Ok(RunVorbereitet {
        backend,
        stufe,
        jobbudget,
        cwd_kanonisch,
        freigabe,
        prompt,
        hat_private_notizen,
        folgt_auf,
        trampolin,
        run_id,
        daten_pfad,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_broker_starten(
    gateway_plan: &Option<GatewayPlan>,
    prompt: &str,
    backend: Backend,
    run_id: &RunId,
    daten_wurzel: &Path,
    trampolin: &Path,
    freigabe_extern: bool,
    abbruch: &Abbruch,
    privat_vorbelastet: bool,
) -> Result<Option<(crate::broker::Broker, kalnor_runner::FreigabeEmpfaenger)>, Fehler> {
    let Some(g) = gateway_plan else {
        return Ok(None);
    };
    crate::broker::Broker::starten(crate::broker::BrokerEinstellung {
        prompt,
        auswahl: &g.auswahl,
        klasse: backend.klasse(),
        run_id: run_id.clone(),
        daten: daten_wurzel.to_path_buf(),
        ordner: g.ordner.clone(),
        programm: trampolin.to_path_buf(),
        freigabe_extern,
        abbruch: abbruch.clone(),
        desktop: g.desktop.clone(),
        ziel: g.target.clone(),
        privat_vorbelastet,
    })
}

fn run_test_start_gate(abbruch: &Abbruch) {
    if cfg!(debug_assertions) {
        let tor = std::env::var_os("KALNOR_WEB_TEST_START_GATE");
        let halten = std::env::var_os("KALNOR_WEB_TEST_START_HOLD").is_some();
        while (halten || tor.as_deref().is_some_and(|tor| !Path::new(tor).exists()))
            && !abbruch.ist_gesetzt()
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn run_ressourcen_schliessen(
    daten: &Daten,
    run_id: &RunId,
    projektion: &mut Option<Projektion>,
    broker: Option<(crate::broker::Broker, kalnor_runner::FreigabeEmpfaenger)>,
    egress_proxy: Option<kalnor_sandbox::EgressProxy>,
) {
    if let Some(projektion) = projektion.as_mut() {
        let session = session_des_laufs(daten, run_id);
        if let Some(hinweis) = projektion.abschliessen(session.as_deref()) {
            schreibe_stderr(&hinweis);
        }
    }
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
    kalnor_provider::freigabe::aufraeumen(&daten.wurzel, run_id);
}

fn run_klasse_aufloesen(
    args: &RunArgs,
    backend: Backend,
) -> Result<(PathBuf, Option<Vertraulichkeitsklasse>), Fehler> {
    let provider_klasse = if backend.eintrag().is_some() {
        Some(provider_klasse(backend, args.klasse.as_deref())?)
    } else {
        None
    };
    if !args.cwd.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "run: --cwd is not a directory: {}",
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
                "run: working directory {} requires at least class {} ({}); \
                 --backend {} (class external) is not allowed here",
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
                "run: working directory {} requires at least class {} ({}); \
                 --class {wert} cannot downgrade it",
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
    Ok((cwd_kanonisch, aufgeloeste_klasse))
}

fn run_prompt_und_kontext(
    args: &mut RunArgs,
    backend: Backend,
    prompt_override: Option<String>,
    klasse: Option<Vertraulichkeitsklasse>,
) -> Result<(String, bool, Option<RunId>), Fehler> {
    let prompt = match prompt_override {
        Some(text) => text,
        None if args.prompt_stdin => prompt_von_stdin()?,
        None => args.prompt.join(" "),
    };
    if prompt.trim().is_empty() && args.bild_dateien.is_empty() && args.bild_anhaenge.is_empty() {
        return Err(Fehler::Bedienung(
            "run: missing prompt or image attachment".to_owned(),
        ));
    }
    if prompt.starts_with('-') {
        return Err(Fehler::Bedienung(
            "run: prompt must not start with '-'".to_owned(),
        ));
    }
    let (_, angehaengte_notizen, _) = crate::web::wissen::notiz_anhaenge::trennen_notizen(&prompt);
    let hat_private_notizen = angehaengte_notizen
        .iter()
        .any(|n| n.visibility != "oeffentlich" && !n.id.starts_with("public/"));
    if hat_private_notizen && backend.klasse() == Vertraulichkeitsklasse::ApiExtern {
        return Err(Fehler::Vertraulichkeit(format!(
            "run: --backend {} (class external) must not receive private or internal knowledge notes",
            backend.name()
        )));
    }
    let folgt_auf = match &args.folgt_auf {
        Some(wert) => Some(
            RunId::parse(wert)
                .map_err(|_| Fehler::Bedienung(format!("run: invalid --follows run ID: {wert}")))?,
        ),
        None => None,
    };
    if matches!(args.stream.as_deref(), Some("on" | "always")) && !backend.ist_provider() {
        return Err(Fehler::Bedienung(format!(
            "run: --stream=on is only available for deepseek, kimi, local, and registry providers, not {}",
            backend.name()
        )));
    }
    if args.reasoning.as_deref() == Some("off") {
        args.reasoning = None;
    } else if args.reasoning.is_none() && backend == Backend::Lokal {
        args.reasoning = geerbte_reasoning(folgt_auf.as_ref(), args.modell.as_deref());
    }
    let deklaration = Auftragsdeklaration {
        klasse,
        daten_privat: true,
        inhalt_vertrauenswuerdig: true,
        exfiltrationsweg: false,
    };
    let entscheidung = backend_zulaessig(backend.klasse(), &deklaration)
        .map_err(|fehler| Fehler::Vertraulichkeit(fehler.to_string()))?;
    if entscheidung == Entscheidung::Nachfragen {
        schreibe_stderr("Confidentiality: no class set; ask (use subscription)");
    }
    Ok((prompt, hat_private_notizen, folgt_auf))
}

fn run_bilder_laden(
    daten_pfad: &Path,
    cwd_kanonisch: &Path,
    args: &RunArgs,
    backend: Backend,
    run_id: &RunId,
) -> Result<(Vec<GeladenesBild>, Option<codex::BildTempOrdner>), Fehler> {
    let geladene_bilder = if args.bild_dateien.is_empty() {
        lade_bild_anhaenge(daten_pfad, &args.bild_anhaenge)?
    } else {
        bild_anzahl_pruefen(args.bild_dateien.len())?;
        args.bild_dateien
            .iter()
            .map(|pfad| lade_bild_datei(&cwd_kanonisch.join(pfad)))
            .collect::<Result<Vec<_>, _>>()?
    };
    let bild_temp =
        if matches!(backend, Backend::Codex | Backend::Agy) && !geladene_bilder.is_empty() {
            let eintraege: Vec<(&str, &[u8])> = geladene_bilder
                .iter()
                .map(|b| (b.ext, b.daten.as_slice()))
                .collect();
            Some(codex::BildTempOrdner::anlegen(run_id, &eintraege)?)
        } else {
            None
        };
    Ok((geladene_bilder, bild_temp))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn run_projektion_bauen(
    daten_pfad: &Path,
    cwd_kanonisch: &Path,
    backend: Backend,
    stufe: Stufe,
    args: &RunArgs,
    run_id: &RunId,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    folgt_auf: Option<&RunId>,
) -> Result<(Option<Projektion>, Option<String>, Option<PathBuf>), Fehler> {
    let vorgaenger = if let Some(vorg) = folgt_auf
        && let Ok(ro) = daten_nur_lesen_unter(daten_pfad)
    {
        if ro
            .ledger
            .ereignisse(vorg)?
            .iter()
            .any(|e| matches!(&e.payload, Payload::RunStarted(g) if g.workcopy_id.is_some()))
        {
            return Err(Fehler::Bedienung(
                "run: --follows must not take over a chain workcopy without step approval"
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
        worktree_fuer_run_in_ledger(daten_pfad, ledger, vorg).map(|wt| wt.id().to_owned())
    } else {
        None
    };
    let vorhandene_ak_id = if freigabe.is_none()
        && vorhandener_wt_id.is_none()
        && let Some((vorg, ledger)) = &vorgaenger
        && !args.resume.as_deref().is_some_and(|s| {
            kalnor_workcopy::session_id_gueltig(s)
                && Arbeitskopie::oeffnen(daten_pfad, s, cwd_kanonisch).is_ok()
        }) {
        arbeitskopie_fuer_run_in_ledger(daten_pfad, ledger, vorg, Some(cwd_kanonisch))
            .map(|(id, _)| id)
    } else {
        None
    };
    let mut projektion = if backend.ist_provider() {
        None
    } else {
        Some(Projektion::vorbereiten_mit_modus(
            daten_pfad,
            stufe,
            args.resume.as_deref(),
            cwd_kanonisch,
            run_id,
            freigabe,
            args.worktree,
            args.worktree_branch.as_deref(),
            vorhandener_wt_id.as_deref(),
            vorhandene_ak_id.as_deref(),
        )?)
    };
    let codex_ablage = match (&mut projektion, backend) {
        (Some(projektion), Backend::Codex) => {
            Some(projektion.codex_ablage(daten_pfad, args.resume.as_deref(), run_id)?)
        }
        _ => None,
    };
    Ok((projektion, vorhandene_ak_id, codex_ablage))
}

fn run_modell_prompt(
    prompt: &str,
    geladene_bilder: &[GeladenesBild],
    backend: Backend,
    bild_temp: Option<&codex::BildTempOrdner>,
) -> String {
    let bundle_regeln = (!backend.ist_provider())
        .then(lade_aktive_bundle_regeln)
        .flatten();
    run_modell_prompt_mit_regeln(
        prompt,
        geladene_bilder,
        backend,
        bild_temp,
        bundle_regeln.as_deref(),
    )
}

fn run_modell_prompt_mit_regeln(
    prompt: &str,
    geladene_bilder: &[GeladenesBild],
    backend: Backend,
    bild_temp: Option<&codex::BildTempOrdner>,
    bundle_regeln: Option<&str>,
) -> String {
    let mut modell_prompt = crate::web::wissen::notiz_anhaenge::prompt_fuer_modell(prompt);
    if modell_prompt.trim().is_empty() && !geladene_bilder.is_empty() {
        modell_prompt = "Describe the attached images.".to_owned();
    }
    if backend == Backend::Agy
        && let Some(bild_temp) = bild_temp
    {
        modell_prompt
            .push_str("\n\n--- KALNOR IMAGE ATTACHMENTS (read-only, readable via read_file) ---\n");
        for pfad in bild_temp.pfade() {
            modell_prompt.push_str(&format!("- {}\n", pfad.display()));
        }
        modell_prompt.push_str("--- ENDE KALNOR-BILDANHAENGE ---");
    }
    if !backend.ist_provider()
        && let Some(regeln) = bundle_regeln
        && !regeln.is_empty()
        && !modell_prompt.contains("[Active Bundle Rules]\n")
    {
        if !modell_prompt.is_empty() {
            modell_prompt.push_str("\n\n");
        }
        modell_prompt.push_str(regeln);
    }
    modell_prompt
}

fn run_provider_resume_laden(plan: &mut LaufPlan, resume: Option<&str>) -> Result<(), Fehler> {
    if let LaufPlan::Provider {
        profil,
        sitzung,
        verlauf,
        ..
    } = plan
        && let Some(session) = resume
    {
        if !session_id_gueltig(session) {
            return Err(Fehler::Bedienung(format!(
                "run: invalid session ID: {session}"
            )));
        }
        let verzeichnis = sitzungs_verzeichnis(&konfig::daten_verzeichnis()?);
        let gespeichert = sitzung_laden(&verzeichnis, session)
            .map_err(|fehler| Fehler::Bedienung(format!("run: Session {session}: {fehler}")))?;
        if Backend::name_normalisiert(&gespeichert.anbieter) != profil.name {
            return Err(Fehler::Bedienung(format!(
                "run: session {session} belongs to {}, not {}",
                gespeichert.anbieter, profil.name
            )));
        }
        if gespeichert.modell != profil.modell {
            return Err(Fehler::Bedienung(format!(
                "run: session {session} belongs to model {}, not {}",
                gespeichert.modell, profil.modell
            )));
        }
        *sitzung = Some(session.to_owned());
        *verlauf = gespeichert.nachrichten;
    }
    Ok(())
}

/// Reads active connector bundle rule files (`<konfig_dir>/rules/*.md`) safely
/// (regular non-symlink files, capped at 16 files / 32 KiB total).
fn lade_aktive_bundle_regeln() -> Option<String> {
    let konfig_dir = crate::konfig::konfig_verzeichnis()?;
    lade_aktive_bundle_regeln_aus(&konfig_dir)
}

fn lade_aktive_bundle_regeln_aus(konfig_dir: &Path) -> Option<String> {
    const MAX_FILES: usize = 16;
    const MAX_TOTAL_BYTES: usize = 32 * 1024;
    let rules_dir = konfig_dir.join("rules");
    let entries = std::fs::read_dir(&rules_dir).ok()?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    let mut out = String::new();
    let mut bytes = 0_usize;
    for path in paths.into_iter().take(MAX_FILES) {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() || bytes.saturating_add(trimmed.len()) > MAX_TOTAL_BYTES {
            continue;
        }
        if out.is_empty() {
            out.push_str("[Active Bundle Rules]\n");
        } else {
            out.push_str("\n\n");
        }
        out.push_str(trimmed);
        bytes = bytes.saturating_add(trimmed.len());
    }
    (!out.is_empty()).then_some(out)
}

#[allow(clippy::too_many_arguments)]
fn run_werkzeugsatz_bauen(
    plan: &LaufPlan,
    args: &RunArgs,
    backend: Backend,
    prompt: &str,
    hat_private_notizen: bool,
    hat_freigabe: bool,
    trampolin: &Path,
    daten_pfad: &Path,
    run_id: &RunId,
) -> Result<Option<Arc<crate::werkzeugsatz::Werkzeugsatz>>, Fehler> {
    let LaufPlan::Provider { zugriff, .. } = plan else {
        return Ok(None);
    };
    if *zugriff == Zugriff::Kein {
        return Ok(None);
    }
    let wissen_quellen = if args.wissen {
        Some(crate::wissen::quellen_laden().map_err(Fehler::Bedienung)?)
    } else if args.kein_wissen || hat_freigabe {
        None
    } else {
        crate::wissen::quellen_laden_optional()
    };
    Ok(crate::werkzeugsatz::Werkzeugsatz::vorbereiten(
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
        trampolin.to_path_buf(),
    )?
    .map(|satz| {
        let satz = satz
            .mit_backend(backend.name())
            .mit_browser_ankern(prompt)
            .mit_elicitation(daten_pfad.to_path_buf(), run_id.clone());
        if hat_private_notizen {
            satz.markiere_privat_gelesen();
        }
        Arc::new(satz)
    }))
}

#[allow(clippy::too_many_arguments)]
fn run_start_ereignisse_schreiben(
    daten: &Daten,
    run_id: &RunId,
    owner: &str,
    backend: Backend,
    routing_event: Option<kalnor_protocol::ereignis::RoutingEntscheidung>,
    prompt: &str,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    folgt_auf: Option<&RunId>,
    args: &RunArgs,
    geladene_bilder: &[GeladenesBild],
) -> Result<(), Fehler> {
    let entscheidung_payload = match routing_event {
        Some(ereignis) => ereignis,
        None => {
            let policy_version = routing::routing_policy_version(&konfig::routing_start());
            routing::routing_entscheidung(policy_version, backend)
        }
    };
    daten.ledger.anhaengen(
        run_id,
        &NeuesEreignis {
            schema_version: 0,
            ts: konfig::jetzt_ts(),
            actor_id: owner.to_owned(),
            payload: Payload::RoutingDecision(entscheidung_payload),
        },
    )?;
    daten.ledger.anhaengen(
        run_id,
        &NeuesEreignis {
            schema_version: 0,
            ts: konfig::jetzt_ts(),
            actor_id: owner.to_owned(),
            payload: Payload::TaskSubmitted(AuftragEingereicht {
                prompt: prompt.to_owned(),
                parent_run_id: match freigabe {
                    Some(freigabe) => Some(freigabe.chain_run_id().to_owned()),
                    None => folgt_auf.map(|lauf| lauf.as_str().to_owned()),
                },
                access: Some(zugriff_art(backend, args)),
            }),
        },
    )?;
    for (idx, bild) in geladene_bilder.iter().enumerate() {
        crate::bilder::ablegen_eingabe(&daten.wurzel, run_id.as_str(), idx + 1, &bild.daten)
            .map_err(Fehler::Bedienung)?;
    }
    Ok(())
}

fn run_plan_ausfuehren(
    plan: LaufPlan,
    ctx: RunLaufKontext<'_>,
) -> Result<Result<(), String>, Fehler> {
    match plan {
        LaufPlan::Claude {
            profil,
            programm,
            cwd,
            huelle,
        } => run_claude_ausfuehren(
            ctx.daten,
            ctx.run_id,
            ctx.owner,
            ctx.trampolin,
            ctx.modell_prompt,
            ctx.timeout,
            ctx.freigaben,
            ctx.freigabe,
            ctx.egress_proxy_url,
            ctx.geladene_bilder,
            ctx.jobbudget,
            ctx.args,
            ctx.abbruch,
            profil,
            programm,
            cwd,
            huelle,
        ),
        LaufPlan::Codex {
            profil,
            programm,
            cwd,
            huelle,
        } => run_codex_ausfuehren(
            ctx.daten,
            ctx.run_id,
            ctx.owner,
            ctx.trampolin,
            ctx.modell_prompt,
            ctx.timeout,
            ctx.freigaben,
            ctx.freigabe,
            ctx.egress_proxy_url,
            ctx.jobbudget,
            ctx.abbruch,
            profil,
            programm,
            cwd,
            huelle,
        ),
        LaufPlan::Agy {
            profil,
            programm,
            cwd,
            huelle,
            laufzeit,
        } => run_agy_ausfuehren(
            ctx.daten,
            ctx.run_id,
            ctx.owner,
            ctx.trampolin,
            ctx.modell_prompt,
            ctx.timeout,
            ctx.freigaben,
            ctx.freigabe,
            ctx.egress_proxy_url,
            ctx.jobbudget,
            ctx.abbruch,
            profil,
            programm,
            cwd,
            huelle,
            laufzeit,
        ),
        provider @ LaufPlan::Provider { .. } => run_provider_arm(provider, ctx),
    }
}

fn run_provider_arm(plan: LaufPlan, ctx: RunLaufKontext<'_>) -> Result<Result<(), String>, Fehler> {
    let LaufPlan::Provider {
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
        lese_ordner,
    } = plan
    else {
        return Err(Fehler::Bedienung(
            "internal error: expected provider plan".to_owned(),
        ));
    };
    run_provider_plan_ausfuehren(
        ctx.daten,
        ctx.run_id,
        ctx.owner,
        ctx.modell_prompt,
        ctx.timeout,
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
        lese_ordner,
        ctx.geladene_bilder,
        ctx.freigabe,
        ctx.vorhandene_ak_id,
        ctx.jobbudget,
        ctx.args,
        ctx.werkzeugsatz,
        ctx.freigabe_modus,
        ctx.autostart_gescheitert,
        ctx.abbruch,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_claude_ausfuehren(
    daten: &Daten,
    run_id: &RunId,
    owner: &str,
    trampolin: &Path,
    modell_prompt: String,
    timeout: Duration,
    freigaben: Option<kalnor_runner::FreigabeEmpfaenger>,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    egress_proxy_url: Option<String>,
    geladene_bilder: Vec<GeladenesBild>,
    jobbudget: Option<&crate::zeitplan::JobBudget>,
    args: &RunArgs,
    abbruch: &Abbruch,
    profil: ClaudeProfil,
    programm: PathBuf,
    cwd: PathBuf,
    huelle: Huelle,
) -> Result<Result<(), String>, Fehler> {
    let mut spez = ClaudeLaufSpez::neu(
        run_id.clone(),
        programm,
        trampolin.to_path_buf(),
        modell_prompt,
        profil,
    );
    spez.owner = owner.to_owned();
    spez.lease_ms = LEASE_MS;
    spez.actor_id = owner.to_owned();
    spez.arbeitsverzeichnis = cwd;
    spez.huelle = Some(huelle);
    spez.timeout = Some(timeout);
    spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
    spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
    spez.freigaben = freigaben;
    spez.workcopy_id = freigabe.map(|f| f.workcopy_id().to_owned());
    spez.egress_proxy_url = egress_proxy_url;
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
    Ok(crate::zeitplan::cli_mit_budget(
        jobbudget,
        &daten.ledger,
        run_id,
        abbruch,
        || claude_lauf(&daten.ledger, &spez, abbruch),
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_codex_ausfuehren(
    daten: &Daten,
    run_id: &RunId,
    owner: &str,
    trampolin: &Path,
    modell_prompt: String,
    timeout: Duration,
    freigaben: Option<kalnor_runner::FreigabeEmpfaenger>,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    egress_proxy_url: Option<String>,
    jobbudget: Option<&crate::zeitplan::JobBudget>,
    abbruch: &Abbruch,
    profil: CodexProfil,
    programm: PathBuf,
    cwd: PathBuf,
    huelle: Huelle,
) -> Result<Result<(), String>, Fehler> {
    let usage_basis = profil.resume_id().and_then(|session| {
        let stand = codex::usage_stand(daten.ledger.as_ref(), session);
        if stand.is_none() {
            schreibe_stderr(&format!(
                "Note: no known usage baseline for session {session}; \
                 usage metrics for this run are unknown"
            ));
        }
        stand
    });
    let mut spez = CodexLaufSpez::neu(
        run_id.clone(),
        programm,
        trampolin.to_path_buf(),
        modell_prompt,
        profil,
    );
    spez.bild_pfade = spez.profil.bild_pfade.clone();
    spez.owner = owner.to_owned();
    spez.lease_ms = LEASE_MS;
    spez.actor_id = owner.to_owned();
    spez.arbeitsverzeichnis = cwd;
    spez.huelle = Some(huelle);
    spez.usage_basis = usage_basis;
    spez.timeout = Some(timeout);
    spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
    spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
    spez.freigaben = freigaben;
    spez.workcopy_id = freigabe.map(|f| f.workcopy_id().to_owned());
    spez.egress_proxy_url = egress_proxy_url;
    Ok(crate::zeitplan::cli_mit_budget(
        jobbudget,
        &daten.ledger,
        run_id,
        abbruch,
        || codex_lauf(&daten.ledger, &spez, abbruch),
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_agy_ausfuehren(
    daten: &Daten,
    run_id: &RunId,
    owner: &str,
    trampolin: &Path,
    modell_prompt: String,
    timeout: Duration,
    freigaben: Option<kalnor_runner::FreigabeEmpfaenger>,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    egress_proxy_url: Option<String>,
    jobbudget: Option<&crate::zeitplan::JobBudget>,
    abbruch: &Abbruch,
    profil: AgyProfil,
    programm: PathBuf,
    cwd: PathBuf,
    huelle: Huelle,
    laufzeit: agy::AgyLaufLaufzeit,
) -> Result<Result<(), String>, Fehler> {
    let mut spez = AgyLaufSpez::neu(
        run_id.clone(),
        programm,
        trampolin.to_path_buf(),
        modell_prompt.clone(),
        profil.clone(),
    );
    spez.owner = owner.to_owned();
    spez.lease_ms = LEASE_MS;
    spez.actor_id = owner.to_owned();
    spez.arbeitsverzeichnis = cwd;
    spez.huelle = Some(huelle);
    spez.dbus_adresse = Some(laufzeit.dbus_adresse().to_owned());
    spez.timeout = Some(timeout);
    spez.pid_datei = Some(daten.pid_dir.join(run_id.as_str()));
    spez.rohstrom_verzeichnis = Some(daten.roh_dir.clone());
    spez.freigaben = freigaben;
    spez.workcopy_id = freigabe.map(|f| f.workcopy_id().to_owned());
    spez.egress_proxy_url = egress_proxy_url;
    if profil.stream_input {
        spez.stdin_daten = Some(kalnor_runner::agy_stream_eingabe_zeile(&modell_prompt)?);
    }
    Ok(crate::zeitplan::cli_mit_budget(
        jobbudget,
        &daten.ledger,
        run_id,
        abbruch,
        || agy_lauf(&daten.ledger, &spez, abbruch),
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_plan_vorbereiten(
    backend: Backend,
    args: &RunArgs,
    run_id: &RunId,
    modell_prompt: &str,
    gateway: Option<&kalnor_runner::GatewayEintrag>,
    stufe: Stufe,
    projektion: &mut Option<Projektion>,
    codex_ablage: Option<&Path>,
    geladene_bilder: &[GeladenesBild],
    bild_temp: Option<&codex::BildTempOrdner>,
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
) -> Result<LaufPlan, Fehler> {
    match lauf_plan(
        backend,
        args,
        run_id,
        modell_prompt,
        gateway,
        stufe,
        projektion.as_ref(),
        codex_ablage,
        !geladene_bilder.is_empty(),
        bild_temp.map(codex::BildTempOrdner::ordner),
        bild_temp.map_or(&[][..], codex::BildTempOrdner::pfade),
        egress_bridge,
    ) {
        Ok(plan) => Ok(plan),
        Err(fehler) => {
            if let Some(projektion) = projektion.as_mut() {
                projektion.abbrechen();
            }
            Err(fehler)
        }
    }
}

fn lese_ordner_masken_anwenden(
    ausblenden: &mut Vec<PathBuf>,
    lese_ordner: &[crate::huelle::LeseOrdner],
    cwd: &Path,
) -> Result<(), Fehler> {
    for ordner in lese_ordner {
        if !ordner.rekursiv {
            for maske in crate::huelle::unterordner_masken(&ordner.pfad, cwd)? {
                if !ausblenden.contains(&maske) {
                    ausblenden.push(maske);
                }
            }
        }
    }
    Ok(())
}

fn codex_lese_ordner_anwenden(
    lese_pfade: &mut Vec<PathBuf>,
    gesperrte_pfade: &mut Vec<PathBuf>,
    lese_ordner: &[crate::huelle::LeseOrdner],
    cwd: &Path,
) -> Result<(), Fehler> {
    for ordner in lese_ordner {
        if !lese_pfade.contains(&ordner.pfad) {
            lese_pfade.push(ordner.pfad.clone());
        }
    }
    lese_ordner_masken_anwenden(gesperrte_pfade, lese_ordner, cwd)
}

fn provider_standards_guide(modell_prompt: &str, cwd_kanonisch: &Path) -> Option<String> {
    let hat_standards_im_prompt = modell_prompt.contains("<<<BEGIN STANDARDS ");
    let hat_bundle_regeln_im_prompt = modell_prompt.contains("[Active Bundle Rules]\n");
    let bundle_rules = (!hat_bundle_regeln_im_prompt)
        .then(lade_aktive_bundle_regeln)
        .flatten();
    if hat_standards_im_prompt {
        return bundle_rules;
    }
    let s = match crate::standards::laden_fuer_projekt(cwd_kanonisch) {
        Ok(g) => g.standards,
        Err(fehler) => {
            eprintln!(
                "Note: failed to load standards ({}); default rules active.",
                crate::terminal::terminal_sicher_zeile(&fehler)
            );
            crate::standards::Standards::default()
        }
    };
    let mut text = crate::standards::als_guide_text_fuer_projekt(&s, cwd_kanonisch);
    if let Some(bundle_rules) = bundle_rules {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&bundle_rules);
    }
    (!text.is_empty()).then_some(text)
}

#[allow(clippy::too_many_arguments)]
fn run_provider_plan_ausfuehren(
    daten: &Daten,
    run_id: &RunId,
    owner: &str,
    modell_prompt: String,
    timeout: Duration,
    profil: AnbieterProfil,
    programm: PathBuf,
    cwd: PathBuf,
    schluessel: String,
    max_runden: usize,
    kontext_fenster_tokens: usize,
    zugriff: Zugriff,
    sitzung: Option<String>,
    verlauf: Vec<serde_json::Value>,
    autostart: Option<lokal::Server>,
    geheimnisdateien: bool,
    lese_ordner: Vec<crate::huelle::LeseOrdner>,
    geladene_bilder: Vec<GeladenesBild>,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    vorhandene_ak_id: Option<String>,
    jobbudget: Option<&crate::zeitplan::JobBudget>,
    args: &RunArgs,
    werkzeugsatz: Option<&Arc<crate::werkzeugsatz::Werkzeugsatz>>,
    freigabe_modus: kalnor_provider::FreigabeModus,
    autostart_gescheitert: &Arc<std::sync::atomic::AtomicBool>,
    abbruch: &Abbruch,
) -> Result<Result<(), String>, Fehler> {
    let cwd_kanonisch = cwd.clone();
    let hat_ui_im_prompt = modell_prompt.contains("<<<BEGIN UI_PROFILE ");
    let standards_guide = provider_standards_guide(&modell_prompt, &cwd_kanonisch);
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
    spez.owner = owner.to_owned();
    spez.lease_ms = LEASE_MS;
    spez.actor_id = owner.to_owned();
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
    spez.ausblenden = konfig::geschuetzte_pfade()?
        .into_iter()
        .map(|(_, pfad)| pfad)
        .collect();
    lese_ordner_masken_anwenden(&mut spez.ausblenden, &lese_ordner, &cwd_kanonisch)?;
    spez.lese_ordner = lese_ordner
        .into_iter()
        .map(|o| (o.pfad, o.rekursiv))
        .collect();
    spez.bilder = geladene_bilder
        .into_iter()
        .map(|b| kalnor_provider::BildEingabe {
            mime: b.mime.to_owned(),
            daten: b.daten,
        })
        .collect();
    spez.workcopy_id = freigabe.map(|f| f.workcopy_id().to_owned());
    spez.arbeitskopie_schluessel = vorhandene_ak_id;
    spez.strom = strom_entscheidung(
        args.stream.as_deref(),
        spez.profil.strom,
        std::env::var("KALNOR_STREAM").ok().as_deref(),
        freigabe.is_some(),
    );
    spez.live_wurzel = spez.strom.then(|| daten.wurzel.clone());
    provider_spez_ergaenzen(
        &mut spez,
        daten,
        run_id,
        &cwd_kanonisch,
        zugriff,
        freigabe,
        jobbudget,
        args,
        werkzeugsatz,
        freigabe_modus,
        autostart,
        autostart_gescheitert,
    )?;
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
    kalnor_provider::freigabe::aufraeumen(&daten.wurzel, run_id);
    Ok(ergebnis)
}

#[allow(clippy::too_many_arguments)]
fn provider_spez_ergaenzen(
    spez: &mut ProviderLaufSpez,
    daten: &Daten,
    run_id: &RunId,
    cwd_kanonisch: &Path,
    zugriff: Zugriff,
    freigabe: Option<&crate::kette::freigabe::EingeloesteFreigabe>,
    jobbudget: Option<&crate::zeitplan::JobBudget>,
    args: &RunArgs,
    werkzeugsatz: Option<&Arc<crate::werkzeugsatz::Werkzeugsatz>>,
    freigabe_modus: kalnor_provider::FreigabeModus,
    autostart: Option<lokal::Server>,
    autostart_gescheitert: &Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), Fehler> {
    if let Some(rest) = freigabe.and_then(|f| f.inhalt().budget_rest_micro_usd) {
        spez.kosten_gate = Some(crate::kette::schritt::kosten_gate(
            daten.ledger.clone(),
            run_id.clone(),
            konfig::preise_geladen().ok(),
            rest,
        ));
    } else if let Some(budget) = jobbudget {
        spez.kosten_gate = Some(budget.kosten_gate(daten.ledger.clone(), run_id.clone()));
    }
    if zugriff.fuehrt_aus() {
        spez.toolchain = konfig::toolchain_pfade()?;
    }
    if let Some(satz) = werkzeugsatz {
        if zugriff.fuehrt_aus() {
            for pfad in konfig::skill_pfade_pruefen(&satz.skill_ordner(), cwd_kanonisch)? {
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
        let gescheitert = Arc::clone(autostart_gescheitert);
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
            skills: match crate::werkzeugsatz::SkillAuswahl::parsen(args.skills.as_deref()) {
                crate::werkzeugsatz::SkillAuswahl::Alle => json!("all"),
                crate::werkzeugsatz::SkillAuswahl::Keine => json!("none"),
                crate::werkzeugsatz::SkillAuswahl::Liste(l) => json!(l),
            },
        });
    }
    if let Ok(wert) = std::env::var("KALNOR_TEST_APPROVAL_TIMEOUT_MS")
        && let Ok(ms) = wert.parse::<u64>()
    {
        spez.freigabe_frist = Duration::from_millis(ms);
    }
    Ok(())
}

fn run_ergebnis_ausgeben(
    daten: &Daten,
    run_id: RunId,
    ergebnis: Result<(), String>,
    jobbudget: Option<crate::zeitplan::JobBudget>,
    autostart_gescheitert: &Arc<std::sync::atomic::AtomicBool>,
) -> Result<RunVersuchErgebnis, Fehler> {
    let endzustand = match ergebnis {
        Ok(()) => match daten.ledger.zustand(&run_id) {
            Ok(zustand) => zustand.zustand,
            Err(fehler) => {
                schreibe_stderr(&format!("run: failed to read state: {fehler}"));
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
            schreibe_arbeitskopie_hinweis(daten, &run_id);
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
            schreibe_stderr(&format!("run: failed to read events: {fehler}"));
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
        schreibe_stderr(&format!("error: {}", fehlermeldung::meldung_jetzt(ursache)));
    }
    schreibe_arbeitskopie_hinweis(daten, &run_id);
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
        return Err(fehler("--step-grant-fd only supports 0 (stdin)"));
    }
    if args.resume.is_some() || args.folgt_auf.is_some() {
        return Err(fehler(
            "a step run must be fresh (neither --resume nor --follows)",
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
            "a step run executes without MCP, without --allow-command-net, without --wissen, and with --skills none",
        ));
    }
    let (Some(klasse), Some(zugriff)) = (args.klasse.as_deref(), args.zugriff.as_deref()) else {
        return Err(fehler("--class and --access are required"));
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
            "invalid access: {text} (allowed: none, read, write, exec)"
        ))
    })?;
    if let Some(grund) = zugriff::gesperrt_grund(backend, stufe) {
        return Err(Fehler::Bedienung(format!(
            "run: --access {text} is not available for {}: {grund}",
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
            "run: --allow-command-net is only valid for --backend codex with --access exec"
                .to_owned(),
        ));
    }
    if backend != Backend::Agy && args.agent.is_some() {
        return Err(Fehler::Bedienung(
            "run: --agent is only valid for --backend agy".to_owned(),
        ));
    }
    if backend != Backend::Agy && args.stream_input {
        return Err(Fehler::Bedienung(
            "run: --stream-input is only valid for --backend agy".to_owned(),
        ));
    }
    if let Some(tier) = args.service_tier.as_deref() {
        match (backend, tier) {
            (Backend::Codex, "fast" | "flex") | (Backend::Claude, "fast") => {}
            (Backend::Claude, "flex") => {
                return Err(Fehler::Bedienung(
                    "run: --service-tier flex is only valid for --backend codex (claude only supports fast)"
                        .to_owned(),
                ));
            }
            _ => {
                return Err(Fehler::Bedienung(format!(
                    "run: --service-tier {tier} is not supported by {}",
                    backend.name()
                )));
            }
        }
    }
    if backend != Backend::Claude && args.fallback_model.is_some() {
        return Err(Fehler::Bedienung(
            "run: --fallback-model is only valid for --backend claude".to_owned(),
        ));
    }
    if backend != Backend::Claude && args.max_budget_usd.is_some() {
        return Err(Fehler::Bedienung(
            "run: --max-budget-usd is only valid for --backend claude".to_owned(),
        ));
    }
    if let Some(budget) = args.max_budget_usd.as_deref() {
        kalnor_runner::claude_pruefe_budget("max-budget-usd", budget)
            .map_err(|_| Fehler::Bedienung(format!("run: invalid --max-budget-usd: {budget}")))?;
    }
    if let Some(fallback) = args.fallback_model.as_deref()
        && (fallback.is_empty() || fallback.starts_with('-'))
    {
        return Err(Fehler::Bedienung(format!(
            "run: invalid --fallback-model: {fallback}"
        )));
    }
    if backend == Backend::Agy
        && (!args.bild_anhaenge.is_empty() || !args.bild_dateien.is_empty())
        && stufe == Stufe::Kein
    {
        return Err(Fehler::Bedienung(
            "run: image attachments with agy require at least read access (--access read, write, or exec)."
                .to_owned(),
        ));
    }
    if args.egress_proxy {
        let _ = crate::egress::politik_fuer_backend(backend, &args.egress_erlaubt)?;
    }
    if args.recherche_browser {
        return pruefe_recherche_optionen(backend, args, stufe);
    }
    if let Some(app) = args.desktop_sitzung.as_deref() {
        pruefe_desktop_optionen(backend, args, app)?;
    }
    if let Some(spec) = args.target_sitzung.as_deref() {
        pruefe_target_optionen(backend, args, spec)?;
    }
    if !backend.ist_provider() && !args.mcp_schreiben.is_empty() && !args.freigabe_extern {
        return Err(Fehler::Bedienung(
            "run: --mcp-write with claude, codex, or agy requires --approval-external: approvals \
             are decided by kalnor approve, the web UI, or chat"
                .to_owned(),
        ));
    }
    if !stufe.schreibt() && !args.mcp_schreiben.is_empty() {
        return Err(Fehler::Bedienung(format!(
            "run: --mcp-write requires --access write or exec; {} is a write ceiling \
             (writing MCP tools would otherwise bypass the level)",
            stufe.name()
        )));
    }
    if stufe == Stufe::Kein && (gateway_benutzt(args) || !args.mcp.is_empty()) {
        return Err(Fehler::Bedienung(
            "run: --access none disables tools; --mcp and --skills require at least read"
                .to_owned(),
        ));
    }
    Ok(())
}

fn pruefe_recherche_optionen(backend: Backend, args: &RunArgs, stufe: Stufe) -> Result<(), Fehler> {
    if !matches!(backend, Backend::Claude | Backend::Codex) {
        return Err(Fehler::Bedienung(
            "run: --research-browser is only available with claude and codex".to_owned(),
        ));
    }
    if stufe != Stufe::Kein {
        return Err(Fehler::Bedienung(
            "run: --research-browser is only valid with --access none".to_owned(),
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
            "run: --research-browser cannot be combined with --mcp, --mcp-write, \
             --mcp-allow-risk, --wissen, skills, or image attachments"
                .to_owned(),
        ));
    }
    Ok(())
}

fn pruefe_desktop_optionen(backend: Backend, args: &RunArgs, app: &str) -> Result<(), Fehler> {
    if !matches!(backend, Backend::Claude | Backend::Codex) {
        return Err(Fehler::Bedienung(
            "run: --desktop-session is only available with claude and codex (gateway)".to_owned(),
        ));
    }
    if backend.klasse() == Vertraulichkeitsklasse::ApiExtern {
        return Err(Fehler::Vertraulichkeit(
            "run: --desktop-session is never allowed for class external".to_owned(),
        ));
    }
    crate::werkzeugsatz::DesktopSitzung::app_pruefen(app).map_err(Fehler::Bedienung)?;
    crate::werkzeugsatz::DesktopSitzung::sperre_pruefen(app).map_err(Fehler::Bedienung)?;
    if !matches!(args.desktop_minuten, Some(1..=60)) {
        return Err(Fehler::Bedienung(
            "run: --desktop-minutes must be between 1 and 60".to_owned(),
        ));
    }
    let server = crate::werkzeugsatz::DESKTOP_SERVER;
    if !args.mcp.iter().any(|m| m == server) || !args.mcp_schreiben.iter().any(|m| m == server) {
        return Err(Fehler::Bedienung(format!(
            "run: --desktop-session requires --mcp {server} and --mcp-write {server}"
        )));
    }
    Ok(())
}

fn pruefe_target_optionen(backend: Backend, args: &RunArgs, spec: &str) -> Result<(), Fehler> {
    if backend.ist_provider() {
        return Err(Fehler::Bedienung(
            "run: --target-session is only available with gateway backends (claude, codex, agy)"
                .to_owned(),
        ));
    }
    if backend.klasse() == Vertraulichkeitsklasse::ApiExtern {
        return Err(Fehler::Vertraulichkeit(
            "run: --target-session is never allowed for class external".to_owned(),
        ));
    }
    let (server, _) = crate::werkzeugsatz::ZielSitzung::parsen(spec).map_err(Fehler::Bedienung)?;
    if !matches!(args.target_minuten, Some(1..=60)) {
        return Err(Fehler::Bedienung(
            "run: --target-minutes must be between 1 and 60".to_owned(),
        ));
    }
    if !args.mcp.iter().any(|m| m == &server) || !args.mcp_schreiben.iter().any(|m| m == &server) {
        return Err(Fehler::Bedienung(format!(
            "run: --target-session requires --mcp {server} and --mcp-write {server}"
        )));
    }
    Ok(())
}

/// Loest das Programm eines Backends zu einem absoluten, kanonischen Pfad auf.
fn programm_pruefen(programm: &Path, name: &str) -> Result<PathBuf, Fehler> {
    codex::programm_aufloesen(programm, std::env::var_os("PATH").as_deref()).ok_or_else(|| {
        Fehler::Bedienung(format!(
            "run: {name} binary not found: {}",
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
    let mut ro_roh: Vec<(PathBuf, bool)> = args
        .lese_ordner
        .iter()
        .cloned()
        .map(|p| (p, false))
        .collect();
    ro_roh.extend(args.lese_ordner_rekursiv.iter().cloned().map(|p| (p, true)));
    let lese_ordner = if ro_roh.is_empty() {
        Vec::new()
    } else {
        if stufe == Stufe::Kein {
            return Err(Fehler::Bedienung(
                "run: --read-dir requires --access read, write, or exec".to_owned(),
            ));
        }
        let home = std::env::var_os("HOME")
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| Fehler::Bedienung("run: HOME is not set".to_owned()))?;
        crate::huelle::lese_ordner_validieren(&ro_roh, &home, &konfig::daten_verzeichnis()?)?
    };
    match backend {
        Backend::Claude => lauf_plan_claude(
            args,
            prompt,
            gateway,
            stufe,
            projektion,
            hat_bilder,
            egress_bridge,
            &lese_ordner,
        ),
        Backend::Codex => lauf_plan_codex(
            args,
            prompt,
            gateway,
            stufe,
            projektion,
            codex_ablage,
            codex_bild_ordner,
            codex_bild_pfade,
            egress_bridge,
            &lese_ordner,
        ),
        Backend::Agy => lauf_plan_agy(
            args,
            run_id,
            prompt,
            gateway,
            stufe,
            projektion,
            codex_bild_ordner,
            egress_bridge,
            &lese_ordner,
        ),
        Backend::Anbieter(_) | Backend::Lokal => {
            lauf_plan_provider(backend, args, stufe, hat_bilder, lese_ordner)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn lauf_plan_claude(
    args: &RunArgs,
    prompt: &str,
    gateway: Option<&kalnor_runner::GatewayEintrag>,
    stufe: Stufe,
    projektion: Option<&Projektion>,
    hat_bilder: bool,
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
    lese_ordner: &[crate::huelle::LeseOrdner],
) -> Result<LaufPlan, Fehler> {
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
        befehle_sandbox: stufe.fuehrt_aus(),
        effort: args.effort.clone(),
        mit_bildern: hat_bilder,
        fast_mode: args.service_tier.as_deref() == Some("fast"),
        fallback_model: args.fallback_model.clone(),
        max_budget_usd: args.max_budget_usd.clone(),
        lese_ordner: lese_ordner.iter().map(|o| o.pfad.clone()).collect(),
    };
    pruefe_profilwerte(&profil)?;
    let cwd = std::fs::canonicalize(&args.cwd)?;
    let programm = programm_pruefen(&claude_programm(), "claude")?;
    let projektion = projektion
        .ok_or_else(|| Fehler::Bedienung("run: projection missing (claude)".to_owned()))?;
    let huelle = crate::huelle::claude_huelle(
        &profil,
        prompt,
        &cwd,
        &programm,
        projektion,
        &konfig::daten_verzeichnis()?,
        egress_bridge,
        lese_ordner,
    )?;
    Ok(LaufPlan::Claude {
        profil,
        programm,
        cwd,
        huelle,
    })
}

#[allow(clippy::too_many_arguments)]
fn lauf_plan_codex(
    args: &RunArgs,
    prompt: &str,
    gateway: Option<&kalnor_runner::GatewayEintrag>,
    stufe: Stufe,
    projektion: Option<&Projektion>,
    codex_ablage: Option<&Path>,
    codex_bild_ordner: Option<&Path>,
    codex_bild_pfade: &[PathBuf],
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
    lese_ordner: &[crate::huelle::LeseOrdner],
) -> Result<LaufPlan, Fehler> {
    let sandbox = if stufe.schreibt() {
        CodexSandbox::WorkspaceWrite
    } else {
        CodexSandbox::ReadOnly
    };
    let programm = programm_pruefen(&codex::codex_programm(), "codex")?;
    let (mut lese_pfade, mut gesperrte_pfade) =
        codex::rechte_pfade(&programm, &codex::codex_home_fuer_lauf()?);
    let cwd = std::fs::canonicalize(&args.cwd)?;
    codex_lese_ordner_anwenden(&mut lese_pfade, &mut gesperrte_pfade, lese_ordner, &cwd)?;
    let profil = CodexProfil {
        model: args.modell.clone(),
        sandbox,
        resume: args.resume.clone(),
        gateway: gateway.cloned(),
        befehle_netz: stufe.fuehrt_aus() && args.befehle_netz,
        ohne_shell: stufe == Stufe::Kein,
        lese_pfade,
        gesperrte_pfade,
        effort: args.effort.clone(),
        service_tier: args.service_tier.clone(),
        bild_pfade: codex_bild_pfade.to_vec(),
    };
    pruefe_codex_profilwerte(&profil)?;
    let projektion = projektion
        .ok_or_else(|| Fehler::Bedienung("run: projection missing (codex)".to_owned()))?;
    let ablage = codex_ablage
        .ok_or_else(|| Fehler::Bedienung("run: session store missing (codex)".to_owned()))?;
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
        lese_ordner,
    )?;
    Ok(LaufPlan::Codex {
        profil,
        programm,
        cwd,
        huelle,
    })
}

#[allow(clippy::too_many_arguments)]
fn lauf_plan_agy(
    args: &RunArgs,
    run_id: &RunId,
    prompt: &str,
    gateway: Option<&kalnor_runner::GatewayEintrag>,
    stufe: Stufe,
    projektion: Option<&Projektion>,
    codex_bild_ordner: Option<&Path>,
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
    lese_ordner: &[crate::huelle::LeseOrdner],
) -> Result<LaufPlan, Fehler> {
    let modell = agy::modell_aufloesen_standard(args.modell.as_deref(), args.effort.as_deref());
    pruefe_agy_profilwerte(
        modell.as_deref(),
        args.effort.as_deref(),
        args.agent.as_deref(),
        args.resume.as_deref(),
    )?;
    let cwd = std::fs::canonicalize(&args.cwd)?;
    let programm = programm_pruefen(&agy::agy_programm(), "agy")?;
    let projektion =
        projektion.ok_or_else(|| Fehler::Bedienung("run: projection missing (agy)".to_owned()))?;
    let stream_input = args.stream_input || prompt.starts_with('-') || prompt.len() > 32 * 1024;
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
        lese_ordner,
    )?;
    Ok(LaufPlan::Agy {
        profil,
        programm,
        cwd,
        huelle,
        laufzeit,
    })
}

fn lauf_plan_provider(
    backend: Backend,
    args: &RunArgs,
    stufe: Stufe,
    hat_bilder: bool,
    lese_ordner: Vec<crate::huelle::LeseOrdner>,
) -> Result<LaufPlan, Fehler> {
    let modell = args.modell.clone().unwrap_or_else(|| {
        backend
            .standard_modell()
            .unwrap_or_else(|| "unknown".to_owned())
    });
    if modell.starts_with('-') {
        return Err(Fehler::Bedienung(
            "run: model must not start with '-'".to_owned(),
        ));
    }
    kalnor_provider::basis_url_ueberschreibung_pruefen()
        .map_err(|text| Fehler::Bedienung(format!("run: {text}")))?;
    let mut autostart = None;
    let mut kontext_fenster_tokens = STANDARD_KONTEXT_FENSTER_TOKENS;
    let profil = match backend {
        Backend::Anbieter(_) => {
            let eintrag = backend.eintrag().ok_or_else(|| {
                Fehler::Bedienung(format!("run: provider {} is missing", backend.name()))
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
                        "The selected model does not support images.".to_owned(),
                    ));
                }
            }
            let mut profil = backend
                .anbieter_profil(modell)
                .map_err(|text| Fehler::Bedienung(format!("run: {text}")))?;
            profil.reasoning_effort.clone_from(&args.effort);
            profil
        }
        Backend::Lokal => {
            let ziel = lokal::aufloesen(args.modell.as_deref())?;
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
            "run: --reasoning is only available with --backend local".to_owned(),
        ));
    }
    let schluessel = provider_schluessel_fuer(&profil)?;
    let cwd = std::fs::canonicalize(&args.cwd)?;
    konfig::bindquellen_pruefen(
        &[("wrapper working directory".to_owned(), cwd.clone())],
        &konfig::geschuetzte_pfade()?,
        true,
        "read-wrapper bind source",
    )?;
    let programm = std::env::current_exe()?;
    let zugriff = zugriff_fuer_provider(stufe);
    let max_runden = args.max_runden.unwrap_or(match zugriff {
        Zugriff::Kein | Zugriff::Lesen => 20,
        Zugriff::Schreiben => 30,
        Zugriff::Ausfuehren => 40,
    });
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
        lese_ordner,
    })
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
            "run: provider {} has no default model; specify --model",
            eintrag.id
        )));
    }
    if !eintrag.allow_unlisted_models && !eintrag.models.iter().any(|m| m.id == modell) {
        let bekannt: Vec<&str> = eintrag.models.iter().map(|m| m.id.as_str()).collect();
        return Err(Fehler::Bedienung(format!(
            "run: model {modell} is not in the registry for {} (known: {})",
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
                "run: {name} must not start with '-': {wert}"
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
                "run: {name} must not start with '-': {wert}"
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
            "run: agent must contain at most 64 ASCII characters (A-Z, 0-9, ., _, -)".to_owned(),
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
            "Note: task branch {} ({} commits, {} changed) - run `kalnor worktree merge {run_id}` to apply",
            st.branch, st.commits_ahead, st.dirty_files
        ));
        return;
    }
    let offen = offene_aenderungen_anzahl(daten, run_id);
    if offen > 0 {
        let einzel = if offen == 1 { "change" } else { "changes" };
        schreibe_stderr(&format!(
            "Note: {offen} open {einzel} - run `kalnor changes {run_id}` to inspect, `kalnor apply {run_id}` to apply"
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
            "run: --backend {} requires --class external; got {wert}",
            backend.name()
        ))),
        None => Err(Fehler::Vertraulichkeit(format!(
            "run: --backend {} requires --class external; rejected without --class",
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
                "Environment variable {} is missing or empty; \
                 set the provider key before starting kalnor run",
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
    let (aktive_variable, wert) =
        if let Some(wert) = crate::konfig::anbieter_schluessel(&profil.schluessel_variable) {
            (profil.schluessel_variable.as_str(), Some(wert))
        } else if profil.name == "anthropic-api"
            && profil.schluessel_variable == "KALNOR_ANTHROPIC_API_KEY"
            && let Some(wert) = crate::konfig::anbieter_schluessel("ANTHROPIC_API_KEY")
        {
            ("ANTHROPIC_API_KEY", Some(wert))
        } else {
            (profil.schluessel_variable.as_str(), None)
        };
    let schluessel = provider_schluessel_aus(profil, wert.as_deref())?;
    // Der Schluessel des aktiven Laufs wird auch ab 6 Zeichen geschwaerzt (Ledger, Rohstrom).
    kalnor_security::aktiven_schluessel_merken(aktive_variable, &schluessel);
    // S7: Ein Kopfzeilenwert aus der Datei darf den Schluessel nie enthalten (er ginge sonst
    // auch dorthin, wo nur die Datei hinsieht, und in Fehlermeldungen des Anbieters).
    if profil
        .extra_headers
        .iter()
        .any(|(_, wert)| wert.contains(&schluessel))
    {
        return Err(Fehler::Provider(
            kalnor_provider::ProviderFehler::Bedienung(format!(
                "Provider {}: S7 violated: a value in dialect.extra_headers contains the key from {}",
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
            "run: at most {MAX_BILD_ANHAENGE} image attachments per prompt"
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
                    "run: invalid or duplicate --image-attachment ID: {id}"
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
        return Err(fehler(&"not a regular file or larger than 5 MiB"));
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
                "run: {name} must not start with '-': {wert}"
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

#[cfg(test)]
mod bundle_rules_tests {
    use super::*;

    #[test]
    fn aktive_bundle_regeln_werden_fuer_alle_cli_backends_injiziert() {
        let dir = tempfile::tempdir().unwrap();
        let rules_dir = dir.path().join("rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        std::fs::write(
            rules_dir.join("postgres-readonly.md"),
            "# PostgreSQL Safety Rule\n\n- Never execute destructive DDL/DML.\n",
        )
        .unwrap();
        std::fs::write(
            rules_dir.join("github-safety.md"),
            "# GitHub Connector Rules\n\n- Never force-push.\n",
        )
        .unwrap();

        let geladen = lade_aktive_bundle_regeln_aus(dir.path()).expect("bundle rules loaded");
        assert!(geladen.starts_with("[Active Bundle Rules]\n"));
        assert!(geladen.contains("Never force-push."));
        assert!(geladen.contains("Never execute destructive DDL/DML."));

        for cli_backend in [Backend::Claude, Backend::Codex, Backend::Agy] {
            let prompt = run_modell_prompt_mit_regeln(
                "Inspect open pull requests",
                &[],
                cli_backend,
                None,
                Some(&geladen),
            );
            assert!(
                prompt.contains("Inspect open pull requests"),
                "{cli_backend:?}"
            );
            assert!(
                prompt.contains("[Active Bundle Rules]\n# GitHub Connector Rules"),
                "{cli_backend:?}: {prompt}"
            );
        }

        // Provider backends receive bundle rules via `standards_guide`, not duplicated in user prompt.
        let provider_prompt = run_modell_prompt_mit_regeln(
            "Inspect open pull requests",
            &[],
            Backend::Lokal,
            None,
            Some(&geladen),
        );
        assert_eq!(provider_prompt, "Inspect open pull requests");
    }
}
