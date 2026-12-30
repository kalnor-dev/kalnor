//! Subprocess spawning, supervision, cancellation, and chain-queue handoff for runs.

use super::*;

pub(super) async fn starte_lauf_kind(zustand: &AppState, plan: StartPlan, pfad: &str) -> Response {
    match starte_lauf_kind_intern(zustand, plan, pfad).await {
        Ok(id) => (StatusCode::ACCEPTED, Json(json!({"run_id": id}))).into_response(),
        Err(antwort) => antwort.into_response(),
    }
}

async fn lauf_gestartet_abschliessen(
    zustand: &AppState,
    plan: &StartPlan,
    pfad: &str,
    id: String,
) -> Result<String, super::ApiError> {
    if plan.local_only {
        let daten = zustand.daten.clone();
        let id_lock = id.clone();
        let gesetzt =
            tokio::task::spawn_blocking(move || verwaltung::local_only_setzen(&daten, &id_lock))
                .await;
        if !matches!(gesetzt, Ok(Ok(()))) {
            audit_fehler(
                zustand,
                "local_only_set",
                "Could not persist local_only lock",
                Some(pfad),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Conversation could not be locked as local-only",
            )
            .into());
        }
        audit_lokal(zustand, "conversation_local_lock", "ok", &id, None);
    }
    zustand
        .warteschlange
        .vorgabe_setzen(&id, FolgeVorgabe::aus_plan(&id, plan));
    anhaenge::verbrauchen(&zustand.daten, &plan.anhaenge);
    Ok(id)
}

fn lauf_start_vorpruefen(
    zustand: &AppState,
    plan: &StartPlan,
    pfad: &str,
) -> Result<(KinderPlatz, PathBuf), super::ApiError> {
    // Kettenreservierung: Laeufe mit write/exec auf einen reservierten Arbeitsordner
    // starten nicht (`kalnor run` prueft dasselbe; hier die klare Antwort).
    if matches!(plan.zugriff.as_str(), "write" | "exec")
        && let Err(fehler) = crate::kette::reservierung::pruefen_frei(&zustand.daten, &plan.cwd)
    {
        audit_abgewiesen(zustand, StatusCode::CONFLICT, &fehler.to_string(), pfad);
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "The working directory is reserved by a chain",
                "reason": "chain_reserved",
                "code": "chain_reserved"
            })),
        )
            .into_response()
            .into());
    }
    let platz = match zustand.kinder.belegen() {
        Ok(platz) => platz,
        Err(()) => {
            audit_abgewiesen(
                zustand,
                StatusCode::TOO_MANY_REQUESTS,
                "Too many running child processes",
                pfad,
            );
            return Err(json_fehler(StatusCode::TOO_MANY_REQUESTS, MELDUNG_ZU_VIELE_KINDER).into());
        }
    };
    let programm = match start_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_start(
                zustand,
                &start_kontext(plan),
                None,
                "failed",
                Some("current_exe"),
                Some(&fehler),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            )
            .into());
        }
    };
    Ok((platz, programm))
}

pub(super) async fn starte_lauf_kind_intern(
    zustand: &AppState,
    plan: StartPlan,
    pfad: &str,
) -> Result<String, super::ApiError> {
    let (platz, programm) = lauf_start_vorpruefen(zustand, &plan, pfad)?;
    let mut befehl = baue_befehl(&programm, &zustand.daten, &plan);
    let mut kind = match befehl.spawn() {
        Ok(kind) => kind,
        Err(fehler) => {
            audit_start(
                zustand,
                &start_kontext(&plan),
                None,
                "failed",
                Some("spawn"),
                Some(&fehler.to_string()),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            )
            .into());
        }
    };
    if plan.prompt_stdin
        && let Some(mut stdin) = kind.stdin.take()
    {
        let text = plan.prompt.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            // Bricht das Kind früher ab, ist ein Schreibfehler erwartet; sein Ende meldet der Kindbetreuer.
            let _ = stdin.write_all(text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let stderr = match kind.stderr.take() {
        Some(stderr) => stderr,
        None => {
            beende_kind(&mut kind, zustand, None).await;
            audit_start(
                zustand,
                &start_kontext(&plan),
                None,
                "failed",
                Some("stderr"),
                Some("stderr missing"),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            )
            .into());
        }
    };
    let (id_sender, id_empfaenger) = tokio::sync::oneshot::channel::<Result<String, ()>>();
    // Eine Frist fuer Handler und Kind-Task: Verwirft der Handler den Empfaenger vor ihr,
    // hat der Client getrennt, nicht die Frist ihn beendet.
    let frist = tokio::time::Instant::now() + START_FRIST;
    tokio::spawn(betreue_lauf_kind(
        zustand.clone(),
        start_kontext(&plan),
        platz,
        kind,
        stderr,
        id_sender,
        frist,
    ));

    match tokio::time::timeout_at(frist, id_empfaenger).await {
        Ok(Ok(Ok(id))) => lauf_gestartet_abschliessen(zustand, &plan, pfad, id).await,
        Ok(Ok(Err(()))) => Err(folge_konflikt("not_resumable").into()),
        Ok(Err(_)) | Err(_) => Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_START_FEHLGESCHLAGEN,
        )
        .into()),
    }
}

pub(super) fn start_kontext(plan: &StartPlan) -> StartKontext {
    StartKontext {
        backend: plan.backend.name().to_owned(),
        klasse: plan.klasse.to_owned(),
        cwd: plan.cwd.clone(),
        zugriff: plan.zugriff_im_audit.clone(),
        vorgaenger: plan.folgt_auf.clone(),
    }
}

pub(super) fn baue_befehl(
    programm: &Path,
    daten: &Path,
    plan: &StartPlan,
) -> tokio::process::Command {
    let mut befehl = tokio::process::Command::new(programm);
    befehl
        .arg("run")
        .arg("--cwd")
        .arg(&plan.cwd)
        .arg("--backend")
        .arg(plan.backend.name())
        .arg("--class")
        .arg(plan.klasse);
    if let Some(session) = &plan.resume {
        befehl.arg("--resume").arg(session);
    }
    if let Some(vorgaenger) = &plan.folgt_auf {
        befehl.arg("--follows").arg(vorgaenger);
        if plan.unterhaltung_fortsetzen {
            befehl.arg("--continue-conversation");
        }
    }
    if let Some(modell) = &plan.modell {
        befehl.arg("--model").arg(modell);
    }
    // Alle Backends kennen dieselben Stufen; `run` setzt sie je Backend um.
    befehl.arg("--access").arg(&plan.zugriff);
    if let Some(stufe) = &plan.reasoning {
        befehl.arg("--reasoning").arg(stufe);
    }
    if let Some(stufe) = &plan.effort {
        befehl.arg("--effort").arg(stufe);
    }
    if let Some(agent) = &plan.agent {
        befehl.arg("--agent").arg(agent);
    }
    if let Some(tier) = &plan.service_tier {
        befehl.arg("--service-tier").arg(tier);
    }
    if let Some(fallback) = &plan.fallback_model {
        befehl.arg("--fallback-model").arg(fallback);
    }
    if let Some(budget) = &plan.max_budget_usd {
        befehl.arg("--max-budget-usd").arg(budget);
    }
    if plan.egress_proxy {
        befehl.arg("--egress-proxy");
    }
    if plan.worktree {
        befehl.arg("--worktree");
        if let Some(branch) = &plan.worktree_branch {
            befehl.arg("--worktree-branch").arg(branch);
        }
    }
    plan.werkzeuge.argumente(&mut befehl);
    if let Some(timeout_s) = plan.timeout_s {
        befehl.arg("--timeout").arg(timeout_s.to_string());
    }
    for bild_id in &plan.bild_kennungen {
        befehl.arg("--image-attachment").arg(bild_id);
    }
    for ordner in &plan.lese_ordner {
        if ordner.rekursiv {
            befehl.arg("--read-dir-recursive").arg(&ordner.pfad);
        } else {
            befehl.arg("--read-dir").arg(&ordner.pfad);
        }
    }
    if plan.prompt_stdin {
        // Anhaenge: der Prompt ist gross und privat; er steht weder in der Argumentliste
        // noch in der Prozessliste.
        befehl.arg("--prompt-stdin");
    } else {
        befehl.arg("--").arg(&plan.prompt);
    }
    befehl.env("KALNOR_DATA", daten);
    befehl
        .stdin(if plan.prompt_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    befehl
}

/// Bereinigt das Linux-Kernel-Suffix ` (deleted)` aus `/proc/self/exe`, wenn der laufende
/// Webserver-Prozess waehrend eines atomaren Binary-Updates (`mv kalnor.new kalnor`) noch
/// aktiv ist und das neue Binary am selben Pfad liegt.
pub(super) fn bereinige_geloeschten_exe_pfad(pfad: PathBuf) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        const SUFFIX: &[u8] = b" (deleted)";
        let bytes = pfad.as_os_str().as_bytes();
        if let Some(ohne) = bytes.strip_suffix(SUFFIX) {
            let kandidat = PathBuf::from(std::ffi::OsString::from_vec(ohne.to_vec()));
            if kandidat.is_file() {
                return kandidat;
            }
        }
    }
    pfad
}

pub(super) fn aktuelles_programm() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map(bereinige_geloeschten_exe_pfad)
        .map_err(|fehler| fehler.to_string())
}

pub(super) fn start_programm() -> Result<PathBuf, String> {
    if let Some(pfad) =
        std::env::var_os("KALNOR_WEB_TEST_START_BIN").filter(|wert| !wert.is_empty())
    {
        return Ok(PathBuf::from(pfad));
    }
    aktuelles_programm()
}

pub(super) fn enthaelt_nul(wert: &str) -> bool {
    wert.contains('\0')
}

pub(super) fn pruefe_agent_eingabe(
    backend: Backend,
    agent: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = agent else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if backend != Backend::Agy {
        return Err("Invalid input: agent is only valid for agy");
    }
    if getrimmt.starts_with('-')
        || getrimmt.len() > 64
        || !getrimmt
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("Invalid input: agent");
    }
    Ok(Some(getrimmt.to_owned()))
}

pub(super) fn service_tier_erlaubt(backend: Backend, tier: &str) -> bool {
    matches!(
        (backend, tier),
        (Backend::Codex, "fast" | "flex") | (Backend::Claude, "fast")
    )
}

pub(super) fn pruefe_service_tier_eingabe(
    backend: Backend,
    tier: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = tier else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if !matches!(getrimmt, "fast" | "flex") {
        return Err("Invalid input: service_tier");
    }
    if !service_tier_erlaubt(backend, getrimmt) {
        return Err("Invalid input: service_tier is not supported for this backend");
    }
    Ok(Some(getrimmt.to_owned()))
}

pub(super) fn pruefe_fallback_model_eingabe(
    backend: Backend,
    modell: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = modell else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if backend != Backend::Claude {
        return Err("Invalid input: fallback_model is only valid for claude");
    }
    if getrimmt.starts_with('-') || getrimmt.len() > 128 {
        return Err("Invalid input: fallback_model");
    }
    Ok(Some(getrimmt.to_owned()))
}

pub(super) fn pruefe_max_budget_eingabe(
    backend: Backend,
    budget: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = budget else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if backend != Backend::Claude {
        return Err("Invalid input: max_budget_usd is only valid for claude");
    }
    kalnor_runner::claude_pruefe_budget("max_budget_usd", getrimmt)
        .map_err(|_| "Invalid input: max_budget_usd")?;
    Ok(Some(getrimmt.to_owned()))
}

/// Zugriffsstufe, die im Start-Audit namentlich erscheint. `lesen` ist die
/// unausgesprochene Standardstufe und bleibt weg; `schreiben` und
/// `ausfuehren` werden protokolliert.
pub(super) fn zugriff_fuer_audit(zugriff: &str) -> Option<String> {
    (zugriff == "write" || zugriff == "exec").then(|| zugriff.to_owned())
}

async fn lese_erste_lauf_id_zeile(
    zustand: &AppState,
    kontext: &StartKontext,
    kind: &mut tokio::process::Child,
    stderr: &mut BufReader<tokio::process::ChildStderr>,
    mut id_sender: tokio::sync::oneshot::Sender<Result<String, ()>>,
    frist: tokio::time::Instant,
) -> Option<(
    String,
    bool,
    tokio::sync::oneshot::Sender<Result<String, ()>>,
)> {
    let mut erste_zeile = String::new();
    // Trennt der Client waehrend des Starts, verwirft der HTTP-Server den Handler und mit
    // ihm den Empfaenger der Lauf-ID. Der Lauf laeuft weiter; das Audit haelt den Abbruch
    // fest, sobald er geschieht, nicht erst mit der Lauf-ID. Nach der gemeinsamen Frist
    // verwirft auch der Handler selbst den Empfaenger; das ist kein Client-Abbruch.
    let client_getrennt = || tokio::time::Instant::now() < frist;
    let mut client_weg = false;
    let erste = async {
        let lesen = stderr.read_line(&mut erste_zeile);
        tokio::pin!(lesen);
        tokio::select! {
            gelesen = &mut lesen => gelesen,
            () = id_sender.closed() => {
                if client_getrennt() {
                    client_weg = true;
                    audit_client_getrennt(zustand, kontext, None);
                }
                lesen.await
            }
        }
    };
    match tokio::time::timeout_at(frist, erste).await {
        Err(_) => {
            audit_start(
                zustand,
                kontext,
                None,
                "failed",
                Some("run_id_timeout"),
                Some("no run ID line within 15 s"),
            );
            beende_kind(kind, zustand, None).await;
            None
        }
        Ok(Err(fehler)) => {
            audit_start(
                zustand,
                kontext,
                None,
                "failed",
                Some("stderr_lesen"),
                Some(&fehler.to_string()),
            );
            beende_kind(kind, zustand, None).await;
            None
        }
        Ok(Ok(0)) => {
            if kontext.vorgaenger.is_some()
                && matches!(tokio::time::timeout(START_FRIST, kind.wait()).await, Ok(Ok(status)) if status.code() == Some(2))
            {
                audit_start(
                    zustand,
                    kontext,
                    None,
                    "failed",
                    Some("not_resumable"),
                    Some("child exited with code 2 before run ID"),
                );
                let _ = id_sender.send(Err(()));
                return None;
            }
            audit_start(
                zustand,
                kontext,
                None,
                "failed",
                Some("kind_beendet"),
                Some("child exited without run ID"),
            );
            beende_kind(kind, zustand, None).await;
            None
        }
        Ok(Ok(_)) => Some((erste_zeile, client_weg, id_sender)),
    }
}

/// Besitzt ein gestartetes Kind bis zum Ende, haelt dessen Platz im Laufzaehler
/// und sammelt es ein. Der Startpfad wartet nur ueber den `id_sender`.
#[allow(clippy::too_many_arguments)]
pub(super) fn betreue_lauf_kind(
    zustand: AppState,
    kontext: StartKontext,
    platz: KinderPlatz,
    mut kind: tokio::process::Child,
    stderr: tokio::process::ChildStderr,
    id_sender: tokio::sync::oneshot::Sender<Result<String, ()>>,
    frist: tokio::time::Instant,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        let mut stderr = BufReader::new(stderr);
        let Some((erste_zeile, client_weg, id_sender)) =
            lese_erste_lauf_id_zeile(&zustand, &kontext, &mut kind, &mut stderr, id_sender, frist)
                .await
        else {
            return;
        };

        let zeile = erste_zeile.trim();
        match zeile.strip_prefix("run: ").map(str::trim) {
            Some(id) if RunId::parse(id).is_ok() => {
                if id_sender.send(Ok(id.to_owned())).is_err()
                    && !client_weg
                    && tokio::time::Instant::now() < frist
                {
                    audit_client_getrennt(&zustand, &kontext, Some(id));
                }
                audit_start(&zustand, &kontext, Some(id), "gestartet", None, None);
                let waechter = benachrichtigung::starte_wartezustand_waechter(
                    zustand.daten.clone(),
                    id.to_owned(),
                    "waiting_input",
                    benachrichtigung::EreignisArt::FreigabeBenoetigt,
                );
                let mut senke = tokio::io::sink();
                let _ = tokio::io::copy(&mut stderr, &mut senke).await;
                let exit_status = kind.wait().await;
                if let Some(handle) = waechter {
                    handle.abort();
                }
                // Erst den Platz freigeben, dann protokollieren: Wer die Zeile liest, findet
                // den Platz frei.
                drop(platz);
                zustand.warteschlange.vorgabe_nehmen(id);
                audit_kind_eingesammelt(&zustand, id);
                benachrichtigung::melde_laufende(zustand.daten.clone(), id.to_owned(), false).await;
                warteschlange_nach_laufende(
                    &zustand,
                    id,
                    exit_status.as_ref().is_ok_and(|s| s.success()),
                )
                .await;
            }
            _ => {
                // Drain stderr while waiting, so a diagnostic cannot block the child.
                let mut senke = tokio::io::sink();
                let ausgang = tokio::time::timeout(START_FRIST, async {
                    let _ = tokio::io::copy(&mut stderr, &mut senke).await;
                    kind.wait().await
                })
                .await;
                if kontext.vorgaenger.is_some()
                    && matches!(ausgang, Ok(Ok(status)) if status.code() == Some(2))
                {
                    audit_start(
                        &zustand,
                        &kontext,
                        None,
                        "failed",
                        Some("not_resumable"),
                        Some("child exited with code 2 before run ID"),
                    );
                    let _ = id_sender.send(Err(()));
                    return;
                }
                let detail = format!("unerwartete Ausgabe, {} Zeichen", zeile.chars().count());
                audit_start(
                    &zustand,
                    &kontext,
                    None,
                    "failed",
                    Some("unerwartete_erste_stderr_zeile"),
                    Some(&detail),
                );
                beende_kind(&mut kind, &zustand, None).await;
            }
        }
    })
}

/// Beendet ein Kind: zuerst SIGTERM, dann Wartefrist, erst danach SIGKILL.
pub(super) async fn beende_kind(
    kind: &mut tokio::process::Child,
    zustand: &AppState,
    lauf_id: Option<&str>,
) {
    sende_sigterm(kind);
    match tokio::time::timeout(BEENDEN_WARTEFRIST, kind.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = kind.kill().await;
            let _ = kind.wait().await;
        }
    }
    if let Some(lauf_id) = lauf_id {
        kalnor_recover(zustand, lauf_id).await;
    }
}

pub(super) fn sende_sigterm(kind: &tokio::process::Child) {
    let Some(pid) = kind.id() else {
        return;
    };
    let Some(pid) = Pid::from_raw(pid as i32) else {
        return;
    };
    let _ = kill_process(pid, Signal::TERM);
}

pub(super) async fn kalnor_recover(zustand: &AppState, lauf_id: &str) {
    let Ok(programm) = aktuelles_programm() else {
        return;
    };
    let _ = tokio::process::Command::new(programm)
        .arg("recover")
        .arg("--run")
        .arg(lauf_id)
        .env("KALNOR_DATA", &zustand.daten)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

pub(super) async fn lauf_beenden_per_kill(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
) -> Result<(), super::ApiError> {
    let programm = match aktuelles_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_abbrechen(zustand, id, "failed", Some("current_exe"), Some(&fehler));
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            )
            .into());
        }
    };
    let ausgang = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new(programm)
            .arg("kill")
            .arg(run_id.as_str())
            .env("KALNOR_DATA", &zustand.daten)
            .stdin(Stdio::null())
            .output(),
    )
    .await;
    match ausgang {
        Err(_) => {
            audit_abbrechen(
                zustand,
                id,
                "failed",
                Some("zeitueberschreitung"),
                Some("kill timed out"),
            );
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            )
            .into())
        }
        Ok(Err(fehler)) => {
            audit_abbrechen(
                zustand,
                id,
                "failed",
                Some("spawn"),
                Some(&fehler.to_string()),
            );
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            )
            .into())
        }
        Ok(Ok(ausgabe)) if ausgabe.status.success() => {
            audit_abbrechen(zustand, id, "abgebrochen", None, None);
            Ok(())
        }
        Ok(Ok(ausgabe)) => {
            let meldung = String::from_utf8_lossy(&ausgabe.stderr).trim().to_owned();
            let meldung = if meldung.is_empty() {
                String::from_utf8_lossy(&ausgabe.stdout).trim().to_owned()
            } else {
                meldung
            };
            let meldung = kuerzen_zeichen(&meldung, MAX_KILL_AUSGABE);
            audit_abbrechen(zustand, id, "failed", None, Some(&meldung));
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            )
            .into())
        }
    }
}

pub(super) async fn abbrechen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let run_id = match RunId::parse(&id) {
        Ok(run_id) => run_id,
        Err(_) => {
            let pfad = format!("/api/runs/{id}/cancel");
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
        }
    };
    if let Err(antwort) = lauf_beenden_per_kill(&zustand, &run_id, &id).await {
        return antwort.into_response();
    }
    let daten = zustand.daten.clone();
    let rid = run_id.clone();
    let chain_id = tokio::task::spawn_blocking(move || {
        ledger_lesen(&daten)
            .ok()
            .flatten()
            .and_then(|ledger| vorfahren_ids(&ledger, &rid).ok())
            .and_then(|k| k.into_iter().next())
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| id.clone());
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    warteschlange_stoppen(&zustand, &chain_id, &id).await;
    Json(json!({"run_id": id})).into_response()
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AufloesenFormular {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// `POST /api/runs/{id}/resolve`: schliesst einen verwaisten `unknown`-Lauf in einen
/// erlaubten Aufloesungszustand (`cancelled-by-operator`, `tombstoned`, `superseded`).
pub(super) async fn aufloesen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<AufloesenFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/resolve");
    let run_id = match RunId::parse(&id) {
        Ok(run_id) => run_id,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
        }
    };
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };
    let ziel = formular
        .state
        .unwrap_or_else(|| "cancelled-by-operator".to_owned());
    let grund = formular
        .reason
        .unwrap_or_else(|| "Resolved in workspace UI".to_owned());
    let grund_trim = grund.trim().to_owned();
    if enthaelt_nul(&ziel)
        || enthaelt_nul(&grund_trim)
        || !crate::befehle::ist_aufloesungszustand(&ziel)
    {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid state", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: state");
    }
    if grund_trim.is_empty() || grund_trim.chars().count() > 500 {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid reason", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: reason");
    }
    enum AufloesenFehler {
        NichtGefunden,
        NichtUnknown,
        Intern,
    }
    let daten = zustand.daten.clone();
    let ziel_kopie = ziel.clone();
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<(), AufloesenFehler> {
        let ledger_pfad = daten.join("ledger.sqlite");
        if !ledger_pfad.is_file() {
            return Err(AufloesenFehler::NichtGefunden);
        }
        let ledger = SqliteLedger::oeffnen(&ledger_pfad).map_err(|_| AufloesenFehler::Intern)?;
        let lauf = ledger
            .zustand(&run_id)
            .map_err(|_| AufloesenFehler::NichtGefunden)?;
        if lauf.zustand != "unknown" {
            return Err(AufloesenFehler::NichtUnknown);
        }
        let owner = crate::konfig::lease_owner().map_err(|_| AufloesenFehler::Intern)?;
        kalnor_lifecycle::Ablaeufe::neu(&ledger)
            .aufloesen(
                &run_id,
                kalnor_lifecycle::Aufloesung {
                    ziel: &ziel_kopie,
                    grund: &grund_trim,
                    owner: &owner,
                    lease_ms: crate::befehle::LEASE_MS,
                    actor_id: "web",
                    ts: &crate::konfig::jetzt_ts(),
                },
            )
            .map_err(|_| AufloesenFehler::Intern)?;
        Ok(())
    })
    .await;
    match ergebnis {
        Ok(Ok(())) => {
            audit_lokal(&zustand, "run_resolve", "ok", &id, Some(("state", &ziel)));
            Json(json!({"run_id": id, "state": ziel})).into_response()
        }
        Ok(Err(AufloesenFehler::NichtGefunden)) => {
            json_fehler(StatusCode::NOT_FOUND, "Unknown run")
        }
        Ok(Err(AufloesenFehler::NichtUnknown)) => {
            folge_konflikt_mit_text("not_unknown", "Run is not in unknown state")
        }
        Ok(Err(AufloesenFehler::Intern)) | Err(_) => {
            audit_fehler(
                &zustand,
                "run_resolve",
                "Could not resolve unknown run",
                Some(&pfad),
            );
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

pub(super) async fn warteschlange_stoppen(zustand: &AppState, chain_id: &str, ziel: &str) {
    let mut karte = zustand.warteschlange.innere.lock().await;
    if let Some(q) = karte.get_mut(chain_id)
        && q.ziel() == Some(ziel)
    {
        q.eintraege.clear();
        q.hinweis = Some(MELDUNG_QUEUE_GESTOPPT.to_owned());
    }
}

/// Bei einem CLI-Lauf gibt es im Web-Prozess keinen Kindbetreuer. Solange
/// Folgeaufträge daran hängen, löst sein Abschluss im Ledger dieselbe Queue aus.
pub(super) async fn warteschlange_extern_beobachten(
    zustand: AppState,
    chain_id: String,
    id: String,
) {
    let Ok(run_id) = RunId::parse(&id) else {
        return;
    };
    loop {
        if zustand
            .warteschlange
            .innere
            .lock()
            .await
            .get(&chain_id)
            .and_then(KettenQueueZustand::ziel)
            != Some(id.as_str())
        {
            return;
        }
        let daten = zustand.daten.clone();
        let run_id = run_id.clone();
        let abgeschlossen = tokio::task::spawn_blocking(move || {
            let ledger = ledger_lesen(&daten).ok()??;
            let zustand = ledger.zustand(&run_id).ok()?.zustand;
            ist_terminal_zustand(&zustand).then_some(zustand == "succeeded")
        })
        .await
        .ok()
        .flatten();
        if let Some(erfolg) = abgeschlossen {
            warteschlange_nach_laufende(&zustand, &id, erfolg).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub(super) async fn warteschlange_nach_laufende(zustand: &AppState, id: &str, exit_ok: bool) {
    let Ok(run_id) = RunId::parse(id) else {
        return;
    };
    let daten = zustand.daten.clone();
    let rid = run_id.clone();
    let lauf_info = tokio::task::spawn_blocking(move || {
        let ledger = ledger_lesen(&daten).ok()??;
        let lauf = ledger.zustand(&rid).ok()?;
        let chain_id = vorfahren_ids(&ledger, &rid)
            .ok()
            .and_then(|k| k.into_iter().next())
            .unwrap_or_else(|| rid.as_str().to_owned());
        Some((chain_id, lauf.zustand))
    })
    .await
    .ok()
    .flatten();
    let Some((chain_id, lauf_zustand)) = lauf_info else {
        warteschlange_stoppen(zustand, id, id).await;
        return;
    };
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    if zustand.warteschlange.unterbrochen_verbrauchen(id) {
        return;
    }
    let regulaer_ok = exit_ok && lauf_zustand == "succeeded";
    if !regulaer_ok {
        warteschlange_stoppen(zustand, &chain_id, id).await;
        return;
    }
    let eintrag = {
        let mut karte = zustand.warteschlange.innere.lock().await;
        karte
            .get_mut(&chain_id)
            .filter(|q| q.ziel() == Some(id))
            .and_then(|q| q.eintraege.pop_front())
    };
    let Some(eintrag) = eintrag else {
        return;
    };
    const QUEUE_PFAD: &str = "/api/runs/follow-up/queued";
    let plan = match folge_vorbereiten(zustand, &run_id, id, &eintrag.formular, QUEUE_PFAD).await {
        Ok(plan) => plan,
        Err(_) => {
            let mut karte = zustand.warteschlange.innere.lock().await;
            let q = karte.entry(chain_id).or_default();
            q.eintraege.clear();
            q.hinweis =
                Some("Queue stopped because the next prompt could not be prepared.".to_owned());
            return;
        }
    };
    if let Ok(neue_id) = starte_lauf_kind_intern(zustand, plan, QUEUE_PFAD).await {
        zustand
            .warteschlange
            .ziel_weitersetzen(&chain_id, &neue_id, None)
            .await;
    } else {
        let mut karte = zustand.warteschlange.innere.lock().await;
        let q = karte.entry(chain_id).or_default();
        q.eintraege.clear();
        q.hinweis = Some("Queue stopped because the next prompt could not be started.".to_owned());
    }
}
