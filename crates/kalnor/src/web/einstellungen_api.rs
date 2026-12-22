//! Einstellungen, Anbieter-Registry, lokale Server und Kontingente
//! (`/api/backends`, `/api/settings/*`, `/api/providers/*`, `/api/local/servers*`, `/api/quotas`).

#[allow(unused_imports)]
use super::*;

pub(super) async fn backends(State(zustand): State<AppState>) -> Response {
    let mut backends = modelle::backend_liste(&zustand.preise).await;
    let kontingente = zustand.kontingente.cache();
    for backend in &mut backends {
        if let Some(quota) = kontingente
            .backends
            .iter()
            .find(|quota| backend["backend"] == quota.backend)
        {
            backend["quota"] = json!(quota);
            if quota.status == "empty" {
                backend["startable"] = json!(false);
                backend["reason"] = json!("Guthaben leer");
            }
        }
    }
    Json(backends).into_response()
}

/// Query von `GET /api/settings`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EinstellungenQuery {
    pub(super) refresh: Option<String>,
}

/// `GET /api/settings`: Lagebild der Einstellungen (Backends, Schluessel, Abos, lokale Server,
/// Hinweise mit Hilfeschritten). Rein lesend und ohne Netz zu einem Anbieter: Abo- und
/// Schluesselzustand stammen aus dem Ledger, nie aus `Kontingente::laden`. `refresh=1` leert nur
/// den Versionscache. Das JSON enthaelt nie Pfade, Schluessel oder Rohantworten.
pub(super) async fn einstellungen(
    State(zustand): State<AppState>,
    Query(query): Query<EinstellungenQuery>,
) -> Response {
    if query
        .refresh
        .as_deref()
        .is_some_and(|wert| !matches!(wert, "0" | "1"))
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: refresh");
    }
    let daten = zustand.daten.clone();
    let refresh = query.refresh.as_deref() == Some("1");
    match tokio::task::spawn_blocking(move || {
        crate::einstellungen::uebersicht::erzeugen(&daten, refresh)
    })
    .await
    {
        Ok(lagebild) => Json(lagebild.json).into_response(),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Einstellungen konnten nicht gelesen werden",
        ),
    }
}

/// Query von `GET /api/settings/hardware`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HardwareQuery {
    pub(super) gpu: Option<u32>,
    pub(super) refresh: Option<String>,
}

/// `GET /api/settings/hardware`: GPUs mit Treiber und Belegung, RAM, CPU, freier Platz je
/// Ablage und VRAM-Budget fuer Modelle. Rein lesend (`nvidia-smi` laeuft ueber den
/// Sondenlaeufer); das JSON enthaelt nie Pfade. `gpu` waehlt die GPU des Budgets (0 bis 15),
/// `refresh=1` umgeht den kurzen Zwischenspeicher.
pub(super) async fn einstellungen_hardware(Query(query): Query<HardwareQuery>) -> Response {
    if query
        .refresh
        .as_deref()
        .is_some_and(|wert| !matches!(wert, "0" | "1"))
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: refresh");
    }
    let gpu = query.gpu.unwrap_or(0);
    if gpu > 15 {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: gpu");
    }
    let refresh = query.refresh.as_deref() == Some("1");
    match tokio::task::spawn_blocking(move || {
        crate::einstellungen::hardware::erkennen_gespeichert(gpu, refresh)
    })
    .await
    {
        Ok(bild) => Json(bild.json()).into_response(),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Hardware konnte nicht gelesen werden",
        ),
    }
}

pub(super) fn json_fehler_code(status: StatusCode, koerper: Value) -> Response {
    let mut antwort = (status, Json(koerper)).into_response();
    setze_sicherheits_header(antwort.headers_mut());
    antwort
}

/// Mindestabstand zwischen zwei Schluesselproben desselben Backends.
pub(super) const PRUEFUNG_ABSTAND: Duration = Duration::from_secs(15);

/// Stand der Proben je Backend: laeuft eine, und wann endete die letzte Abfrage.
#[derive(Default)]
pub(super) struct PruefStand {
    pub(super) laeuft: bool,
    pub(super) zuletzt: Option<std::time::Instant>,
}

pub(super) fn pruef_staende() -> &'static Mutex<BTreeMap<String, PruefStand>> {
    static STAENDE: Mutex<BTreeMap<String, PruefStand>> = Mutex::new(BTreeMap::new());
    &STAENDE
}

/// Gibt die Sperre eines Backends frei; `abgefragt` merkt den Zeitpunkt fuer den Mindestabstand.
pub(super) struct PruefSperre {
    pub(super) backend: String,
    pub(super) abgefragt: bool,
}

impl Drop for PruefSperre {
    fn drop(&mut self) {
        if let Ok(mut staende) = pruef_staende().lock() {
            let stand = staende.entry(self.backend.clone()).or_default();
            stand.laeuft = false;
            if self.abgefragt {
                stand.zuletzt = Some(std::time::Instant::now());
            }
        }
    }
}

/// Reserviert die Probe fuer `backend`: keine parallelen Proben, Mindestabstand
/// [`PRUEFUNG_ABSTAND`]. Fehler: Wartezeit in Sekunden bis zur naechsten moeglichen Probe.
pub(super) fn pruefung_reservieren(backend: &str) -> Result<PruefSperre, u64> {
    let mut staende = pruef_staende().lock().unwrap_or_else(|e| e.into_inner());
    let stand = staende.entry(backend.to_owned()).or_default();
    if stand.laeuft {
        return Err(PRUEFUNG_ABSTAND.as_secs());
    }
    if let Some(zuletzt) = stand.zuletzt
        && zuletzt.elapsed() < PRUEFUNG_ABSTAND
    {
        return Err((PRUEFUNG_ABSTAND - zuletzt.elapsed()).as_secs() + 1);
    }
    stand.laeuft = true;
    Ok(PruefSperre {
        backend: backend.to_owned(),
        abgefragt: false,
    })
}

/// `POST /api/settings/backends/{backend}/check`: Schluesselprobe bzw. Codex-Verbindung fuer
/// genau dieses Backend. 200 mit Kategorie; 409 `override_active` (Basis-URL ueberschrieben:
/// der Schluessel ginge an einen anderen Host) oder `key_missing`; 422 ohne Probe fuer das
/// Backend; 429 `check_busy` (Probe laeuft oder Mindestabstand von 15 s je Backend, mit
/// `Retry-After`). Schreibt eine Beobachtung ins Ledger (darum POST) und eine Audit-Zeile ohne
/// Werte. Abgelehnte Proben haben dieselbe JSON-Form wie `kalnor settings check --json`.
pub(super) async fn einstellungen_pruefung(
    State(zustand): State<AppState>,
    AxumPfad(backend): AxumPfad<String>,
) -> Response {
    use crate::einstellungen::uebersicht as ue;
    use crate::kontingente::{ProbeAblehnung, pruefen};
    const PFAD: &str = "/api/settings/backends/{backend}/check";
    if backend.len() > 32 || !ue::backend_bekannt(&backend) {
        audit_abgewiesen(&zustand, StatusCode::NOT_FOUND, "Backend unbekannt", PFAD);
        return json_fehler_code(
            StatusCode::NOT_FOUND,
            ue::fehler_json(&backend, "backend_unknown", "Backend unbekannt"),
        );
    }
    let mut sperre = match pruefung_reservieren(&backend) {
        Ok(sperre) => sperre,
        Err(warte) => {
            audit_lokal(&zustand, "settings_check", "check_busy", &backend, None);
            let mut antwort = json_fehler_code(
                StatusCode::TOO_MANY_REQUESTS,
                ue::fehler_json(
                    &backend,
                    "check_busy",
                    "Für dieses Backend läuft eine Prüfung oder die letzte war eben erst; später erneut prüfen.",
                ),
            );
            if let Ok(wert) = warte.to_string().parse() {
                antwort.headers_mut().insert("Retry-After", wert);
            }
            return antwort;
        }
    };
    let daten = zustand.daten.clone();
    let name = backend.clone();
    let ergebnis = tokio::task::spawn_blocking(move || pruefen(&daten, &name)).await;
    match ergebnis {
        Ok(Ok(ergebnis)) => {
            sperre.abgefragt = true;
            audit_lokal(
                &zustand,
                "settings_check",
                ergebnis.kategorie.name(),
                &backend,
                None,
            );
            Json(ue::probe_json(&ergebnis)).into_response()
        }
        Ok(Err(ablehnung)) => {
            audit_lokal(&zustand, "settings_check", ablehnung.code(), &backend, None);
            let status = match ablehnung {
                ProbeAblehnung::NichtUnterstuetzt => StatusCode::UNPROCESSABLE_ENTITY,
                ProbeAblehnung::UeberschreibungAktiv | ProbeAblehnung::SchluesselFehlt => {
                    StatusCode::CONFLICT
                }
                ProbeAblehnung::Speichern => StatusCode::INTERNAL_SERVER_ERROR,
            };
            json_fehler_code(status, ue::ablehnung_json(&backend, ablehnung))
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Die Prüfung konnte nicht ausgeführt werden",
        ),
    }
}

/// Laedt die Anbieter-Ansicht (Registry mit Override, Preise, Router-Politik, Umfeld) fuer
/// eine Anfrage frisch: offline, ohne Schreiben. Ein Fehler der Registry ist `Err(text)`;
/// der Text nennt Ort und Regel, nie einen Wert aus der Datei.
pub(super) async fn anbieter_ansicht() -> Result<crate::anbieter::Ansicht, String> {
    tokio::task::spawn_blocking(crate::anbieter::Ansicht::laden)
        .await
        .unwrap_or_else(|_| Err("Anbieter-Registry konnte nicht geladen werden".to_owned()))
}

pub(super) fn anbieter_fehler(zustand: &AppState, pfad: &str, text: &str) -> Response {
    audit_fehler(zustand, "provider_registry", text, Some(pfad));
    json_fehler(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("Die Anbieter-Registry ist nicht nutzbar: {text}"),
    )
}

/// `GET /api/providers`: dasselbe JSON wie `kalnor provider list --json` (nur Host, nie die
/// volle URL, nie ein Schluessel). Rein lesend, die Datei wird je Anfrage frisch gelesen
/// (eigene Eintraege sind laufbar, siehe `crate::backend`).
pub(super) async fn anbieter_liste(State(zustand): State<AppState>) -> Response {
    match anbieter_ansicht().await {
        Ok(ansicht) => Json(ansicht.liste_json()).into_response(),
        Err(text) => anbieter_fehler(&zustand, "/api/providers", &text),
    }
}

/// `GET /api/providers/check`: dasselbe JSON wie `kalnor provider check --json`. Eine
/// ungueltige Registry ist hier ein Ergebnis (`ok: false`), kein Serverfehler.
pub(super) async fn anbieter_pruefung() -> Response {
    match anbieter_ansicht().await {
        Ok(ansicht) => Json(ansicht.pruefung_json()).into_response(),
        Err(text) => Json(crate::anbieter::pruefung_fehler_json(&text)).into_response(),
    }
}

/// `GET /api/providers/{id}`: dasselbe JSON wie `kalnor provider show ID --json`.
pub(super) async fn anbieter_zeige(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    match anbieter_ansicht().await {
        Ok(ansicht) => match ansicht.zeige_json(&id) {
            Some(wert) => Json(wert).into_response(),
            None => json_fehler(StatusCode::NOT_FOUND, "Anbieter unbekannt"),
        },
        Err(text) => anbieter_fehler(&zustand, "/api/providers/{id}", &text),
    }
}

/// `GET /api/local/servers`: lokale Server mit Zustand und Modellen.
pub(super) async fn lokal_liste() -> Response {
    match tokio::task::spawn_blocking(lokal::status_alle_fuer_web).await {
        Ok(Ok(stati)) => Json(lokal::liste_json(&stati)).into_response(),
        Ok(Err(fehler)) => llama::fehler_ohne_freitext(&fehler),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Lokale Server konnten nicht abgefragt werden",
        ),
    }
}

/// Formular-JSON von `POST /api/local/servers`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LokalFormular {
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) base_url: String,
    /// Einen vorhandenen Server gleichen Namens ersetzen (E12); sonst Antwort 409.
    #[serde(default)]
    pub(super) replace: bool,
}

/// `POST /api/local/servers`: Server eintragen (nur Loopback).
pub(super) async fn lokal_hinzu(
    State(zustand): State<AppState>,
    koerper: Result<Json<LokalFormular>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/local/servers";
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let server = lokal::Server {
        name: formular.name,
        kind: formular.kind,
        base_url: formular.base_url,
        managed: None,
    };
    if let Err(grund) = server.pruefen() {
        audit_lokal(
            &zustand,
            "local_add",
            "rejected",
            &server.name,
            Some(("reason", "Server ungültig")),
        );
        return json_fehler(StatusCode::BAD_REQUEST, grund);
    }
    let name = server.name.clone();
    let ersetzen = formular.replace;
    let anlegen = move || lokal::hinzufuegen(server, ersetzen);
    match tokio::task::spawn_blocking(anlegen).await {
        Ok(Err(lokal::HinzuFehler::Existiert(_))) => {
            audit_lokal(
                &zustand,
                "local_add",
                "rejected",
                &name,
                Some(("reason", "Server existiert bereits")),
            );
            json_fehler(
                StatusCode::CONFLICT,
                "Ein Server mit diesem Namen existiert bereits; zum Ersetzen „Vorhandenen ersetzen“ ankreuzen",
            )
        }
        Ok(Err(lokal::HinzuFehler::Anderer(fehler))) => {
            audit_lokal_fehler(&zustand, "local_add", &name, Some(&fehler));
            if let crate::fehler::Fehler::Schreiben(f) = &fehler {
                return schreiben::schreib_antwort(f);
            }
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server konnte nicht gespeichert werden",
            )
        }
        Ok(Ok(_)) => {
            audit_lokal(&zustand, "local_add", "ok", &name, None);
            Json(json!({"ok": true})).into_response()
        }
        Err(_) => {
            audit_lokal_fehler(&zustand, "local_add", &name, None);
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server konnte nicht gespeichert werden",
            )
        }
    }
}

/// `POST /api/local/servers/{name}/remove`: Server austragen.
pub(super) async fn lokal_weg(
    State(zustand): State<AppState>,
    AxumPfad(name): AxumPfad<String>,
) -> Response {
    let gesucht = name.clone();
    let entfernen = move || {
        // Ein laufender verwalteter Server wird zuerst angehalten.
        if crate::llama::lauf::server_laden(&name).is_ok_and(|s| s.managed.is_some()) {
            crate::llama::lauf::stop(&name)?;
        }
        lokal::entfernen(&name)
    };
    match tokio::task::spawn_blocking(entfernen).await {
        Ok(Ok(true)) => {
            audit_lokal(&zustand, "local_remove", "ok", &gesucht, None);
            Json(json!({"ok": true})).into_response()
        }
        Ok(Ok(false)) => {
            audit_lokal(
                &zustand,
                "local_remove",
                "rejected",
                &gesucht,
                Some(("reason", "Server nicht in der Konfiguration")),
            );
            json_fehler(StatusCode::NOT_FOUND, "Server nicht in der Konfiguration")
        }
        Ok(Err(fehler)) => {
            audit_lokal_fehler(&zustand, "local_remove", &gesucht, Some(&fehler));
            if let crate::fehler::Fehler::Schreiben(f) = &fehler {
                return schreiben::schreib_antwort(f);
            }
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server konnte nicht entfernt werden",
            )
        }
        Err(_) => {
            audit_lokal_fehler(&zustand, "local_remove", &gesucht, None);
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server konnte nicht entfernt werden",
            )
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KontingenteQuery {
    pub(super) refresh: Option<String>,
}

pub(super) async fn kontingente(
    State(zustand): State<AppState>,
    Query(query): Query<KontingenteQuery>,
) -> Response {
    if query
        .refresh
        .as_deref()
        .is_some_and(|wert| !matches!(wert, "0" | "1"))
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: refresh");
    }
    let quelle = zustand.kontingente.clone();
    match tokio::task::spawn_blocking(move || quelle.laden(query.refresh.as_deref() == Some("1")))
        .await
    {
        Ok(Ok(snapshot)) => Json(snapshot).into_response(),
        // Der Grund steht in der Meldung (gefiltert, ohne Geheimnisse).
        Ok(Err(fehler)) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Kontingente konnten nicht geladen werden: {fehler}"),
        ),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Kontingente konnten nicht geladen werden",
        ),
    }
}
