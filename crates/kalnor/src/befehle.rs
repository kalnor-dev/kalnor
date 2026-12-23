//! Umsetzung der Unterbefehle.

use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kalnor_ledger::bericht::{
    FeldSumme, KostenSummen, LaufBericht, TokenSummen, ZeitraumBericht, bericht_je_lauf,
    bericht_zeitraum,
};
use kalnor_ledger::projektion::{BillingEingaben, Quelle, projiziere};
use kalnor_ledger::{EventStore, MAX_SUCH_LIMIT, SqliteLedger, StateStore, SuchAnfrage};
use kalnor_lifecycle::{Ablaeufe, Aufloesung, RecoveryErgebnis};
use kalnor_protocol::ereignis::{AuftragEingereicht, Ereignis};
use kalnor_protocol::{NeuesEreignis, Payload, RunId, Wert, ZugriffArt};
use kalnor_provider::{
    AnbieterProfil, AuthArt, HttpClient, ProviderLaufSpez, STANDARD_KONTEXT_FENSTER_TOKENS,
    TIMEOUT_STANDARD, WerkzeugKind, Zugriff, provider_lauf, session_id_gueltig, sitzung_laden,
    sitzungs_verzeichnis,
};
use kalnor_runner::prozess::signalisiere_supervisor;
use kalnor_runner::{
    Abbruch, AgyLaufSpez, AgyProfil, ClaudeLaufSpez, ClaudeProfil, CodexLaufSpez, CodexProfil,
    CodexSandbox, Huelle, PidDatei, RecoveryAktion, SupervisorSignal, agy_lauf, claude_lauf,
    codex_lauf, recover as runner_recover,
};
use kalnor_sandbox::{
    Auftragsdeklaration, Entscheidung, Vertraulichkeitsklasse, backend_zulaessig,
};
use kalnor_workcopy::{Aenderungen, Arbeitskopie, ArbeitskopieFehler};
use rustix::process::Signal;
use serde::Serialize;
use serde_json::json;
use time::OffsetDateTime;

use crate::anbieter::Anbieter;
use crate::backend::Backend;
use crate::cli::{
    AenderungenArgs, ApproveArgs, EventsArgs, ExportArgs, FilesArgs, KillArgs, OpenArgs,
    RecoverArgs, ReportArgs, ResolveArgs, RunArgs, SearchArgs, StatusArgs, UebernehmenArgs,
    VerwerfenArgs, WorktreeArgs, WorktreeBefehl,
};
use crate::ergebnisse::{self, ErgebnisFehler};
use crate::git_worktree::{GitWorktree, GitWorktreeFehler};
use crate::huelle::Projektion;
use crate::zugriff::{self, Stufe};
use crate::{agy, codex, fehler::Fehler, fehlermeldung, konfig, lokal, routing};

const LEASE_MS: u64 = 60_000;
const KILL_FRIST: Duration = Duration::from_secs(30);
const RECOVER_FRIST: Duration = Duration::from_secs(120);
const STANDARD_MODELL: &str = "claude-haiku-5-5";
const STANDARD_TIMEOUT: u64 = 1800;

/// Zeigt und prueft den Werkzeugkatalog.
pub fn katalog(args: crate::cli::KatalogArgs) -> Result<i32, Fehler> {
    crate::katalog::ausfuehren(args.json, args.pruefen, args.abgleich)
}

/// Zeigt die gemeinsame Modellliste von Web und Terminal-Chat.
pub fn modelle(args: crate::cli::ModelsArgs) -> Result<i32, Fehler> {
    use crate::terminal::{stdout_zeile, terminal_sicher_zeile};

    let backend = args
        .backend
        .as_deref()
        .map(|name| Backend::parsen(Some(name)))
        .transpose()?;
    let liste = crate::web::backend_liste_sync(&konfig::preise_geladen()?, backend)?;
    if args.json {
        stdout_zeile(serde_json::to_string_pretty(&liste)?)?;
        return Ok(0);
    }
    for (index, eintrag) in liste.iter().enumerate() {
        let name = eintrag["backend"].as_str().unwrap_or("?");
        let status = if eintrag["startable"].as_bool() == Some(true) {
            "startbereit"
        } else {
            eintrag["reason"].as_str().unwrap_or("nicht startbar")
        };
        let abstand = if index == 0 { "" } else { "\n" };
        if !stdout_zeile(format_args!(
            "{abstand}{} · {}",
            terminal_sicher_zeile(name),
            terminal_sicher_zeile(status)
        ))? {
            break;
        }
        let standard = eintrag["default_model"].as_str();
        let modelle = eintrag["models"].as_array().into_iter().flatten();
        for id in modelle.filter_map(|modell| modell["id"].as_str()) {
            let zusatz = if Some(id) == standard {
                "  (Standard)"
            } else {
                ""
            };
            if !stdout_zeile(format_args!("  {}{zusatz}", terminal_sicher_zeile(id)))? {
                return Ok(0);
            }
        }
    }
    Ok(0)
}

/// Schreibt fehlertolerant auf stderr; eine geschlossene Pipe darf nie panicken.
/// Die Meldungen enthalten auch Fremdtext (Fehler aus Hilfsprogrammen, Dateinamen,
/// Serverantworten): Steuerzeichen und Escape-Sequenzen werden entfernt, Folgezeilen
/// mehrzeiliger Meldungen eingerueckt (`terminal::meldung_sicher`).
fn schreibe_stderr(text: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "{}",
        crate::terminal::meldung_sicher(text)
    );
}

/// Schreibt fehlertolerant auf stdout; eine geschlossene Pipe darf nie panicken.
/// Auf einem Terminal wird gefiltert (die Antwort stammt vom Modell); in einer Pipe
/// oder Datei bleibt der Text byte-genau erhalten, denn dort ist er Nutzlast.
fn schreibe_stdout(text: &str) {
    use std::io::IsTerminal;
    let stdout = std::io::stdout();
    let _ = writeln!(stdout.lock(), "{}", stdout_text(text, stdout.is_terminal()));
}

/// Text fuer stdout: auf einem Terminal gefiltert, sonst unveraendert.
fn stdout_text(text: &str, terminal: bool) -> std::borrow::Cow<'_, str> {
    if terminal {
        crate::terminal::terminal_sicher(text)
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Datenorte eines geoeffneten Datenverzeichnisses.
pub(crate) struct Daten {
    pub(crate) wurzel: PathBuf,
    pub(crate) ledger: Arc<SqliteLedger>,
    pid_dir: PathBuf,
    roh_dir: PathBuf,
    pub(crate) sitzungen_dir: PathBuf,
}

/// Oeffnet das Datenverzeichnis und legt Unterverzeichnisse an.
pub(crate) fn daten_oeffnen() -> Result<Daten, Fehler> {
    let wurzel = konfig::daten_verzeichnis()?;
    daten_oeffnen_unter(&wurzel)
}

/// Oeffnet ein Datenverzeichnis und stellt Nur-Owner-Rechte sicher.
fn daten_oeffnen_unter(wurzel: &Path) -> Result<Daten, Fehler> {
    std::fs::create_dir_all(wurzel)?;
    let pid_dir = wurzel.join("pid");
    let roh_dir = wurzel.join("roh");
    let sitzungen_dir = sitzungs_verzeichnis(wurzel);
    std::fs::create_dir_all(&pid_dir)?;
    std::fs::create_dir_all(&roh_dir)?;
    std::fs::create_dir_all(&sitzungen_dir)?;
    verzeichnis_rechte(wurzel);
    verzeichnis_rechte(&pid_dir);
    verzeichnis_rechte(&roh_dir);
    verzeichnis_rechte(&sitzungen_dir);
    let ledger_pfad = wurzel.join("ledger.sqlite");
    let ledger = Arc::new(SqliteLedger::oeffnen(&ledger_pfad)?);
    datei_rechte(&ledger_pfad);
    Ok(Daten {
        wurzel: wurzel.to_path_buf(),
        ledger,
        pid_dir,
        roh_dir,
        sitzungen_dir,
    })
}

/// Oeffnet das Datenverzeichnis ausschliesslich lesend und legt nichts an.
pub(crate) fn daten_nur_lesen() -> Result<Daten, Fehler> {
    let wurzel = konfig::daten_verzeichnis()?;
    daten_nur_lesen_unter(&wurzel)
}

/// Oeffnet eine bestehende Datenbank lesend; fehlt sie, gibt es eine klare Meldung.
fn daten_nur_lesen_unter(wurzel: &Path) -> Result<Daten, Fehler> {
    let ledger_pfad = wurzel.join("ledger.sqlite");
    let ledger = Arc::new(SqliteLedger::oeffnen_nur_lesen(&ledger_pfad)?);
    Ok(Daten {
        wurzel: wurzel.to_path_buf(),
        ledger,
        pid_dir: wurzel.join("pid"),
        roh_dir: wurzel.join("roh"),
        sitzungen_dir: sitzungs_verzeichnis(wurzel),
    })
}

/// Setzt ein Verzeichnis auf `0700`; schlaegt das fehl, wird gewarnt.
fn verzeichnis_rechte(pfad: &Path) {
    if let Err(fehler) = std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o700)) {
        schreibe_stderr(&format!(
            "Warnung: Rechte 0700 nicht gesetzt für {}: {fehler}",
            crate::terminal::terminal_sicher_zeile(&pfad.display().to_string())
        ));
    }
}

/// Setzt eine Datei auf `0600`; schlaegt das fehl, wird gewarnt.
fn datei_rechte(pfad: &Path) {
    if let Err(fehler) = std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o600)) {
        schreibe_stderr(&format!(
            "Warnung: Rechte 0600 nicht gesetzt für {}: {fehler}",
            crate::terminal::terminal_sicher_zeile(&pfad.display().to_string())
        ));
    }
}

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
fn geerbte_reasoning(vorlauf: Option<&RunId>, modell: Option<&str>) -> Option<String> {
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

/// Obergrenze des Prompts von stdin (`run --prompt-stdin`).
const PROMPT_STDIN_MAX: u64 = 4 * 1024 * 1024;

/// Liest den Prompt von stdin (`run --prompt-stdin`); abschliessende
/// Zeilenenden fallen weg.
pub(crate) fn prompt_von_stdin() -> Result<String, Fehler> {
    use std::io::Read as _;
    let mut text = String::new();
    std::io::stdin()
        .lock()
        .take(PROMPT_STDIN_MAX + 1)
        .read_to_string(&mut text)
        .map_err(|fehler| Fehler::Bedienung(format!("run: stdin nicht lesbar: {fehler}")))?;
    if text.len() as u64 > PROMPT_STDIN_MAX {
        return Err(Fehler::Bedienung(
            "run: Prompt von stdin ist größer als 4 MiB".to_owned(),
        ));
    }
    Ok(text.trim_end_matches(['\n', '\r']).to_owned())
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
fn gateway_benutzt(args: &RunArgs) -> bool {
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
fn pruefe_backend_optionen(backend: Backend, args: &RunArgs, stufe: Stufe) -> Result<(), Fehler> {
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
fn modell_pruefen(eintrag: &Anbieter, gewaehlt: Option<&str>, modell: &str) -> Result<(), Fehler> {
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
fn pruefe_codex_profilwerte(profil: &CodexProfil) -> Result<(), Fehler> {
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
fn pruefe_agy_profilwerte(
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

/// Fuehrt `kalnor status` aus.
pub fn status(args: StatusArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    match args.run {
        Some(run) => {
            let run_id = parse_run_id(&run)?;
            let zustand = daten
                .ledger
                .zustand(&run_id)
                .map_err(|_| Fehler::Bedienung(format!("status: Lauf {run} unbekannt")))?;
            if !crate::terminal::stdout_zeile(format_args!(
                "{}  {}  {}  {}",
                zustand.run_id,
                zustand.zustand,
                start_anzeige(daten.ledger.as_ref(), &run_id),
                lease_anzeige(&zustand.lease)
            ))? {
                return Ok(0);
            }
            if !crate::terminal::stdout_zeile("Verlauf:")? {
                return Ok(0);
            }
            for uebergang in daten.ledger.uebergaenge(&run_id)? {
                if !crate::terminal::stdout_zeile(format_args!(
                    "  {}: {} -> {} (owner {})",
                    uebergang.revision, uebergang.von, uebergang.nach, uebergang.owner
                ))? {
                    return Ok(0);
                }
            }
            if let Some(ursache) = daten
                .ledger
                .ereignisse(&run_id)
                .ok()
                .and_then(|ereignisse| letzte_fehlerursache(&ereignisse))
                && !crate::terminal::stdout_zeile(format_args!(
                    "Fehler: {}",
                    fehlermeldung::meldung_jetzt(&ursache)
                ))?
            {
                return Ok(0);
            }
            match daten.ledger.pruefe_lauf(&run_id) {
                Ok(()) => {
                    let _ = crate::terminal::stdout_zeile("Kette: intakt")?;
                }
                Err(fehler) => {
                    let _ = crate::terminal::stdout_zeile(format_args!(
                        "Kette: {}",
                        crate::terminal::terminal_sicher_zeile(&fehler.to_string())
                    ))?;
                }
            }
        }
        None => {
            let zustaende = daten.ledger.alle_zustaende()?;
            let mut eintraege: Vec<(kalnor_ledger::LaufZustand, Option<OffsetDateTime>)> =
                zustaende
                    .into_iter()
                    .map(|zustand| {
                        let start = start_zeitpunkt(daten.ledger.as_ref(), &zustand.run_id);
                        (zustand, start)
                    })
                    .collect();
            eintraege.sort_by_key(|eintrag| std::cmp::Reverse(eintrag.1));
            for (zustand, start) in &eintraege {
                let start = start
                    .map(|wert| wert.format(&time::format_description::well_known::Rfc3339))
                    .transpose()
                    .map_err(Fehler::from)?
                    .unwrap_or_else(|| "-".to_owned());
                if !crate::terminal::stdout_zeile(format_args!(
                    "{}  {}  {}  {}  {}",
                    zustand.run_id,
                    zustand.zustand,
                    start,
                    lease_anzeige(&zustand.lease),
                    supervisor_pid_anzeige(&daten.pid_dir, &zustand.run_id)
                ))? {
                    return Ok(0);
                }
            }
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor events` aus.
pub fn events(args: EventsArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    daten
        .ledger
        .zustand(&run_id)
        .map_err(|_| Fehler::Bedienung(format!("events: Lauf {} unbekannt", args.run)))?;
    // Ausgabe der Ablage: geschwaerzte Sicht (Rohtext nur fuer funktionale Leser).
    let ereignisse = daten.ledger.ereignisse_gefiltert(&run_id)?;
    for ereignis in &ereignisse {
        let weiter = if args.json {
            crate::terminal::stdout_zeile(serde_json::to_string(ereignis)?)?
        } else {
            // Eine Zeile je Ereignis; Modell- und Werkzeugtext darf keine Zeile vortaeuschen.
            crate::terminal::stdout_zeile(crate::terminal::terminal_sicher_zeile(&ereignis_zeile(
                ereignis,
            )))?
        };
        if !weiter {
            return Ok(0);
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor search` aus: globale FTS5-Volltextsuche ueber alle Laeufe.
pub fn search(args: SearchArgs) -> Result<i32, Fehler> {
    if args.limit == 0 || args.limit > MAX_SUCH_LIMIT {
        return Err(Fehler::Bedienung(format!(
            "search: --limit muss zwischen 1 und {MAX_SUCH_LIMIT} liegen"
        )));
    }
    let query = args.query.trim().to_owned();
    let backend = args
        .backend
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned);
    let projekt = args
        .projekt
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);

    let ledger_pfad = konfig::daten_verzeichnis()?.join("ledger.sqlite");
    let treffer = if query.is_empty() || !ledger_pfad.is_file() {
        Vec::new()
    } else {
        let mut ledger = SqliteLedger::oeffnen_nur_lesen(&ledger_pfad)?;
        if !ledger.hat_suchindex()?
            && let Ok(migriert) = SqliteLedger::oeffnen(&ledger_pfad)
        {
            ledger = migriert;
        }
        let anfrage = SuchAnfrage {
            query: query.clone(),
            limit: args.limit,
            backend,
            projekt,
        };
        ledger.suche(&anfrage)?
    };

    if args.json {
        let aus = json!({
            "query": query,
            "count": treffer.len(),
            "results": treffer,
        });
        let gefiltert = kalnor_security::filtern_wert(&aus);
        let _ = crate::terminal::stdout_zeile(serde_json::to_string(&gefiltert)?)?;
    } else if treffer.is_empty() {
        let _ = crate::terminal::stdout_zeile("Keine Treffer.")?;
    } else {
        for eintrag in &treffer {
            let kopf = if eintrag.cwd.is_empty() {
                format!(
                    "{}  {}  {}  {}",
                    eintrag.run_id, eintrag.backend, eintrag.state, eintrag.started_ts
                )
            } else {
                format!(
                    "{}  {}  {}  {}  {}",
                    eintrag.run_id, eintrag.backend, eintrag.state, eintrag.started_ts, eintrag.cwd
                )
            };
            if !crate::terminal::stdout_zeile(crate::terminal::terminal_sicher_zeile(&kopf))? {
                return Ok(0);
            }
            if !eintrag.snippet.is_empty() {
                let zeile = format!("  [{}] {}", eintrag.matched_field, eintrag.snippet);
                if !crate::terminal::stdout_zeile(crate::terminal::terminal_sicher_zeile(&zeile))? {
                    return Ok(0);
                }
            }
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor kill` aus.
/// Hoechstens so lange wartet `kill` auf die PID-Datei eines aktiven Laufs.
const PID_WARTE_FRIST: Duration = Duration::from_secs(5);

pub fn kill(args: KillArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let run_id = parse_run_id(&args.run)?;
    let zustand = daten
        .ledger
        .zustand(&run_id)
        .map_err(|_| Fehler::Bedienung(format!("kill: Lauf {} unbekannt", args.run)))?;
    if ist_terminal_zustand(&zustand.zustand) {
        println!("kill: {run_id} ist schon beendet ({})", zustand.zustand);
        return Ok(0);
    }

    let pid_pfad = daten.pid_dir.join(run_id.as_str());
    // Zwischen `running` und dem Start des Supervisors gibt es noch keine
    // PID-Datei. Lebt die Lease, kurz auf sie warten statt abzubrechen; die
    // Datei entsteht atomar per rename.
    let mut gelesen = PidDatei::lesen(&pid_pfad);
    let warte_ende = Instant::now() + PID_WARTE_FRIST;
    while matches!(&gelesen, Err(kalnor_runner::PidDateiFehler::Io(fehler)) if fehler.kind() == ErrorKind::NotFound)
        && zustand.lease.is_some()
        && Instant::now() < warte_ende
    {
        std::thread::sleep(Duration::from_millis(50));
        gelesen = PidDatei::lesen(&pid_pfad);
    }
    match gelesen {
        Ok(pid) => {
            match signalisiere_supervisor(
                pid.supervisor_pid,
                pid.supervisor_startzeit,
                Signal::TERM,
            )? {
                SupervisorSignal::Gesendet => {
                    let frist = Instant::now() + KILL_FRIST;
                    loop {
                        let aktuell = daten.ledger.zustand(&run_id)?;
                        if ist_terminal_zustand(&aktuell.zustand) {
                            println!("kill: {run_id} -> {}", aktuell.zustand);
                            return Ok(0);
                        }
                        if Instant::now() >= frist {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    eprintln!("kill: {run_id} nicht innerhalb der Frist beendet");
                    Ok(1)
                }
                SupervisorSignal::Tot => {
                    let toter_owner =
                        konfig::lease_owner_fuer(pid.supervisor_pid, pid.supervisor_startzeit);
                    let aktion = recover_mit_warten(&pid_pfad, true)?;
                    let neu =
                        after_recover(daten.ledger.as_ref(), &run_id, aktion, Some(&toter_owner))?;
                    if matches!(
                        aktion,
                        RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden
                    ) {
                        entferne_pid_datei(&daten.pid_dir, &run_id);
                        println!("kill: {run_id} -> {neu}");
                        Ok(0)
                    } else {
                        eprintln!("kill: {run_id} nicht aufgeloest ({aktion})");
                        Ok(1)
                    }
                }
            }
        }
        Err(kalnor_runner::PidDateiFehler::Io(fehler)) if fehler.kind() == ErrorKind::NotFound => {
            if zustand.lease.is_some() {
                return Err(Fehler::Bedienung(format!(
                    "kill: {run_id}: keine PID-Datei und Lease lebt noch; nichts unternommen"
                )));
            }
            let owner = konfig::lease_owner()?;
            let ablauf = Ablaeufe::neu(daten.ledger.as_ref());
            ablauf.recover(&run_id, &owner, LEASE_MS, "cli", &konfig::jetzt_ts(), None)?;
            let neu = daten.ledger.zustand(&run_id)?.zustand;
            println!("kill: {run_id} -> {neu}");
            Ok(0)
        }
        Err(fehler) => Err(Fehler::PidDatei(fehler)),
    }
}

/// Fuehrt `kalnor recover` aus.
pub fn recover(args: RecoverArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let owner = konfig::lease_owner()?;
    let ablauf = Ablaeufe::neu(daten.ledger.as_ref());
    let filter = match &args.run {
        Some(wert) => Some(parse_run_id(wert)?),
        None => None,
    };

    let mut fehlgeschlagen = false;
    live_aufraeumen(&daten.wurzel, |run| {
        daten.ledger.zustand(run).ok().map(|z| z.zustand)
    });
    // Ketten zuerst: ihre Schrittlaeufe und Pruefungen beendet die Ketten-Recovery
    // (der Owner ist tot, die Kinder koennen aber noch leben).
    for meldung in crate::kette::wiederherstellung::ketten_aufraeumen(&daten, filter.as_ref()) {
        // Die Meldung traegt Fehlertexte (Pfade, Dateisystem): einzeilig filtern.
        let text = crate::terminal::terminal_sicher_zeile(&meldung.text);
        if meldung.ok {
            println!("recover: Kette {} {}", meldung.run, text);
        } else {
            println!("recover: Kette {} {}", meldung.run, text);
            fehlgeschlagen = true;
        }
    }
    let mut eintraege = std::fs::read_dir(&daten.pid_dir)?.collect::<Result<Vec<_>, _>>()?;
    eintraege.sort_by_key(|eintrag| eintrag.file_name());
    for eintrag in eintraege {
        let dateiname = eintrag.file_name().to_string_lossy().into_owned();
        let Ok(run_id) = RunId::parse(&dateiname) else {
            continue;
        };
        if let Some(gefiltert) = &filter
            && run_id.as_str() != gefiltert.as_str()
        {
            continue;
        }
        let pid = match PidDatei::lesen(&eintrag.path()) {
            Ok(pid) => pid,
            Err(kalnor_runner::PidDateiFehler::Io(fehler))
                if fehler.kind() == ErrorKind::NotFound =>
            {
                continue;
            }
            Err(fehler) => {
                schreibe_stderr(&format!("recover: {run_id}: PID-Datei: {fehler}"));
                fehlgeschlagen = true;
                continue;
            }
        };
        let toter_owner = konfig::lease_owner_fuer(pid.supervisor_pid, pid.supervisor_startzeit);
        let aktion = match recover_mit_warten(&eintrag.path(), args.warten) {
            Ok(aktion) => aktion,
            Err(fehler) => {
                schreibe_stderr(&format!("recover: {run_id}: {fehler}"));
                fehlgeschlagen = true;
                continue;
            }
        };
        let toter_owner = match aktion {
            RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden => {
                Some(toter_owner.as_str())
            }
            _ => None,
        };
        match aktion {
            RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden => {
                match ablauf.recover(
                    &run_id,
                    &owner,
                    LEASE_MS,
                    "cli",
                    &konfig::jetzt_ts(),
                    toter_owner,
                ) {
                    Ok(RecoveryErgebnis::Wiederhergestellt) => {
                        println!("recover: {run_id} -> unknown (orphaned)");
                    }
                    Ok(RecoveryErgebnis::QueuedAbgebrochen) => {
                        println!("recover: {run_id} -> cancelled");
                    }
                    Ok(RecoveryErgebnis::Unveraendert) => {
                        println!("recover: {run_id} unveraendert");
                    }
                    Err(fehler) => {
                        schreibe_stderr(&format!("recover: {run_id}: {fehler}"));
                        fehlgeschlagen = true;
                        continue;
                    }
                }
                entferne_pid_datei(&daten.pid_dir, &run_id);
            }
            RecoveryAktion::SupervisorLebt => {
                println!("recover: {run_id} supervisor_lebt");
            }
            RecoveryAktion::Unbekannt => {
                println!("recover: {run_id} supervisor unbekannt");
                fehlgeschlagen = true;
            }
            RecoveryAktion::Ueberlebende { anzahl } => {
                println!("recover: {run_id} überlebende: {anzahl}");
                fehlgeschlagen = true;
            }
            RecoveryAktion::Rest => {
                println!("recover: {run_id} rest");
                fehlgeschlagen = true;
            }
            RecoveryAktion::NichtsZuTun => {
                println!("recover: {run_id} nichts zu tun");
            }
        }
    }
    // Verwaltete llama.cpp-Server (R22L) haben eigene PID-Dateien.
    if filter.is_none() && crate::llama::lauf::recover_alle() {
        fehlgeschlagen = true;
    }
    Ok(if fehlgeschlagen { 1 } else { 0 })
}

/// Fuehrt `kalnor resolve` aus.
pub fn resolve(args: ResolveArgs) -> Result<i32, Fehler> {
    if args.grund.trim().is_empty() {
        return Err(Fehler::Bedienung("resolve: --reason fehlt".to_owned()));
    }
    if !ist_aufloesungszustand(&args.zustand) {
        return Err(Fehler::Bedienung(format!(
            "resolve: ungültiges Ziel {}",
            args.zustand
        )));
    }
    let daten = daten_oeffnen()?;
    let run_id = parse_run_id(&args.run)?;
    let zustand = daten
        .ledger
        .zustand(&run_id)
        .map_err(|_| Fehler::Bedienung(format!("resolve: Lauf {} unbekannt", args.run)))?;
    if zustand.zustand != "unknown" {
        return Err(Fehler::Bedienung(format!(
            "resolve: nur aus unknown, aktuell {}",
            zustand.zustand
        )));
    }
    let owner = konfig::lease_owner()?;
    let ablauf = Ablaeufe::neu(daten.ledger.as_ref());
    ablauf.aufloesen(
        &run_id,
        Aufloesung {
            ziel: &args.zustand,
            grund: args.grund.trim(),
            owner: &owner,
            lease_ms: LEASE_MS,
            actor_id: "cli",
            ts: &konfig::jetzt_ts(),
        },
    )?;
    println!("resolve: {run_id} -> {}", args.zustand);
    Ok(0)
}

/// `kalnor provider list|show|check`: Anbieter-Registry, nur lesend, ohne Netz.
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

/// Fuehrt `kalnor report` aus.
pub(crate) fn jetzt_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |dauer| dauer.as_secs())
}

/// Menschenlesbare Kurzform der Kontingentwerte (Guthaben, Fenster, lokal).
/// Lesbarer Name eines Claude-Fensters; unbekannte Schluessel werden abgeleitet.
fn fenster_anzeigename(schluessel: &str) -> String {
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
    use serde_json::Value;
    let reset = |wert: Option<&Value>| -> String {
        match wert.and_then(Value::as_u64) {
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
    };
    let betrag = |wert: Option<&Value>, waehrung: &str| -> String {
        match wert.and_then(Value::as_u64) {
            Some(mikro) => format!(
                "{},{:02} {waehrung}",
                mikro / 1_000_000,
                (mikro % 1_000_000) / 10_000
            ),
            None => format!("unbekannt {waehrung}"),
        }
    };
    let mut teile = Vec::new();
    for (schluessel, name) in [("primary", "5 h"), ("secondary", "Woche")] {
        if let Some(fenster) = werte.get(schluessel) {
            let prozent = fenster
                .get("used_per_mille")
                .and_then(Value::as_u64)
                .map_or("?".to_owned(), |promille| (promille / 10).to_string());
            teile.push(format!(
                "{name}: {prozent} % ({})",
                reset(fenster.get("resets_at"))
            ));
        }
    }
    if let Some(plan) = werte.get("plan_type").and_then(serde_json::Value::as_str) {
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
            reset(fenster.get("resets_at"))
        ));
    }
    if let Some(liste) = werte.as_array() {
        for fenster in liste {
            let status = fenster.get("status").and_then(Value::as_str).unwrap_or("?");
            teile.push(format!("{status} ({})", reset(fenster.get("resets_at"))));
        }
    }
    if let Some(guthaben) = werte.get("balances").and_then(Value::as_array) {
        for eintrag in guthaben {
            let waehrung = eintrag
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or("?");
            teile.push(format!(
                "Guthaben {}",
                betrag(eintrag.get("total_balance"), waehrung)
            ));
        }
    }
    if let Some(verfuegbar) = werte.get("available_balance") {
        let waehrung = werte.get("currency").and_then(Value::as_str).unwrap_or("?");
        teile.push(format!("Guthaben {}", betrag(Some(verfuegbar), waehrung)));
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
    if teile.is_empty() {
        "keine Werte".to_owned()
    } else {
        teile.join(", ")
    }
}

fn hinzu_wort(hinzu: lokal::Hinzu) -> &'static str {
    match hinzu {
        lokal::Hinzu::Neu => "eingetragen",
        lokal::Hinzu::Ersetzt => "ersetzt",
    }
}

/// Fuehrt `kalnor local list|add|remove` aus.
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
fn tag_de(tag: &str) -> String {
    match tag.split('-').collect::<Vec<_>>().as_slice() {
        [j, m, t] => format!("{t}.{m}.{j}"),
        _ => tag.to_owned(),
    }
}

/// Fuehrt `kalnor usage check|import|archive|forget` aus.
pub fn usage(args: crate::cli::UsageArgs) -> Result<i32, Fehler> {
    use crate::cli::UsageBefehl;
    use crate::verbrauch_archiv as archiv;
    let index = || konfig::daten_verzeichnis().map(|dir| dir.join("extern-usage.sqlite"));
    let fehler = |text: String| Fehler::Bedienung(format!("usage: {text}"));
    match args.befehl {
        UsageBefehl::Check(a) => return crate::usage_check::ausfuehren(&a.datei, a.json),
        UsageBefehl::Import(a) => {
            let index = index()?;
            let bytes = archiv::lies_datei(&a.datei).map_err(fehler)?;
            let ergebnis = archiv::importiere_bytes(&index, &bytes).map_err(fehler)?;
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
        }
        UsageBefehl::Archive(a) => {
            let index = index()?;
            let liste = match crate::extern_verbrauch::ExternIndex::oeffnen_lesend(&index)
                .map_err(fehler)?
            {
                Some(idx) => idx.archiv_liste().map_err(fehler)?,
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
        }
        UsageBefehl::Forget(a) => {
            let index = index()?;
            if !archiv::maschinenname_gueltig(&a.maschine) {
                return Err(fehler("Maschinenname ungültig".to_owned()));
            }
            if !a.yes {
                return Err(fehler(format!(
                    "Archivzeilen von {} werden dauerhaft entfernt; zur Bestätigung --yes angeben",
                    a.maschine
                )));
            }
            if !index.is_file() {
                return Err(fehler(format!("Maschine {} nicht im Archiv", a.maschine)));
            }
            let mut idx = crate::extern_verbrauch::ExternIndex::oeffnen(&index).map_err(fehler)?;
            if idx.archiv_entfernen(&a.maschine).map_err(fehler)? == 0 {
                return Err(fehler(format!("Maschine {} nicht im Archiv", a.maschine)));
            }
            println!("usage: Archiv von {} entfernt", a.maschine);
        }
        UsageBefehl::Sync(a) => {
            let konfig = match (a.path, a.machine) {
                (Some(pfad), maschine) => {
                    let machine_id = match maschine {
                        Some(m) => {
                            if !crate::usage_sync::maschine_gueltig(&m) {
                                return Err(fehler(format!("Maschinenname ungültig: {m}")));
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
                        .map_err(fehler)?
                        .ok_or_else(|| {
                            fehler(
                                "Kein `usage_sync` in `sources.json` konfiguriert und kein `--path` angegeben"
                                    .to_owned(),
                            )
                        })?;
                    if let Some(m) = maschine {
                        if !crate::usage_sync::maschine_gueltig(&m) {
                            return Err(fehler(format!("Maschinenname ungültig: {m}")));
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
            .map_err(fehler)?;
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
        }
        UsageBefehl::ImportLedger(a) => {
            let index = index()?;
            let machine = a
                .machine
                .unwrap_or_else(|| format!("{}-historie", crate::usage_sync::aktuelle_maschine()));
            let preise = konfig::preise_geladen()?;
            let ergebnis =
                crate::usage_sync::import_ledger_in_archiv(&index, &a.datei, &machine, &preise)
                    .map_err(fehler)?;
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
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor statusline` aus; scheitert nie.
pub fn statusline() -> Result<i32, Fehler> {
    Ok(crate::statusline::ausfuehren())
}

fn kontingent_zeile_ausgeben(eintrag: &crate::kontingente::BackendKontingent, jetzt: u64) {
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

/// Fuehrt `kalnor report` aus.
pub fn report(args: ReportArgs) -> Result<i32, Fehler> {
    let preise = konfig::preise_geladen()?;
    if args.by_model || args.by.is_some() || args.period.is_some() || args.origin.is_some() {
        let zeitraum = crate::bericht::zeitraum(args.period.as_deref())?;
        let herkunft = crate::bericht::herkunft(args.origin.as_deref())?;
        let wurzel = konfig::daten_verzeichnis()?;
        let ledger = match SqliteLedger::oeffnen_nur_lesen(wurzel.join("ledger.sqlite")) {
            Ok(ledger) => Some(ledger),
            Err(kalnor_ledger::LedgerFehler::Fehlt { .. }) => None,
            Err(fehler) => return Err(fehler.into()),
        };
        let extern_konfig = crate::bericht::ExternKonfig::fuer(&wurzel);
        // Eine Kette zaehlt samt ihren Schrittlaeufen (parent_run_id).
        let menge = match (&ledger, args.run.as_deref()) {
            (Some(ledger), Some(run)) => Some(crate::kette::anzeige::mitglieder(ledger, run)),
            _ => None,
        };
        let bericht = crate::bericht::laden_fuer(
            ledger.as_ref(),
            &preise,
            zeitraum,
            menge.as_ref(),
            time::OffsetDateTime::now_utc(),
            herkunft,
            Some(&extern_konfig),
        )
        .map_err(Fehler::Bedienung)?;
        if args.json {
            println!("{}", serde_json::to_string(&bericht_json(&bericht)?)?);
        } else {
            if !bericht.by_model.is_empty() {
                match args.by.as_deref() {
                    Some("system") => {
                        print!(
                            "{}",
                            crate::bericht::text_tabelle_system(&bericht.by_backend)
                        );
                    }
                    Some("month") => {
                        print!("{}", crate::bericht::text_tabelle_monat(&bericht.by_month));
                    }
                    _ => print!("{}", crate::bericht::text_tabelle(&bericht.by_model)),
                }
                println!(
                    "Neu = Eingabe ungecacht + Cache geschrieben + Ausgabe; Cache gelesen steht separat."
                );
            }
            if bericht.by_model.is_empty() {
                println!("Kein Verbrauch im gewählten Zeitraum.");
            }
            if bericht
                .by_model
                .iter()
                .any(|zeile| zeile.origin == "external")
            {
                println!(
                    "Hinweis: Externe Zeilen (Claude Code, Codex außerhalb von Kalnor) zeigen Kosten nur als API-Gegenwert. Abo-Nutzung kostet pro Token nichts."
                );
            }
            for abdeckung in &bericht.coverage {
                println!("{}", crate::bericht::abdeckung_text(abdeckung));
            }
            if let Some(overlap) = &bericht.archive_overlap {
                println!(
                    "Archiv und Live-Erfassung überschneiden sich an {} Agent/UTC-Tagen. Archivanteile bleiben dort zur Vermeidung von Doppelzählung unberücksichtigt. Der Verbrauch kann unvollständig sein.{}",
                    crate::bericht::zahl_de(overlap.affected_agent_days as u64),
                    if overlap.local_host_known {
                        ""
                    } else {
                        " Lokaler Hostname unbekannt."
                    }
                );
            }
            if let Some(import) = &bericht.external_import {
                if let Some(fehler) = &import.error {
                    println!(
                        "Import externer Sitzungen: Fehler: {}",
                        crate::terminal::terminal_sicher_zeile(fehler)
                    );
                } else if !import.complete {
                    println!(
                        "Import externer Sitzungen unvollständig ({} von {} Dateien, Frist erreicht); der nächste Aufruf liest nach.",
                        import.total_files.saturating_sub(import.pending_files),
                        import.total_files
                    );
                }
            }
        }
        return Ok(0);
    }
    let daten = daten_nur_lesen()?;
    let von = args.von.as_deref().map(konfig::parse_ts).transpose()?;
    let bis = args.bis.as_deref().map(konfig::parse_ts).transpose()?;

    let mut projektionen = Vec::new();
    let mut gemeldet_je_lauf = Vec::new();
    // Eine Kette zaehlt samt ihren Schrittlaeufen (parent_run_id).
    let menge = args
        .run
        .as_deref()
        .map(|run| crate::kette::anzeige::mitglieder(daten.ledger.as_ref(), run));
    // Eine Kette erkennt man am Backend `chain`, nicht an der Zahl ihrer Kindlaeufe.
    let ist_kette_bericht = args.run.as_deref().is_some_and(|run| {
        RunId::parse(run)
            .ok()
            .and_then(|id| daten.ledger.ereignisse(&id).ok())
            .is_some_and(|e| crate::kette::anzeige::ist_kette(&e))
    });
    for run_id in &daten.ledger.lauf_ids()? {
        if let Some(menge) = &menge
            && !menge.contains(run_id.as_str())
        {
            continue;
        }
        let ereignisse = daten.ledger.ereignisse(run_id)?;
        if ereignisse.is_empty() {
            continue;
        }
        if !liegt_im_zeitraum(&ereignisse, von, bis)? {
            continue;
        }
        gemeldet_je_lauf.push(gemeldete_laufkosten(&ereignisse));
        projektionen.push(projiziere(
            &ereignisse,
            Quelle::Live,
            billing_modus(&ereignisse),
            &preise,
            &BillingEingaben::default(),
        ));
    }
    let gemeldet_gesamt = feld_summe(&gemeldet_je_lauf);

    if args.json {
        if args.run.is_some() && projektionen.len() == 1 && !ist_kette_bericht {
            let projektion = &projektionen[0];
            let bericht = bericht_je_lauf(&projektion.requests, &projektion.billings);
            let ausgabe = LaufBerichtJson {
                bericht: &bericht,
                gemeldete_laufkosten: gemeldet_je_lauf[0],
            };
            println!("{}", serde_json::to_string(&bericht_json(&ausgabe)?)?);
        } else {
            let bericht = bericht_zeitraum(&projektionen);
            let ausgabe = ZeitraumBerichtJson {
                bericht: &bericht,
                gemeldete_laufkosten: gemeldet_gesamt,
            };
            println!("{}", serde_json::to_string(&bericht_json(&ausgabe)?)?);
        }
    } else if args.run.is_some() && projektionen.len() == 1 && !ist_kette_bericht {
        let projektion = &projektionen[0];
        let bericht = bericht_je_lauf(&projektion.requests, &projektion.billings);
        println!("run: {}", bericht.run_id);
        drucke_summen(
            &bericht.tokens,
            &bericht.kosten,
            &gemeldet_je_lauf[0],
            bericht.anzahl_requests,
            bericht.verworfen_duplikate,
        );
    } else {
        let bericht = bericht_zeitraum(&projektionen);
        println!("anzahl_laeufe: {}", bericht.anzahl_laeufe);
        drucke_summen(
            &bericht.tokens,
            &bericht.kosten,
            &gemeldet_gesamt,
            bericht.anzahl_requests,
            bericht.verworfen_duplikate,
        );
    }
    Ok(0)
}

/// Zielunterhaltung eines CLI-Aufrufs: Session, Basis und letzter Lauf.
struct UnterhaltungZiel {
    session_id: String,
    basis: PathBuf,
    ziel_run: RunId,
}

/// Sucht die vererbbare Sitzungs-Arbeitskopie entlang von `parent_run_id`.
/// Kettenkopien duerfen auch ueber aeltere Vorfahren nie vererbt werden.
#[must_use]
pub fn arbeitskopie_fuer_run_in_ledger(
    daten_wurzel: &Path,
    ledger: &SqliteLedger,
    run_id: &RunId,
    erwartete_basis: Option<&Path>,
) -> Option<(String, PathBuf)> {
    let erwartet_kanon =
        erwartete_basis.map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let mut besucht = std::collections::HashSet::new();
    let mut aktuell = Some(run_id.clone());
    let mut schritte = 0usize;
    while let Some(rid) = aktuell {
        if schritte >= 64 || !besucht.insert(rid.as_str().to_owned()) {
            break;
        }
        schritte += 1;
        let Ok(ereignisse) = ledger.ereignisse(&rid) else {
            break;
        };
        let gestartet = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        });
        if let Some(g) = gestartet
            && let Some(session) = g.arbeitskopie_schluessel()
            && kalnor_workcopy::session_id_gueltig(session)
            && let Wert::Bekannt(cwd) = &g.cwd
        {
            let basis = PathBuf::from(cwd);
            let basis_passt = match &erwartet_kanon {
                Some(erwartet) => {
                    let basis_kanon =
                        std::fs::canonicalize(&basis).unwrap_or_else(|_| basis.clone());
                    basis_kanon == *erwartet
                }
                None => true,
            };
            if basis_passt && Arbeitskopie::oeffnen(daten_wurzel, session, &basis).is_ok() {
                return Some((session.to_owned(), basis));
            }
        }
        aktuell = ereignisse
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => t.parent_run_id.as_deref(),
                _ => None,
            })
            .and_then(|parent| RunId::parse(parent).ok());
    }
    None
}

/// Loest einen Lauf auf den Arbeitskopie-Schluessel und den juengsten Lauf dieser
/// Unterhaltung auf. Der Schluessel folgt `LaufGestartet::arbeitskopie_schluessel`
/// ([`kalnor_protocol::ereignis::LaufGestartet::arbeitskopie_schluessel`]):
/// zuerst `workcopy_id`, sonst `session_id`.
fn unterhaltung_ziel(
    daten_wurzel: &Path,
    ledger: &SqliteLedger,
    eingabe: &str,
) -> Result<UnterhaltungZiel, Fehler> {
    let run_id = parse_run_id(eingabe)?;
    let (schluessel, cwd) = run_started_mit_basis(ledger, &run_id)?;
    let mut basis = match &cwd {
        Wert::Bekannt(cwd) => PathBuf::from(cwd),
        _ => {
            return Err(Fehler::Bedienung(format!(
                "changes/apply/discard: Lauf {run_id} hat kein bekanntes Arbeitsverzeichnis"
            )));
        }
    };
    let session_id = match schluessel {
        Some(s) if Arbeitskopie::oeffnen(daten_wurzel, &s, &basis).is_ok() => s,
        opt => {
            if let Some((gefunden_id, gefunden_basis)) =
                arbeitskopie_fuer_run_in_ledger(daten_wurzel, ledger, &run_id, Some(&basis))
            {
                basis = gefunden_basis;
                gefunden_id
            } else {
                opt.ok_or_else(|| {
                    Fehler::Bedienung(format!(
                        "changes/apply/discard: Lauf {run_id} hat keine gültige Session-ID"
                    ))
                })?
            }
        }
    };
    let mut ziel = run_id.clone();
    let mut ziel_ts: Option<OffsetDateTime> = ledger
        .ereignisse(&run_id)?
        .first()
        .and_then(|ereignis| konfig::parse_ts(&ereignis.ts).ok());
    for lauf in ledger.lauf_ids()? {
        let ereignisse = ledger.ereignisse(&lauf)?;
        let Some(gestartet) = ereignisse
            .iter()
            .find_map(|ereignis| match &ereignis.payload {
                Payload::RunStarted(gestartet) => Some(gestartet),
                _ => None,
            })
        else {
            continue;
        };
        if gestartet.arbeitskopie_schluessel() != Some(session_id.as_str()) {
            continue;
        }
        let ts = ereignisse
            .first()
            .and_then(|ereignis| konfig::parse_ts(&ereignis.ts).ok());
        if ziel_ts.is_none() || ts.is_some_and(|ts| ziel_ts.is_some_and(|ziel| ts > ziel)) {
            ziel_ts = ts.or(ziel_ts);
            ziel = lauf;
        }
    }
    Ok(UnterhaltungZiel {
        session_id,
        basis,
        ziel_run: ziel,
    })
}

/// Liefert `(Schluessel der Arbeitskopie, cwd)` aus `run_started` eines Laufs.
fn run_started_mit_basis(
    ledger: &SqliteLedger,
    run_id: &RunId,
) -> Result<(Option<String>, Wert<String>), Fehler> {
    let ereignisse = ledger.ereignisse(run_id)?;
    let gestartet = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
        .ok_or_else(|| Fehler::Bedienung(format!("Lauf {run_id} hat kein run_started-Ereignis")))?;
    Ok((
        gestartet.arbeitskopie_schluessel().map(str::to_owned),
        gestartet.cwd.clone(),
    ))
}

/// Oeffnet die Arbeitskopie einer Unterhaltung ohne Sperre.
fn arbeitskopie_oeffnen(daten: &Daten, ziel: &UnterhaltungZiel) -> Result<Arbeitskopie, Fehler> {
    Arbeitskopie::oeffnen(&daten.wurzel, &ziel.session_id, &ziel.basis).map_err(Fehler::from)
}

/// Fuehrt `kalnor changes` aus.
pub fn aenderungen(args: AenderungenArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let ziel = unterhaltung_ziel(&daten.wurzel, daten.ledger.as_ref(), &args.run)?;
    let ak = match Arbeitskopie::oeffnen(&daten.wurzel, &ziel.session_id, &ziel.basis) {
        Ok(ak) => ak,
        Err(ArbeitskopieFehler::Fehlt(_)) => {
            if args.json {
                println!("{}", json!({"working_copy": false}));
            } else {
                eprintln!("keine Arbeitskopie für Lauf {}", args.run);
            }
            return Ok(1);
        }
        Err(fehler) => return Err(Fehler::from(fehler)),
    };

    if let Some(pfad) = &args.diff {
        let diff = ak.datei_diff(pfad)?;
        println!("{}", serde_json::to_string(&diff)?);
        return Ok(0);
    }

    let aenderungen = ak.aenderungen()?;
    if args.json {
        let eintraege: Vec<serde_json::Value> = aenderungen
            .eintraege
            .iter()
            .map(|eintrag| {
                json!({
                    "path": eintrag.pfad,
                    "kind": art_name(eintrag.art),
                    "type": typ_name(eintrag.typ),
                    "size": eintrag.groesse,
                    "permissions": eintrag.rechte,
                    "ignored": eintrag.ignoriert,
                    "blocked": eintrag.gesperrt_grund.clone(),
                    "conflict": eintrag.konflikt,
                })
            })
            .collect();
        let zusammenfassung = aenderungen.zusammenfassung;
        println!(
            "{}",
            serde_json::to_string(&json!({
                "working_copy": true,
                "state_hash": aenderungen.stand,
                "base_display": ziel.basis.display().to_string(),
                "entries": eintraege,
                "summary": {
                    "new": zusammenfassung.neu,
                    "changed": zusammenfassung.geaendert,
                    "deleted": zusammenfassung.geloescht,
                    "ignored": zusammenfassung.ignoriert,
                    "blocked": zusammenfassung.gesperrt,
                    "conflicts": zusammenfassung.konflikte,
                },
                "truncated": aenderungen.abgeschnitten,
            }))?
        );
    } else {
        print!(
            "{}",
            aenderungen_text(&aenderungen, &ziel.basis.display().to_string())
        );
    }
    Ok(0)
}

/// Lesbare Art-Bezeichnung fuer die Textausgabe (mit Umlauten, im Gegensatz
/// zu den ASCII-Werten der JSON-Ausgabe).
fn art_anzeige(art: kalnor_workcopy::Art) -> &'static str {
    match art {
        kalnor_workcopy::Art::Neu => "neu",
        kalnor_workcopy::Art::Geaendert => "geändert",
        kalnor_workcopy::Art::Geloescht => "gelöscht",
    }
}

/// Baut die Textausgabe von `kalnor changes`: Kopfzeile mit den Zahlen
/// der Zusammenfassung, hoechstens 20 Eintraege und bei mehr eine Summenzeile.
fn aenderungen_text(aenderungen: &Aenderungen, basis_anzeige: &str) -> String {
    let zusammenfassung = aenderungen.zusammenfassung;
    let mut zeilen = vec![
        "arbeitskopie: true".to_owned(),
        format!(
            "basis: {}",
            crate::terminal::terminal_sicher_zeile(basis_anzeige)
        ),
        format!(
            "neu: {}  geändert: {}  gelöscht: {}  ignoriert: {}  gesperrt: {}",
            zusammenfassung.neu,
            zusammenfassung.geaendert,
            zusammenfassung.geloescht,
            zusammenfassung.ignoriert,
            zusammenfassung.gesperrt,
        ),
    ];
    let sichtbar = aenderungen.eintraege.len().min(20);
    for eintrag in &aenderungen.eintraege[..sichtbar] {
        zeilen.push(format!(
            "{} {} {} {} bytes{}{}",
            crate::terminal::terminal_sicher_zeile(&eintrag.pfad),
            art_anzeige(eintrag.art),
            typ_name(eintrag.typ),
            eintrag.groesse,
            if eintrag.ignoriert { " ignoriert" } else { "" },
            if eintrag.gesperrt {
                format!(
                    " gesperrt ({})",
                    crate::terminal::terminal_sicher_zeile(
                        eintrag.gesperrt_grund.as_deref().unwrap_or("")
                    )
                )
            } else {
                String::new()
            }
        ));
    }
    if aenderungen.eintraege.len() > 20 {
        let rest = &aenderungen.eintraege[20..];
        let ignoriert = rest.iter().filter(|eintrag| eintrag.ignoriert).count();
        zeilen.push(format!(
            "… und {} weitere, davon {} ignoriert",
            rest.len(),
            ignoriert
        ));
    }
    zeilen
        .into_iter()
        .map(|zeile| format!("{}\n", crate::terminal::terminal_sicher(&zeile)))
        .collect()
}

fn baue_auswahl(
    dateien: &[String],
    hunks: &[String],
) -> Result<Option<kalnor_workcopy::UebernahmeAuswahl>, Fehler> {
    if dateien.is_empty() && hunks.is_empty() {
        return Ok(None);
    }
    let mut hunk_karte: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for angabe in hunks {
        let Some((pfad, index_text)) = angabe.rsplit_once(':') else {
            return Err(Fehler::Bedienung(format!(
                "ungültige --hunk-Angabe (erwartet <pfad>:<index>): {angabe}"
            )));
        };
        if pfad.is_empty() {
            return Err(Fehler::Bedienung(format!(
                "ungültige --hunk-Angabe (Pfad fehlt): {angabe}"
            )));
        }
        let index: usize = index_text.parse().map_err(|_| {
            Fehler::Bedienung(format!(
                "ungültiger Hunk-Index in --hunk (erwartet Ganzzahl >= 0): {angabe}"
            ))
        })?;
        hunk_karte.entry(pfad.to_owned()).or_default().push(index);
    }
    Ok(Some(kalnor_workcopy::UebernahmeAuswahl {
        dateien: dateien.to_vec(),
        hunks: hunk_karte,
    }))
}

fn ungueltige_auswahl_ausgabe(json: bool, meldung: &str) -> Result<i32, Fehler> {
    if json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "error": "invalid_selection",
                "message": meldung,
            }))?
        );
    } else {
        schreibe_stderr(meldung);
    }
    Ok(2)
}

/// Fuehrt `kalnor apply` aus.
pub fn uebernehmen(args: UebernehmenArgs) -> Result<i32, Fehler> {
    let auswahl = match baue_auswahl(&args.dateien, &args.hunks) {
        Ok(auswahl) => auswahl,
        Err(Fehler::Bedienung(meldung)) => {
            return ungueltige_auswahl_ausgabe(args.json, &meldung);
        }
        Err(fehler) => return Err(fehler),
    };
    let daten = daten_oeffnen()?;
    let ziel = unterhaltung_ziel(&daten.wurzel, daten.ledger.as_ref(), &args.run)?;
    // Geteilte Sperre fuer die Dauer der Mutation; unter ihr wird die Reservierung geprueft.
    let _nutzung =
        match crate::kette::reservierung::nutzung_beginnen(&daten.wurzel, &ziel.basis, None) {
            Ok(wache) => wache,
            Err(fehler) => {
                if args.json {
                    println!(
                        "{}",
                        json!({"error": "chain_reserved", "message": fehler.to_string()})
                    );
                } else {
                    // Die Reservierung nennt den Projektordner (Dateiname, Fremdtext).
                    schreibe_stderr(&fehler.to_string());
                }
                return Ok(5);
            }
        };
    let mut ak = arbeitskopie_oeffnen(&daten, &ziel)?;
    if args.rueckgaengig {
        return rueckgaengig_ausgabe(args.json, ak.uebernahme_rueckgaengig());
    }
    let ergebnis = match (&auswahl, args.stand.as_deref()) {
        (Some(auswahl), stand) => ak.uebernehmen_auswahl(args.trotz_konflikt, stand, auswahl),
        (None, Some(stand)) => ak.uebernehmen_mit_stand(args.trotz_konflikt, stand),
        (None, None) => ak.uebernehmen(args.trotz_konflikt),
    };
    match ergebnis {
        Ok(bericht) => {
            daten.ledger.anhaengen(
                &ziel.ziel_run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: konfig::jetzt_ts(),
                    actor_id: "cli".to_owned(),
                    payload: Payload::ChangesApplied(kalnor_protocol::AenderungenAngewandt {
                        session_id: ziel.session_id.clone(),
                        files_new: bericht.neu as u64,
                        files_changed: bericht.geaendert as u64,
                        files_deleted: bericht.geloescht as u64,
                        bytes: bericht.bytes,
                        conflicts_overridden: bericht.konflikte_ueberschrieben as u64,
                        entries: Some(
                            bericht
                                .eintraege
                                .iter()
                                .take(crate::ergebnisse::MAX_EREIGNIS_DATEIEN)
                                .map(|datei| kalnor_protocol::DateiEintrag {
                                    path: datei.pfad.clone(),
                                    kind: art_name(datei.art).to_owned(),
                                    size: datei.groesse,
                                })
                                .collect(),
                        ),
                        partial: bericht.teilweise.then_some(true),
                    }),
                },
            )?;
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "new": bericht.neu,
                        "changed": bericht.geaendert,
                        "deleted": bericht.geloescht,
                        "bytes": bericht.bytes,
                        "skipped_blocked": bericht.gesperrt_uebersprungen,
                        "skipped_ignored": bericht.ignoriert_uebersprungen,
                        "conflicts_overridden": bericht.konflikte_ueberschrieben,
                        "target": ziel.basis.display().to_string(),
                        "undo_available": bericht.rueckgaengig_moeglich,
                        "undo_reason": bericht.rueckgaengig_grund,
                        "partial": bericht.teilweise,
                        "remaining": bericht.verbleibend,
                    }))?
                );
            } else if bericht.teilweise {
                println!(
                    "teilweise übernommen: {} neu, {} geändert, {} gelöscht, {} bytes ({} offen) -> {}",
                    bericht.neu,
                    bericht.geaendert,
                    bericht.geloescht,
                    bericht.bytes,
                    bericht.verbleibend,
                    crate::terminal::terminal_sicher_zeile(&ziel.basis.display().to_string())
                );
            } else {
                println!(
                    "übernommen: {} neu, {} geändert, {} gelöscht, {} bytes -> {}",
                    bericht.neu,
                    bericht.geaendert,
                    bericht.geloescht,
                    bericht.bytes,
                    crate::terminal::terminal_sicher_zeile(&ziel.basis.display().to_string())
                );
            }
            Ok(0)
        }
        Err(ArbeitskopieFehler::Bedienung(meldung)) => {
            ungueltige_auswahl_ausgabe(args.json, &meldung)
        }
        Err(ArbeitskopieFehler::StandAbweichend) => {
            eprintln!("Änderungen haben sich geändert");
            Ok(6)
        }
        Err(ArbeitskopieFehler::Gesperrt) => {
            if args.json {
                println!("{}", json!({"error": "working_copy_locked"}));
            } else {
                eprintln!("Arbeitskopie ist durch einen laufenden Lauf gesperrt");
            }
            Ok(5)
        }
        Err(ArbeitskopieFehler::Konflikte(pfade)) => {
            if args.json {
                println!("{}", serde_json::to_string(&json!({"conflicts": pfade}))?);
            } else {
                eprintln!(
                    "unbestätigte Konflikte: {}",
                    pfade
                        .iter()
                        .map(|pfad| crate::terminal::terminal_sicher_zeile(pfad).into_owned())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Ok(4)
        }
        Err(fehler) => Err(Fehler::from(fehler)),
    }
}

/// Fuehrt `kalnor discard` aus.
pub fn verwerfen(args: VerwerfenArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let ziel = unterhaltung_ziel(&daten.wurzel, daten.ledger.as_ref(), &args.run)?;
    // Geteilte Sperre fuer die Dauer der Mutation; unter ihr wird die Reservierung geprueft.
    let _nutzung =
        match crate::kette::reservierung::nutzung_beginnen(&daten.wurzel, &ziel.basis, None) {
            Ok(wache) => wache,
            Err(fehler) => {
                if args.json {
                    println!(
                        "{}",
                        json!({"error": "chain_reserved", "message": fehler.to_string()})
                    );
                } else {
                    // Die Reservierung nennt den Projektordner (Dateiname, Fremdtext).
                    schreibe_stderr(&fehler.to_string());
                }
                return Ok(5);
            }
        };
    let ak = arbeitskopie_oeffnen(&daten, &ziel)?;
    if args.rueckgaengig {
        let ergebnis =
            ak.verwerfen_rueckgaengig()
                .map(|anzahl| kalnor_workcopy::RueckgaengigBericht {
                    files: anzahl,
                    ..Default::default()
                });
        return rueckgaengig_ausgabe(args.json, ergebnis);
    }
    // Die Dateiliste muss vor dem Verwerfen ermittelt werden; ein Fehler dabei
    // verhindert das Verwerfen nicht (die Liste fehlt dann im Ereignis).
    let verworfen_liste = ak.aenderungen().ok().map(|aenderungen| {
        aenderungen
            .eintraege
            .iter()
            .filter(|eintrag| !eintrag.ignoriert && eintrag.typ == kalnor_workcopy::Typ::Datei)
            .take(crate::ergebnisse::MAX_EREIGNIS_DATEIEN)
            .map(|eintrag| kalnor_protocol::DateiEintrag {
                path: eintrag.pfad.clone(),
                kind: art_name(eintrag.art).to_owned(),
                size: eintrag.groesse,
            })
            .collect::<Vec<_>>()
    });
    match ak.verwerfen() {
        Ok(anzahl) => {
            daten.ledger.anhaengen(
                &ziel.ziel_run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: konfig::jetzt_ts(),
                    actor_id: "cli".to_owned(),
                    payload: Payload::ChangesDiscarded(kalnor_protocol::AenderungenVerworfen {
                        session_id: ziel.session_id.clone(),
                        files: anzahl as u64,
                        entries: verworfen_liste,
                    }),
                },
            )?;
            if args.json {
                println!("{}", json!({"discarded": anzahl}));
            } else {
                println!("verworfen: {anzahl}");
            }
            Ok(0)
        }
        Err(ArbeitskopieFehler::Gesperrt) => {
            if args.json {
                println!("{}", json!({"error": "working_copy_locked"}));
            } else {
                eprintln!("Arbeitskopie ist durch einen laufenden Lauf gesperrt");
            }
            Ok(5)
        }
        Err(fehler) => Err(Fehler::from(fehler)),
    }
}

/// Sucht den aktiven Git-Worktree eines Laufs (ueber `session_id`, vorlaeufige `sess_<hex>`
/// oder entlang von `parent_run_id` rueckwaerts durch die Unterhaltung).
#[must_use]
pub fn worktree_fuer_run_in_ledger(
    daten_wurzel: &Path,
    ledger: &SqliteLedger,
    run_id: &RunId,
) -> Option<GitWorktree> {
    let mut besucht = std::collections::HashSet::new();
    let mut aktuell = Some(run_id.clone());
    let mut schritte = 0usize;
    while let Some(rid) = aktuell {
        if schritte >= 64 || !besucht.insert(rid.as_str().to_owned()) {
            break;
        }
        schritte += 1;
        let Ok(ereignisse) = ledger.ereignisse(&rid) else {
            break;
        };
        let gestartet = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        });
        let basis_opt = gestartet.and_then(|g| g.cwd.bekannt()).map(PathBuf::from);
        if let Some(session) = gestartet.and_then(|g| g.arbeitskopie_schluessel())
            && let Ok(wt) = GitWorktree::oeffnen(daten_wurzel, session, basis_opt.as_deref())
        {
            return Some(wt);
        }
        let vorlaeufig = format!("sess_{}", rid.as_str().trim_start_matches("run_"));
        if let Ok(wt) = GitWorktree::oeffnen(daten_wurzel, &vorlaeufig, basis_opt.as_deref()) {
            return Some(wt);
        }
        aktuell = ereignisse
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => t.parent_run_id.as_deref(),
                _ => None,
            })
            .and_then(|parent| RunId::parse(parent).ok());
    }
    None
}

fn worktree_fehlt_ausgabe(json: bool, run: &str) -> i32 {
    if json {
        println!(
            "{}",
            json!({"error": format!("Kein Git-Worktree für Lauf {run}"), "reason": "not_found"})
        );
    } else {
        eprintln!("Kein Git-Worktree für Lauf {run}");
    }
    2
}

/// Fuehrt `kalnor worktree status|merge|discard` aus.
pub fn worktree(args: WorktreeArgs) -> Result<i32, Fehler> {
    match args.befehl {
        WorktreeBefehl::Status(a) => {
            let daten = daten_nur_lesen()?;
            let run_id = parse_run_id(&a.run)?;
            let Some(wt) =
                worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), &run_id)
            else {
                return Ok(worktree_fehlt_ausgabe(a.json, &a.run));
            };
            let st = wt.status()?;
            if a.json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                println!(
                    "Branch: {} (Basis: {}, +{} Commits, {} uncommittet, Pfad: {})",
                    st.branch,
                    st.target_branch.as_deref().unwrap_or("-"),
                    st.commits_ahead,
                    st.dirty_files,
                    crate::terminal::terminal_sicher_zeile(&st.path)
                );
                for f in &st.files {
                    println!(
                        "  {} {}",
                        f.status,
                        crate::terminal::terminal_sicher_zeile(&f.path)
                    );
                }
            }
            Ok(0)
        }
        WorktreeBefehl::Merge(a) => {
            let daten = daten_oeffnen()?;
            let run_id = parse_run_id(&a.run)?;
            let Some(wt) =
                worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), &run_id)
            else {
                return Ok(worktree_fehlt_ausgabe(a.json, &a.run));
            };
            match wt.mergen(a.commit_dirty, a.behalten) {
                Ok(erg) => {
                    if a.json {
                        println!("{}", serde_json::to_string(&erg)?);
                    } else {
                        println!(
                            "übernommen: Branch {} -> {} ({})",
                            erg.branch,
                            erg.target_branch.as_deref().unwrap_or("HEAD"),
                            erg.strategy
                        );
                        if !erg.cleaned_up && !a.behalten {
                            println!(
                                "Worktree mit lokalen Dateien bleibt erhalten: {}",
                                wt.baum().display()
                            );
                        }
                    }
                    Ok(0)
                }
                Err(GitWorktreeFehler::Gesperrt) => {
                    if a.json {
                        println!(
                            "{}",
                            json!({"error": "Git-Worktree ist durch einen aktiven Lauf gesperrt", "reason": "run_active"})
                        );
                    } else {
                        eprintln!("Git-Worktree ist durch einen aktiven Lauf gesperrt");
                    }
                    Ok(5)
                }
                Err(GitWorktreeFehler::Konflikt(msg)) => {
                    if a.json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({"error": msg, "reason": "conflict"}))?
                        );
                    } else {
                        eprintln!("{msg}");
                    }
                    Ok(4)
                }
                Err(GitWorktreeFehler::Schmutzig(msg)) => {
                    if a.json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({"error": msg, "reason": "dirty"}))?
                        );
                    } else {
                        eprintln!("{msg}");
                    }
                    Ok(4)
                }
                Err(fehler) => Err(Fehler::from(fehler)),
            }
        }
        WorktreeBefehl::Discard(a) => {
            let daten = daten_oeffnen()?;
            let run_id = parse_run_id(&a.run)?;
            let Some(wt) =
                worktree_fuer_run_in_ledger(&daten.wurzel, daten.ledger.as_ref(), &run_id)
            else {
                return Ok(worktree_fehlt_ausgabe(a.json, &a.run));
            };
            let branch = wt.branch().to_owned();
            match wt.verwerfen() {
                Ok(()) => {
                    if a.json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({"discarded": true, "branch": branch}))?
                        );
                    } else {
                        println!("verworfen: Branch {branch}");
                    }
                    Ok(0)
                }
                Err(GitWorktreeFehler::Gesperrt) => {
                    if a.json {
                        println!(
                            "{}",
                            json!({"error": "Git-Worktree ist durch einen aktiven Lauf gesperrt", "reason": "run_active"})
                        );
                    } else {
                        eprintln!("Git-Worktree ist durch einen aktiven Lauf gesperrt");
                    }
                    Ok(5)
                }
                Err(fehler) => Err(Fehler::from(fehler)),
            }
        }
    }
}

/// Ausgabe und Exit-Code von `apply --undo` und `discard --undo`: 0 erledigt, 4 Dateien
/// seit der Uebernahme veraendert (nichts geaendert), 5 gesperrt, 7 nicht moeglich.
fn rueckgaengig_ausgabe(
    json: bool,
    ergebnis: Result<kalnor_workcopy::RueckgaengigBericht, ArbeitskopieFehler>,
) -> Result<i32, Fehler> {
    match ergebnis {
        Ok(bericht) => {
            if json {
                println!("{}", serde_json::to_string(&bericht)?);
            } else {
                println!("rückgängig gemacht: {} Dateien", bericht.files);
            }
            Ok(0)
        }
        Err(ArbeitskopieFehler::Gesperrt) => {
            if json {
                println!("{}", json!({"error": "working_copy_locked"}));
            } else {
                eprintln!("Arbeitskopie ist durch einen laufenden Lauf gesperrt");
            }
            Ok(5)
        }
        Err(ArbeitskopieFehler::RueckgaengigKonflikte(pfade)) => {
            if json {
                println!("{}", serde_json::to_string(&json!({"conflicts": pfade}))?);
            } else {
                eprintln!(
                    "Rückgängig nicht möglich, diese Dateien wurden seit der Übernahme verändert: {}",
                    pfade
                        .iter()
                        .map(|pfad| crate::terminal::terminal_sicher_zeile(pfad).into_owned())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Ok(4)
        }
        Err(ArbeitskopieFehler::KeinRueckgaengig(grund)) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({"error": "undo_unavailable", "message": grund}))?
                );
            } else {
                eprintln!("Rückgängig nicht möglich: {grund}");
            }
            Ok(7)
        }
        Err(fehler) => Err(Fehler::from(fehler)),
    }
}

fn art_name(art: kalnor_workcopy::Art) -> &'static str {
    match art {
        kalnor_workcopy::Art::Neu => "new",
        kalnor_workcopy::Art::Geaendert => "changed",
        kalnor_workcopy::Art::Geloescht => "deleted",
    }
}

fn typ_name(typ: kalnor_workcopy::Typ) -> &'static str {
    match typ {
        kalnor_workcopy::Typ::Datei => "file",
        kalnor_workcopy::Typ::Symlink => "symlink",
        kalnor_workcopy::Typ::Sonderdatei => "special",
        kalnor_workcopy::Typ::Ordner => "directory",
    }
}

/// Uebersetzt Berichtsfelder an der Schnittstelle, ohne Ledger-Formate zu aendern.
pub(crate) fn bericht_json(wert: &impl Serialize) -> Result<serde_json::Value, serde_json::Error> {
    fn englisch(wert: serde_json::Value) -> serde_json::Value {
        match wert {
            serde_json::Value::Object(felder) => serde_json::Value::Object(
                felder
                    .into_iter()
                    .map(|(name, wert)| {
                        let name = match name.as_str() {
                            "bekannt" => "known",
                            "unbekannt" => "unknown",
                            "anzahl_requests" => "request_count",
                            "anzahl_laeufe" => "run_count",
                            "verworfen_duplikate" => "duplicates_discarded",
                            "kosten" => "cost",
                            "dauer_ms" => "duration_ms",
                            "tokens_pro_sekunde" => "tokens_per_s",
                            "gemeldete_laufkosten" => "reported_run_cost",
                            _ => &name,
                        }
                        .to_owned();
                        (name, englisch(wert))
                    })
                    .collect(),
            ),
            serde_json::Value::Array(werte) => {
                serde_json::Value::Array(werte.into_iter().map(englisch).collect())
            }
            wert => wert,
        }
    }
    serde_json::to_value(wert).map(englisch)
}

/// JSON-Huelle fuer den Laufbericht mit den gemeldeten Laufkosten.
#[derive(Serialize)]
struct LaufBerichtJson<'a> {
    #[serde(flatten)]
    bericht: &'a LaufBericht,
    gemeldete_laufkosten: FeldSumme,
}

/// JSON-Huelle fuer den Zeitraum-Bericht mit den gemeldeten Laufkosten.
#[derive(Serialize)]
struct ZeitraumBerichtJson<'a> {
    #[serde(flatten)]
    bericht: &'a ZeitraumBericht,
    gemeldete_laufkosten: FeldSumme,
}

// ---------- Helfer ----------

/// Bestimmt den Abrechnungsmodus eines Laufs aus dem `run_started`-Backend.
pub(crate) use crate::bericht::billing_modus;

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

/// Anzahl offener, uebernehmbarer Aenderungen in der Arbeitskopie eines Laufs.
pub(crate) fn offene_aenderungen_anzahl(daten: &Daten, run_id: &RunId) -> usize {
    let Ok(ereignisse) = daten.ledger.ereignisse(run_id) else {
        return 0;
    };
    let Some(gestartet) = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
    else {
        return 0;
    };
    let (Some(session), Wert::Bekannt(cwd)) = (gestartet.arbeitskopie_schluessel(), &gestartet.cwd)
    else {
        return 0;
    };
    let Ok(ak) = Arbeitskopie::oeffnen(&daten.wurzel, session, Path::new(cwd)) else {
        return 0;
    };
    let Ok(aenderungen) = ak.aenderungen() else {
        return 0;
    };
    aenderungen
        .eintraege
        .iter()
        .filter(|eintrag| !eintrag.gesperrt && !eintrag.ignoriert)
        .count()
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
fn schreibe_arbeitskopie_hinweis(daten: &Daten, run_id: &RunId) {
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
fn zugriff_fuer_provider(stufe: Stufe) -> Zugriff {
    match stufe {
        Stufe::Kein => Zugriff::Kein,
        Stufe::Lesen => Zugriff::Lesen,
        Stufe::Schreiben => Zugriff::Schreiben,
        Stufe::Ausfuehren => Zugriff::Ausfuehren,
    }
}

/// Bestimmt die Zugriffsstufe fuer `task_submitted` (fuer alle Backends gleich).
fn zugriff_art(backend: Backend, args: &RunArgs) -> ZugriffArt {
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

/// Parst eine Lauf-ID oder meldet einen Bedienfehler.
fn parse_run_id(run: &str) -> Result<RunId, Fehler> {
    RunId::parse(run).map_err(|_| Fehler::Bedienung(format!("ungültige Lauf-ID: {run}")))
}

/// Prueft die Klasse eines Provider-Backends, bevor ein Seiteneffekt entsteht.
fn provider_klasse(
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
fn provider_schluessel_aus(profil: &AnbieterProfil, wert: Option<&str>) -> Result<String, Fehler> {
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

fn bild_anzahl_pruefen(anzahl: usize) -> Result<(), Fehler> {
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
fn pruefe_profilwerte(profil: &ClaudeProfil) -> Result<(), Fehler> {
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

/// Letzter `assistant_text` eines Laufs.
pub(crate) fn letzter_assistent_text(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse
        .iter()
        .rev()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::AssistantText(text) => Some(text.text.clone()),
            _ => None,
        })
}

/// Start eines Laufs als Text aus dem ersten Ereignis.
fn start_anzeige(ledger: &SqliteLedger, run_id: &RunId) -> String {
    start_zeitpunkt(ledger, run_id)
        .and_then(|wert| {
            wert.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "-".to_owned())
}

/// Start eines Laufs als Zeitpunkt aus dem ersten Ereignis.
fn start_zeitpunkt(ledger: &SqliteLedger, run_id: &RunId) -> Option<OffsetDateTime> {
    ledger
        .ereignisse(run_id)
        .ok()
        .and_then(|ereignisse| ereignisse.into_iter().next())
        .and_then(|ereignis| konfig::parse_ts(&ereignis.ts).ok())
}

/// Lease-Owner als Text.
fn lease_anzeige(lease: &Option<kalnor_ledger::Lease>) -> String {
    lease
        .as_ref()
        .map(|lease| lease.owner.clone())
        .unwrap_or_else(|| "-".to_owned())
}

/// Supervisor-PID aus der PID-Datei, falls vorhanden.
fn supervisor_pid_anzeige(pid_dir: &Path, run_id: &RunId) -> String {
    PidDatei::lesen(&pid_dir.join(run_id.as_str()))
        .map(|pid| pid.supervisor_pid.to_string())
        .unwrap_or_else(|_| "-".to_owned())
}

/// Prueft, ob der Zustand terminal ist.
pub(crate) fn ist_terminal_zustand(zustand: &str) -> bool {
    kalnor_protocol::lebenszyklus::Lebenszyklus::eingebettet()
        .is_ok_and(|tabelle| tabelle.terminal.iter().any(|ziel| ziel.as_str() == zustand))
}

/// Prueft, ob ein Ziel ein Aufloesungszustand ist.
fn ist_aufloesungszustand(zustand: &str) -> bool {
    matches!(
        zustand,
        "cancelled-by-operator" | "tombstoned" | "superseded"
    )
}

/// Fuehrt `runner::recover` aus und wartet bei Bedarf auf das Ende der Ueberlebenden.
fn recover_mit_warten(pfad: &Path, warten: bool) -> Result<RecoveryAktion, Fehler> {
    let frist = Instant::now() + RECOVER_FRIST;
    loop {
        let aktion = runner_recover(pfad)?;
        match aktion {
            RecoveryAktion::Ueberlebende { .. } if warten && Instant::now() < frist => {
                std::thread::sleep(Duration::from_millis(100));
            }
            andere => return Ok(andere),
        }
    }
}

/// Setzt nach einer Runner-Recovery den Laufzustand und liefert den neuen Zustand.
fn after_recover(
    ledger: &SqliteLedger,
    run_id: &RunId,
    aktion: RecoveryAktion,
    toter_owner: Option<&str>,
) -> Result<String, Fehler> {
    if matches!(
        aktion,
        RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden
    ) {
        let owner = konfig::lease_owner()?;
        let ablauf = Ablaeufe::neu(ledger);
        ablauf.recover(
            run_id,
            &owner,
            LEASE_MS,
            "cli",
            &konfig::jetzt_ts(),
            toter_owner,
        )?;
    }
    Ok(ledger.zustand(run_id)?.zustand)
}

/// Prueft, ob der Start eines Laufs im Zeitraum liegt.
fn liegt_im_zeitraum(
    ereignisse: &[Ereignis],
    von: Option<OffsetDateTime>,
    bis: Option<OffsetDateTime>,
) -> Result<bool, Fehler> {
    let Some(erstes) = ereignisse.first() else {
        return Ok(false);
    };
    let start = konfig::parse_ts(&erstes.ts)?;
    if let Some(von) = von
        && start < von
    {
        return Ok(false);
    }
    if let Some(bis) = bis
        && start > bis
    {
        return Ok(false);
    }
    Ok(true)
}

/// Rendert einen `Wert` als Text.
fn wert_text<T: Serialize>(wert: &Wert<T>) -> String {
    match wert {
        Wert::Bekannt(wert) => serde_json::to_string(wert).unwrap_or_else(|_| "?".to_owned()),
        Wert::Unbekannt => "unknown".to_owned(),
    }
}

/// Rendert einen Enum-Wert im Wire-Format statt als Rust-Debug.
fn serde_name<T: Serialize>(wert: &T) -> String {
    serde_json::to_value(wert)
        .ok()
        .and_then(|wert| wert.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Fehlerursache des letzten `run_finished` (contract 0.20.0), falls vorhanden.
pub(crate) fn letzte_fehlerursache(ereignisse: &[Ereignis]) -> Option<kalnor_protocol::LaufFehler> {
    ereignisse
        .iter()
        .rev()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => Some(beendet.failure.clone()),
            _ => None,
        })?
}

/// Extrahiert die vom Backend gemeldeten Laufkosten aus dem letzten
/// `run_finished`-Ereignis. `None` bedeutet, dass kein `result` mit
/// `total_cost_usd` vorlag.
pub(crate) fn gemeldete_laufkosten(ereignisse: &[Ereignis]) -> FeldSumme {
    for ereignis in ereignisse.iter().rev() {
        if let Payload::RunFinished(beendet) = &ereignis.payload {
            return match &beendet.reported_cost_micro_usd {
                Some(Wert::Bekannt(betrag)) => FeldSumme {
                    bekannt: *betrag,
                    unbekannt: 0,
                },
                Some(Wert::Unbekannt) => FeldSumme {
                    bekannt: 0,
                    unbekannt: 1,
                },
                None => FeldSumme::default(),
            };
        }
    }
    FeldSumme::default()
}

/// Summiert Feld-Summen sattigend.
pub(crate) fn feld_summe(teile: &[FeldSumme]) -> FeldSumme {
    let mut summe = FeldSumme::default();
    for teil in teile {
        summe.bekannt = summe.bekannt.saturating_add(teil.bekannt);
        summe.unbekannt = summe.unbekannt.saturating_add(teil.unbekannt);
    }
    summe
}

/// Kuerzt einen Text fuer die lesbare Ereigniszeile.
fn kuerzen(text: &str, max: usize) -> String {
    if text.len() <= max {
        text.to_owned()
    } else {
        format!("{}...", &text[..max.saturating_sub(3)])
    }
}

/// Lesbare Ereigniszeile.
fn ereignis_zeile(ereignis: &Ereignis) -> String {
    let (typ, kurz) = match &ereignis.payload {
        Payload::RoutingDecision(payload) => (
            "routing_decision",
            format!("chosen={}", payload.chosen.as_deref().unwrap_or("null")),
        ),
        Payload::TaskSubmitted(_) => ("task_submitted", "prompt=gespeichert".to_owned()),
        Payload::RunStarted(payload) => (
            "run_started",
            format!(
                "backend={} model={}",
                payload.backend,
                wert_text(&payload.model)
            ),
        ),
        Payload::AssistantText(payload) => (
            "assistant_text",
            format!("text={}", kuerzen(&payload.text, 80)),
        ),
        Payload::ToolCall(payload) => (
            "tool_call",
            format!("name={} call_id={}", payload.name, payload.call_id),
        ),
        Payload::ToolResult(payload) => (
            "tool_result",
            format!(
                "call_id={} is_error={}",
                payload.call_id,
                wert_text(&payload.is_error)
            ),
        ),
        Payload::Usage(payload) => (
            "usage",
            format!(
                "input={} output={} cost={}",
                wert_text(&payload.input_tokens),
                wert_text(&payload.output_tokens),
                wert_text(&payload.cost_micro_usd)
            ),
        ),
        Payload::RateLimit(payload) => (
            "rate_limit",
            format!(
                "status={} window={}",
                serde_name(&payload.status),
                wert_text(&payload.window)
            ),
        ),
        Payload::QuotaObserved(payload) => (
            "quota_observed",
            format!("backend={} source={}", payload.backend, payload.source),
        ),
        Payload::RunFinished(payload) => ("run_finished", {
            let basis = format!(
                "status={} detail={}",
                serde_name(&payload.status),
                wert_text(&payload.detail)
            );
            match &payload.failure {
                Some(f) => format!("{basis} class={}", f.class.name()),
                None => basis,
            }
        }),
        Payload::Unknown(payload) => (
            "unknown",
            format!("reason={} backend={}", payload.reason, payload.backend),
        ),
        Payload::RunResolved(payload) => (
            "run_resolved",
            format!(
                "state={} reason={}",
                serde_name(&payload.state),
                payload.reason
            ),
        ),
        Payload::ChangesApplied(payload) => (
            "changes_applied",
            format!(
                "session={} neu={} geaendert={} geloescht={} bytes={} konflikte={}",
                payload.session_id,
                payload.files_new,
                payload.files_changed,
                payload.files_deleted,
                payload.bytes,
                payload.conflicts_overridden
            ),
        ),
        Payload::ChangesDiscarded(payload) => (
            "changes_discarded",
            format!("session={} files={}", payload.session_id, payload.files),
        ),
        Payload::ApprovalRequested(payload) => (
            "approval_requested",
            format!(
                "approval={} server={} tool={}",
                payload.approval_id, payload.server, payload.tool
            ),
        ),
        Payload::ApprovalDecided(payload) => (
            "approval_decided",
            format!(
                "approval={} decision={} by={}",
                payload.approval_id,
                serde_name(&payload.decision),
                payload.decided_by
            ),
        ),
        Payload::ChainStarted(payload) => (
            "chain_started",
            format!(
                "class={} max_repairs={} workcopy={}",
                payload.class, payload.max_repairs, payload.workcopy_id
            ),
        ),
        Payload::ChainStepStarted(payload) => (
            "chain_step_started",
            format!(
                "step={} attempt={}",
                serde_name(&payload.step),
                payload.attempt
            ),
        ),
        Payload::ChainStepFinished(payload) => (
            "chain_step_finished",
            format!(
                "step={} attempt={} outcome={}",
                serde_name(&payload.step),
                payload.attempt,
                serde_name(&payload.outcome)
            ),
        ),
        Payload::ChainPlanAccepted(payload) => (
            "chain_plan_accepted",
            format!("plan_sha256={}", payload.plan_sha256),
        ),
        Payload::ChainPlanRejected(payload) => (
            "chain_plan_rejected",
            format!(
                "reason={}",
                payload.reason.chars().take(120).collect::<String>()
            ),
        ),
        Payload::CheckResult(payload) => (
            "check_result",
            format!(
                "label={} exit={} timed_out={}",
                payload.label,
                payload
                    .exit_code
                    .map_or_else(|| "-".to_owned(), |code| code.to_string()),
                payload.timed_out
            ),
        ),
        Payload::ReviewRecorded(payload) => (
            "review_recorded",
            format!(
                "verdict={}",
                payload
                    .review
                    .get("verdict")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?")
            ),
        ),
        Payload::ChainWait(payload) => (
            "chain_wait",
            format!(
                "step={} attempt={} backend={} class={} until={}",
                serde_name(&payload.step),
                payload.attempt,
                payload.backend,
                payload.class.name(),
                payload.until
            ),
        ),
        Payload::ChainStepReset(payload) => (
            "chain_step_reset",
            format!(
                "step={} attempt={} files={}",
                serde_name(&payload.step),
                payload.attempt,
                payload.files
            ),
        ),
        Payload::ChainReady(payload) => (
            "chain_ready",
            format!(
                "verdict={} repairs={} paths={}",
                serde_name(&payload.verdict),
                payload.repairs,
                payload.changed_paths.len()
            ),
        ),
    };
    format!("{} {} {} {}", ereignis.seq, ereignis.ts, typ, kurz)
}

/// Zeile einer Summe.
fn feld_zeile(name: &str, summe: &FeldSumme) -> String {
    format!(
        "{name}: bekannt {} unbekannt {}",
        summe.bekannt, summe.unbekannt
    )
}

/// Druckt die gemeinsamen Summen eines Berichts.
fn drucke_summen(
    tokens: &TokenSummen,
    kosten: &KostenSummen,
    gemeldete_laufkosten: &FeldSumme,
    anzahl_requests: u64,
    duplikate: u64,
) {
    println!("tokens:");
    println!("  {}", feld_zeile("input_uncached", &tokens.input_uncached));
    println!("  {}", feld_zeile("cache_read", &tokens.cache_read));
    println!("  {}", feld_zeile("cache_write", &tokens.cache_write));
    println!("  {}", feld_zeile("output", &tokens.output));
    println!("  {}", feld_zeile("reasoning", &tokens.reasoning));
    println!("kosten:");
    println!("  {}", feld_zeile("reported", &kosten.reported));
    println!("  {}", feld_zeile("computed", &kosten.computed));
    println!("  {}", feld_zeile("billed", &kosten.billed));
    println!(
        "{}",
        feld_zeile("gemeldete_laufkosten", gemeldete_laufkosten)
    );
    println!("anzahl_requests: {anzahl_requests}");
    println!("verworfene_duplikate: {duplikate}");
}

/// Entscheidet eine Freigabe (`kalnor approve`). Dieselbe Kernfunktion
/// nutzt die Arbeitsflaeche.
pub fn approve(args: ApproveArgs) -> Result<i32, Fehler> {
    let run_id = parse_run_id(&args.run)?;
    let entscheidung = if args.allow {
        kalnor_protocol::FreigabeEntscheidung::Allow
    } else {
        kalnor_protocol::FreigabeEntscheidung::Deny
    };
    let daten = konfig::daten_verzeichnis()?;
    kalnor_provider::freigabe::entscheiden(&daten, &run_id, &args.approval, entscheidung, "cli")
        .map_err(|fehler| Fehler::Bedienung(format!("approve: {fehler}")))?;
    let wort = if args.allow { "allow" } else { "deny" };
    if args.json {
        schreibe_stdout(
            &json!({"run_id": run_id.as_str(), "approval_id": args.approval, "decision": wort})
                .to_string(),
        );
    } else if args.allow {
        schreibe_stdout("Freigabe erlaubt");
    } else {
        schreibe_stdout("Freigabe abgelehnt");
    }
    Ok(0)
}

// ---------- Ergebnisse: files, export, open ----------

impl From<ErgebnisFehler> for Fehler {
    fn from(fehler: ErgebnisFehler) -> Self {
        match fehler {
            ErgebnisFehler::Intern(grund) => Fehler::Io(std::io::Error::other(grund)),
            anderer => Fehler::Bedienung(anderer.to_string()),
        }
    }
}

/// Das `cwd` eines Laufs gilt in der CLI so, wie es im Ledger steht.
fn cwd_unveraendert(cwd: &str) -> Result<PathBuf, String> {
    Ok(PathBuf::from(cwd))
}

fn menschenlesbar(groesse: u64) -> String {
    if groesse >= 1024 * 1024 {
        format!("{:.1} MiB", groesse as f64 / (1024.0 * 1024.0))
    } else if groesse >= 1024 {
        format!("{:.1} KiB", groesse as f64 / 1024.0)
    } else {
        format!("{groesse} B")
    }
}

/// Fuehrt `kalnor files` aus.
pub fn dateien(args: FilesArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    let liste = ergebnisse::liste(
        daten.ledger.as_ref(),
        &daten.wurzel,
        &run_id,
        &cwd_unveraendert,
    )?;
    if args.json {
        println!("{}", serde_json::to_string(&liste)?);
        return Ok(0);
    }
    println!(
        "Projektordner: {}",
        crate::terminal::terminal_sicher_zeile(&liste.base)
    );
    if liste.files.is_empty() {
        println!("Keine Ergebnisdateien. Mit Lesezugriff (--access read) entstehen keine Dateien.");
        return Ok(0);
    }
    for datei in &liste.files {
        let zustand = match (datei.state.as_str(), datei.in_project) {
            ("open", _) => "offen (Arbeitskopie)",
            ("applied", true) => "übernommen",
            ("applied", false) => "übernommen, nicht mehr vorhanden",
            ("discarded", _) => "verworfen",
            (_, true) => "im Projektordner",
            _ => "unbekannt",
        };
        let art = match datei.kind.as_str() {
            "new" => "neu",
            "deleted" => "gelöscht",
            _ => "geändert",
        };
        println!(
            "{zustand:<32} {art:<9} {:>9}  {}",
            menschenlesbar(datei.size),
            crate::terminal::terminal_sicher_zeile(&datei.abs_path)
        );
    }
    if liste.open > 0 {
        println!(
            "{} Datei(en) liegen nur in der Arbeitskopie; `kalnor apply {}` speichert sie im Projektordner.",
            liste.open, args.run
        );
    }
    Ok(0)
}

/// Fuehrt `kalnor export` aus.
pub fn exportieren(args: ExportArgs) -> Result<i32, Fehler> {
    if args.zip.is_none()
        && args.answer.is_none()
        && args.code_blocks.is_none()
        && args.file.is_none()
    {
        return Err(Fehler::Bedienung(
            "export: --zip, --file, --answer oder --code-blocks angeben".to_owned(),
        ));
    }
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    if let (Some(datei), Some(ziel)) = (&args.file, &args.to) {
        let bytes = ergebnisse::datei_lesen(
            daten.ledger.as_ref(),
            &daten.wurzel,
            &run_id,
            &cwd_unveraendert,
            datei,
        )?;
        std::fs::write(ziel, &bytes)?;
        println!(
            "Datei geschrieben: {} ({})",
            ziel.display(),
            menschenlesbar(bytes.len() as u64)
        );
    }
    if let Some(ziel) = &args.zip {
        let zip = ergebnisse::zip_bauen(
            daten.ledger.as_ref(),
            &daten.wurzel,
            &run_id,
            &cwd_unveraendert,
        )?;
        std::fs::write(ziel, &zip)?;
        println!(
            "ZIP geschrieben: {} ({})",
            ziel.display(),
            menschenlesbar(zip.len() as u64)
        );
    }
    if let Some(ziel) = &args.answer {
        let text = ergebnisse::antwort_markdown(daten.ledger.as_ref(), &run_id)?;
        std::fs::write(ziel, text)?;
        println!("Antwort geschrieben: {}", ziel.display());
    }
    if let Some(ordner) = &args.code_blocks {
        let bloecke = ergebnisse::code_bloecke(daten.ledger.as_ref(), &run_id)?;
        std::fs::create_dir_all(ordner)?;
        for block in &bloecke {
            std::fs::write(ordner.join(&block.name), &block.inhalt)?;
            println!(
                "Codeblock geschrieben: {}",
                crate::terminal::terminal_sicher_zeile(
                    &ordner.join(&block.name).display().to_string()
                )
            );
        }
        if bloecke.is_empty() {
            println!("Die Antwort enthält keine Codeblöcke.");
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor open` aus.
pub fn ordner_oeffnen(args: OpenArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    let liste = ergebnisse::liste(
        daten.ledger.as_ref(),
        &daten.wurzel,
        &run_id,
        &cwd_unveraendert,
    )?;
    ergebnisse::ordner_oeffnen(Path::new(&liste.base))?;
    println!(
        "Geöffnet: {}",
        crate::terminal::terminal_sicher_zeile(&liste.base)
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::{PidDatei, RunId, entferne_pid_datei, stdout_text, strom_entscheidung};

    /// Flag vor Umgebung vor Voreinstellung des Anbieters.
    #[test]
    fn kettenschritte_streamen_nie() {
        for flag in [None, Some("on"), Some("always"), Some("auto")] {
            assert!(!strom_entscheidung(flag, true, Some("1"), true));
        }
    }

    #[test]
    fn strom_entscheidung_rangfolge() {
        for (flag, umgebung, standard, soll) in [
            (None, None, true, true),
            (None, None, false, false),
            (Some("auto"), None, false, false),
            (Some("on"), Some("0"), false, true),
            (Some("always"), None, false, true),
            (Some("off"), Some("1"), true, false),
            (Some("never"), None, true, false),
            (None, Some("0"), true, false),
            (Some("auto"), Some("off"), true, false),
            (None, Some("1"), false, true),
            (None, Some("vielleicht"), true, true),
        ] {
            assert_eq!(
                strom_entscheidung(flag, standard, umgebung, false),
                soll,
                "{flag:?} {umgebung:?} {standard}"
            );
        }
    }

    /// Die Modellantwort von `run` ist auf dem Terminal gefiltert, in Pipe und Datei Nutzlast.
    #[test]
    fn stdout_text_filtert_nur_auf_dem_terminal() {
        let antwort = "a\u{1b}]52;c;ZXZpbA==\u{7}\u{9b}31m\u{202e}b\nzeile 2\n";
        let roh = stdout_text(antwort, false);
        assert_eq!(roh, antwort);
        let sicher = stdout_text(antwort, true);
        assert_eq!(sicher, "ab\nzeile 2\n");
    }

    #[test]
    fn pid_datei_bleibt_stehen_solange_die_lauf_cgroup_noch_da_ist() {
        let pid_dir = tempfile::tempdir().unwrap();
        let cgroup = tempfile::tempdir().unwrap();
        let eigene = std::process::id();
        let startzeit = kalnor_runner::ProzessStat::lesen(eigene).unwrap().startzeit;
        let schreiben = |name: &str, cgroup_pfad: std::path::PathBuf| {
            let run = RunId::parse(name).unwrap();
            PidDatei::schreiben(
                &pid_dir.path().join(run.as_str()),
                PidDatei {
                    cgroup_pfad,
                    supervisor_pid: eigene,
                    supervisor_startzeit: startzeit,
                    kind_pid: 0,
                    kind_startzeit: 0,
                },
            )
            .unwrap();
            run
        };
        // Die cgroup existiert noch (Ueberlebende): die PID-Datei bleibt fuer recover.
        let bleibt = schreiben(
            "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            cgroup.path().to_path_buf(),
        );
        entferne_pid_datei(pid_dir.path(), &bleibt);
        assert!(pid_dir.path().join(bleibt.as_str()).exists());
        // Die cgroup ist weg: die PID-Datei faellt.
        let faellt = schreiben(
            "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            cgroup.path().join("gibt-es-nicht"),
        );
        entferne_pid_datei(pid_dir.path(), &faellt);
        assert!(!pid_dir.path().join(faellt.as_str()).exists());
    }

    use super::{
        aenderungen_text, art_anzeige, billing_modus, daten_nur_lesen_unter, ereignis_zeile,
        gemeldete_laufkosten, ist_aufloesungszustand, kuerzen, provider_klasse,
        provider_schluessel_aus, pruefe_profilwerte, wert_text,
    };
    use crate::backend::Backend;
    use crate::fehler::Fehler;
    use kalnor_ledger::bericht::FeldSumme;
    use kalnor_ledger::projektion::BillingModus;
    use kalnor_protocol::ereignis::{
        AssistentText, Aufloesungszustand, LaufBeendet, LaufEndStatus, Ratenlimit, RatenlimitStatus,
    };
    use kalnor_protocol::{Ereignis, Payload, Wert};
    use kalnor_runner::ClaudeProfil;
    use kalnor_sandbox::Vertraulichkeitsklasse;
    use kalnor_sandbox::{Auftragsdeklaration, Entscheidung, backend_zulaessig};
    use kalnor_workcopy::{Aenderungen, Art, Eintrag, Typ, Zusammenfassung};

    #[test]
    fn bericht_json_uebersetzt_verschachtelte_felder_ohne_ledger_aenderung() {
        let bericht = kalnor_ledger::bericht::ZeitraumBericht {
            anzahl_laeufe: 2,
            anzahl_requests: 3,
            verworfen_duplikate: 1,
            tokens: Default::default(),
            kosten: Default::default(),
            cache_hit_permille: Wert::Unbekannt,
            tokens_per_run: Wert::Unbekannt,
            completed_runs: 0,
            failed_runs: 0,
        };
        let wert = super::bericht_json(&bericht).unwrap();
        assert_eq!(wert["run_count"], 2);
        assert_eq!(wert["request_count"], 3);
        assert_eq!(wert["duplicates_discarded"], 1);
        assert_eq!(wert["cost"]["computed"]["known"], 0);
        assert_eq!(wert["tokens"]["output"]["unknown"], 0);
        assert!(wert.get("kosten").is_none());
        assert!(
            serde_json::to_value(&bericht)
                .unwrap()
                .get("kosten")
                .is_some()
        );
    }

    fn profil() -> ClaudeProfil {
        ClaudeProfil {
            model: "claude-haiku-5-5".to_owned(),
            tools: vec!["Bash".to_owned()],
            erlaubte_regeln: vec!["Bash(git status)".to_owned()],
            resume: None,
            gateway: None,
            befehle_sandbox: false,
            effort: None,
            mit_bildern: false,
            fast_mode: false,
            fallback_model: None,
            max_budget_usd: None,
        }
    }

    #[test]
    fn profilwerte_mit_bindestrich_sind_bedienfehler() {
        let mut wert = profil();
        wert.model = "-x".to_owned();
        assert!(matches!(
            pruefe_profilwerte(&wert),
            Err(crate::fehler::Fehler::Bedienung(_))
        ));

        let mut wert = profil();
        wert.tools = vec!["-Bash".to_owned()];
        assert!(matches!(
            pruefe_profilwerte(&wert),
            Err(crate::fehler::Fehler::Bedienung(_))
        ));
    }

    #[test]
    fn saubere_profilwerte_werden_akzeptiert() {
        assert!(pruefe_profilwerte(&profil()).is_ok());
    }

    #[test]
    fn lesen_ohne_datenbank_meldet_fehlende_datenbank() {
        let verzeichnis = tempfile::tempdir().expect("Tempdir");
        let wurzel = verzeichnis.path().join("daten");
        match daten_nur_lesen_unter(&wurzel) {
            Ok(_) => panic!("Datenbank darf nicht existieren"),
            Err(crate::fehler::Fehler::Ledger(kalnor_ledger::LedgerFehler::Fehlt { pfad })) => {
                assert!(pfad.ends_with("ledger.sqlite"));
            }
            Err(fehler) => panic!("unerwarteter Fehler: {fehler}"),
        }
    }

    #[test]
    fn kuerzen_schneidet_ab() {
        assert_eq!(kuerzen("kurz", 80), "kurz");
        assert_eq!(kuerzen("1234567890", 5), "12...");
    }

    #[test]
    fn wert_text_unterscheidet_bekannt_und_unbekannt() {
        assert_eq!(wert_text(&Wert::Bekannt(5_u64)), "5");
        assert_eq!(wert_text(&Wert::<u64>::Unbekannt), "unknown");
    }

    #[test]
    fn daten_rechte_sind_restriktiv_und_korrigieren_bestehendes() {
        use std::os::unix::fs::PermissionsExt;

        let verzeichnis = tempfile::tempdir().expect("Tempdir");
        let wurzel = verzeichnis.path().join("daten");
        std::fs::create_dir_all(&wurzel).expect("Wurzel anlegen");
        std::fs::set_permissions(&wurzel, std::fs::Permissions::from_mode(0o755))
            .expect("lockere Rechte setzen");

        let daten = super::daten_oeffnen_unter(&wurzel).expect("Daten oeffnen");
        assert_eq!(
            std::fs::metadata(&wurzel)
                .expect("Wurzel-Metadaten")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&daten.pid_dir)
                .expect("PID-Metadaten")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&daten.roh_dir)
                .expect("Roh-Metadaten")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(wurzel.join("ledger.sqlite"))
                .expect("Ledger-Metadaten")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn apply_hinweis_nur_fuer_laeufe_mit_schreibrecht() {
        use kalnor_protocol::ZugriffArt;
        use kalnor_protocol::ereignis::AuftragEingereicht;
        let lauf = |access: Option<ZugriffArt>| {
            vec![Ereignis {
                schema_version: 0,
                run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                seq: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "cli".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: "x".to_owned(),
                    parent_run_id: None,
                    access,
                }),
                prev_hash: "0".to_owned(),
            }]
        };
        assert!(!super::hat_schreibrecht(&lauf(Some(ZugriffArt::Lesen))));
        assert!(!super::hat_schreibrecht(&lauf(Some(ZugriffArt::Kein))));
        assert!(super::hat_schreibrecht(&lauf(Some(ZugriffArt::Schreiben))));
        assert!(super::hat_schreibrecht(&lauf(Some(ZugriffArt::Ausfuehren))));
        assert!(super::hat_schreibrecht(&lauf(None)), "Altbestand");
    }

    #[test]
    fn gemeldete_laufkosten_kommen_aus_run_finished() {
        let gestartet = Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 0,
            ts: "2026-11-08T10:00:00.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload: Payload::RunStarted(kalnor_protocol::ereignis::LaufGestartet {
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                reasoning: None,
                backend: "claude".to_owned(),
                session_id: Wert::Unbekannt,
                model: Wert::Unbekannt,
                cwd: Wert::Unbekannt,
                workcopy_id: None,
                effort: None,
            }),
            prev_hash: "0".to_owned(),
        };
        let beendet = |reported| Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 1,
            ts: "2026-11-08T10:00:01.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload: Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Bekannt("completed".to_owned()),
                reported_cost_micro_usd: reported,
                failure: None,
            }),
            prev_hash: "0".to_owned(),
        };

        let bekannt = vec![gestartet.clone(), beendet(Some(Wert::Bekannt(1_234)))];
        assert_eq!(
            gemeldete_laufkosten(&bekannt),
            FeldSumme {
                bekannt: 1_234,
                unbekannt: 0
            }
        );

        let unbekannt = vec![gestartet.clone(), beendet(Some(Wert::Unbekannt))];
        assert_eq!(
            gemeldete_laufkosten(&unbekannt),
            FeldSumme {
                bekannt: 0,
                unbekannt: 1
            }
        );

        assert_eq!(
            gemeldete_laufkosten(&[gestartet]),
            FeldSumme {
                bekannt: 0,
                unbekannt: 0
            }
        );
    }

    #[test]
    fn aufloesungszustaende_sind_erkannt() {
        assert!(ist_aufloesungszustand("tombstoned"));
        assert!(ist_aufloesungszustand("superseded"));
        assert!(ist_aufloesungszustand("cancelled-by-operator"));
        assert!(!ist_aufloesungszustand("succeeded"));
    }

    #[test]
    fn ereignis_zeile_zeigt_typ_und_kurzform() {
        let ereignis = Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 3,
            ts: "2026-11-08T10:00:03.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: "hallo".to_owned(),
                partial: None,
            }),
            prev_hash: "0".to_owned(),
        };
        assert_eq!(
            ereignis_zeile(&ereignis),
            "3 2026-11-08T10:00:03.000Z assistant_text text=hallo"
        );
    }

    /// Modelltext in `kalnor events` bleibt eine Zeile: der Umbruch wird als `\n` sichtbar.
    #[test]
    fn ereignis_zeile_ausgabe_taeuscht_keine_zeile_vor() {
        let ereignis = Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 3,
            ts: "2026-11-08T10:00:03.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: "a\n4 2026-11-08T10:00:04.000Z run_finished status=succeeded\u{1b}[2J"
                    .to_owned(),
                partial: None,
            }),
            prev_hash: "0".to_owned(),
        };
        let zeile = crate::terminal::terminal_sicher_zeile(&ereignis_zeile(&ereignis)).into_owned();
        assert!(
            !zeile.contains('\n') && !zeile.contains('\u{1b}'),
            "{zeile:?}"
        );
        assert!(zeile.contains("a\\n4 2026"), "{zeile:?}");
    }

    #[test]
    fn letzter_assistent_text_waehlt_den_finalen_text_nach_werkzeugrunden() {
        let text = |seq: u64, t: &str| Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq,
            ts: "2026-11-08T10:00:03.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: t.to_owned(),
                partial: None,
            }),
            prev_hash: "0".to_owned(),
        };
        let ereignisse = vec![
            text(1, "Ich lese jetzt die Datei."),
            text(2, "{\"plan\":1}"),
        ];
        assert_eq!(
            super::letzter_assistent_text(&ereignisse).as_deref(),
            Some("{\"plan\":1}")
        );
    }

    #[test]
    fn ereignis_zeile_nutzt_wire_format_fuer_enums() {
        let basis = Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 4,
            ts: "2026-11-08T10:00:04.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload: Payload::RateLimit(Ratenlimit {
                status: RatenlimitStatus::AllowedWarning,
                window: Wert::Bekannt("daily".to_owned()),
                utilization: Wert::Unbekannt,
                resets_at: Wert::Unbekannt,
            }),
            prev_hash: "0".to_owned(),
        };
        assert!(ereignis_zeile(&basis).contains("status=allowed_warning"));

        let mut beendet = basis.clone();
        beendet.payload = Payload::RunFinished(LaufBeendet {
            status: LaufEndStatus::Completed,
            exit_code: Some(0),
            signal: None,
            detail: Wert::Bekannt("completed".to_owned()),
            reported_cost_micro_usd: None,
            failure: None,
        });
        assert!(ereignis_zeile(&beendet).contains("status=completed"));

        let mut aufgeloest = basis;
        aufgeloest.payload = Payload::RunResolved(kalnor_protocol::ereignis::LaufAufgeloest {
            state: Aufloesungszustand::CancelledByOperator,
            reason: "grund".to_owned(),
        });
        assert!(ereignis_zeile(&aufgeloest).contains("state=cancelled-by-operator"));
    }

    fn deepseek() -> Backend {
        Backend::anbieter("deepseek").unwrap()
    }

    fn kimi() -> Backend {
        Backend::anbieter("kimi").unwrap()
    }

    #[test]
    fn provider_klasse_verlangt_api_extern() {
        assert!(matches!(
            provider_klasse(deepseek(), Some("external")),
            Ok(Some(Vertraulichkeitsklasse::ApiExtern))
        ));
        let abo = provider_klasse(deepseek(), Some("subscription"));
        assert!(matches!(abo, Err(Fehler::Vertraulichkeit(_))));
        assert_eq!(abo.as_ref().unwrap_err().exit_code(), 3);
        let fehlend = provider_klasse(kimi(), None);
        assert!(matches!(fehlend, Err(Fehler::Vertraulichkeit(_))));
        assert_eq!(fehlend.as_ref().unwrap_err().exit_code(), 3);
    }

    #[test]
    fn provider_schluessel_fehlt_endet_mit_exit_eins() {
        let profil = deepseek()
            .eintrag()
            .unwrap()
            .profil_mit_basis("deepseek-flash".to_owned(), "https://x".to_owned())
            .unwrap();
        let fehlt = provider_schluessel_aus(&profil, None);
        assert!(matches!(fehlt, Err(Fehler::Provider(_))));
        assert_eq!(fehlt.as_ref().unwrap_err().exit_code(), 1);
        assert!(provider_schluessel_aus(&profil, Some("geheim")).is_ok());
    }

    #[test]
    fn lokal_darf_alle_klassen() {
        let deklaration = |klasse| Auftragsdeklaration {
            klasse: Some(klasse),
            daten_privat: true,
            inhalt_vertrauenswuerdig: true,
            exfiltrationsweg: false,
        };
        for klasse in [
            Vertraulichkeitsklasse::ApiExtern,
            Vertraulichkeitsklasse::AboCli,
            Vertraulichkeitsklasse::LocalOnly,
        ] {
            assert_eq!(
                backend_zulaessig(Backend::Lokal.klasse(), &deklaration(klasse)),
                Ok(Entscheidung::Erlaubt)
            );
        }
    }

    #[test]
    fn billing_modus_folgt_dem_backend() {
        let gestartet = |backend: &str| kalnor_protocol::ereignis::LaufGestartet {
            server: None,
            server_kind: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            reasoning: None,
            backend: backend.to_owned(),
            session_id: Wert::Unbekannt,
            model: Wert::Unbekannt,
            cwd: Wert::Unbekannt,
            workcopy_id: None,
            effort: None,
        };
        let ereignisse = |backend: &str| {
            vec![Ereignis {
                schema_version: 0,
                run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                seq: 0,
                ts: "2026-11-11T10:00:00.000Z".to_owned(),
                actor_id: "cli".to_owned(),
                payload: Payload::RunStarted(gestartet(backend)),
                prev_hash: "0".to_owned(),
            }]
        };
        assert_eq!(
            billing_modus(&ereignisse("claude")),
            BillingModus::SubscriptionSeat
        );
        assert_eq!(
            billing_modus(&ereignisse("deepseek")),
            BillingModus::ApiMetered
        );
        assert_eq!(billing_modus(&ereignisse("lokal")), BillingModus::Local);
        assert_eq!(billing_modus(&[]), BillingModus::Unbekannt);
    }

    fn eintrag(pfad: &str, art: Art, ignoriert: bool) -> Eintrag {
        Eintrag {
            pfad: pfad.to_owned(),
            art,
            typ: Typ::Datei,
            groesse: 1,
            rechte: None,
            ignoriert,
            gesperrt: false,
            gesperrt_grund: None,
            konflikt: false,
            dateien: None,
        }
    }

    #[test]
    fn art_anzeige_schreibt_umlaute() {
        assert_eq!(art_anzeige(Art::Neu), "neu");
        assert_eq!(art_anzeige(Art::Geaendert), "geändert");
        assert_eq!(art_anzeige(Art::Geloescht), "gelöscht");
    }

    #[test]
    fn aenderungen_text_zeigt_kopfzeile_und_begrenzt_auf_20() {
        let eintraege: Vec<Eintrag> = (0..25)
            .map(|index| eintrag(&format!("datei/{index:02}.txt"), Art::Neu, index >= 23))
            .collect();
        let zusammenfassung = Zusammenfassung {
            neu: 23,
            ignoriert: 2,
            ..Default::default()
        };
        let aenderungen = Aenderungen {
            stand: String::new(),
            eintraege,
            zusammenfassung,
            abgeschnitten: false,
            gesamt: 25,
        };
        let text = aenderungen_text(&aenderungen, "/tmp/basis");
        assert!(text.starts_with("arbeitskopie: true\nbasis: /tmp/basis\n"));
        assert!(text.contains("neu: 23"));
        assert!(text.contains("ignoriert: 2"));
        assert!(text.contains("datei/00.txt"));
        assert!(text.contains("datei/19.txt"));
        assert!(!text.contains("datei/20.txt"));
        assert!(text.contains("… und 5 weitere, davon 2 ignoriert"));
    }

    #[test]
    fn aenderungen_text_filtert_steuerzeichen_in_dateinamen() {
        let aenderungen = Aenderungen {
            stand: String::new(),
            eintraege: vec![eintrag("x\x1b[2J\x1b]52;c;QQ==\x07.txt", Art::Neu, false)],
            zusammenfassung: Zusammenfassung::default(),
            abgeschnitten: false,
            gesamt: 1,
        };
        let text = aenderungen_text(&aenderungen, "/tmp/basis");
        assert!(!text.contains('\x1b') && !text.contains('\x07'));
        assert!(text.contains("x.txt "));
    }

    #[test]
    fn aenderungen_text_zeigt_zeilenumbruch_im_dateinamen_nicht_als_zeile() {
        let aenderungen = Aenderungen {
            stand: String::new(),
            eintraege: vec![eintrag("a\nM  fake.rs", Art::Neu, false)],
            zusammenfassung: Zusammenfassung::default(),
            abgeschnitten: false,
            gesamt: 1,
        };
        let text = aenderungen_text(&aenderungen, "/tmp/basis");
        assert!(text.contains("a\\nM  fake.rs neu"));
        assert!(!text.lines().any(|zeile| zeile.starts_with("M  fake.rs")));
    }

    #[test]
    fn aenderungen_text_basis_bleibt_eine_zeile() {
        let aenderungen = Aenderungen {
            stand: String::new(),
            eintraege: Vec::new(),
            zusammenfassung: Zusammenfassung::default(),
            abgeschnitten: false,
            gesamt: 0,
        };
        let text = aenderungen_text(&aenderungen, "/tmp/p\nfake.rs gelöscht datei 1 bytes");
        assert!(text.contains("basis: /tmp/p\\nfake.rs"));
        assert!(!text.lines().any(|zeile| zeile.starts_with("fake.rs")));
    }
}
