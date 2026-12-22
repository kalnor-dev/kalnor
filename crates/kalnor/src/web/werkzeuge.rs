//! Werkzeugkatalog und Freigaben der Arbeitsflaeche: MCP-Auswahl und Skills im
//! Dialog "Neuer Lauf", `GET /api/catalog` und `POST /api/runs/{id}/approvals/{aid}`.
//! Alle Entscheidungen laufen ueber dieselben Kernfunktionen wie die CLI.

use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use kalnor_protokoll::{FreigabeEntscheidung, RunId};
use kalnor_provider::freigabe::{self, FreigabeFehler};

use super::{AppState, allgemein, audit_abgewiesen, audit_lokal, json_fehler};
use crate::backend::Backend;
use crate::werkzeugsatz::{Auswahl, SkillAuswahl, Werkzeugsatz};
use kalnor_desktop::fenster::{Fenster, titel_bereinigt};
use kalnor_desktop::installiert::InstallierteApp;
use kalnor_desktop::konfig::{AppTabelle, AppZustand, Konfig, SperrModus, tabelle_aus_wert};
#[cfg(target_os = "linux")]
use kalnor_desktop::kwin::Kwin;
use kalnor_desktop::sperre::fenster_einstufen;

/// Feld `skills`: `"all"`, `"none"` oder eine Liste von Namen.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum SkillsFeld {
    Text(String),
    Liste(Vec<String>),
}

/// MCP- und Skill-Auswahl eines Laufs aus dem Formular.
#[derive(Debug, Clone, Default)]
pub(super) struct WerkzeugWahl {
    pub mcp: Vec<String>,
    pub mcp_schreiben: Vec<String>,
    pub risiko: bool,
    pub skills: Option<String>,
    /// Recherche-Modus (Gespraech ohne Projekt): genau `playwrightIsolated` mit fester
    /// Werkzeugliste, `--research-browser` statt `--mcp`.
    pub recherche: bool,
    /// Zustimmung zum Auftrag fuer den Desktop (App-ID, Minuten): `--desktop-session`.
    /// Gilt nur fuer diesen Lauf; ein Folgeauftrag erbt sie nie.
    pub desktop: Option<(String, u32)>,
    /// Zielgebundene Sitzungsfreigabe fuer einen MCP-Server (Server, Ziel, Minuten).
    pub target: Option<(String, String, u32)>,
}

/// Feld `desktop_session` des Formulars: genau eine App, Dauer in Minuten.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopFormular {
    app_id: String,
    minutes: u32,
}

/// Feld `target_session` des Formulars: genau ein MCP-Server, genau ein Ziel, Dauer in Minuten.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ZielFormular {
    server: String,
    target: String,
    minutes: u32,
}

impl WerkzeugWahl {
    /// Uebernimmt die Sitzungsfreigabe des Formulars; Ergebnis ist der Feldname bei Fehler.
    /// Verlangt den Server `desktop` als gewaehlt und schreibend, claude oder codex.
    pub(super) fn desktop_setzen(
        &mut self,
        feld: Option<DesktopFormular>,
        backend: Backend,
    ) -> Result<(), &'static str> {
        let Some(f) = feld else {
            return Ok(());
        };
        let server = crate::werkzeugsatz::DESKTOP_SERVER;
        if backend.ist_provider()
            || !self.mcp.iter().any(|m| m == server)
            || !self.mcp_schreiben.iter().any(|m| m == server)
            || !(1..=60).contains(&f.minutes)
            || crate::werkzeugsatz::DesktopSitzung::app_pruefen(&f.app_id).is_err()
            || crate::werkzeugsatz::DesktopSitzung::sperre_pruefen(&f.app_id).is_err()
        {
            return Err("desktop_session");
        }
        self.desktop = Some((f.app_id.trim().to_lowercase(), f.minutes));
        Ok(())
    }

    /// Uebernimmt die zielgebundene Sitzungsfreigabe (`target_session`) des Formulars.
    pub(super) fn target_setzen(
        &mut self,
        feld: Option<ZielFormular>,
        backend: Backend,
    ) -> Result<(), &'static str> {
        let Some(f) = feld else {
            return Ok(());
        };
        let server = f.server.trim();
        let ziel = f.target.trim();
        if backend.ist_provider()
            || !self.mcp.iter().any(|m| m == server)
            || !self.mcp_schreiben.iter().any(|m| m == server)
            || !(1..=60).contains(&f.minutes)
            || crate::werkzeugsatz::ZielSitzung::server_pruefen(server).is_err()
            || crate::werkzeugsatz::ZielSitzung::ziel_pruefen(ziel).is_err()
        {
            return Err("target_session");
        }
        self.target = Some((server.to_owned(), ziel.to_owned(), f.minutes));
        Ok(())
    }
}

impl WerkzeugWahl {
    /// Prueft Namen und Formen; Ergebnis ist der Name des fehlerhaften Feldes.
    pub(super) fn aus_formular(
        mcp: Vec<String>,
        mcp_schreiben: Vec<String>,
        risiko: bool,
        skills: Option<SkillsFeld>,
        backend: Backend,
    ) -> Result<Self, &'static str> {
        let name_ok = |n: &String| {
            (1..=64).contains(&n.len())
                && !n.starts_with('-')
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        };
        if mcp.len() > 64 || !mcp.iter().all(name_ok) {
            return Err("mcp");
        }
        if mcp_schreiben.len() > 64 || !mcp_schreiben.iter().all(name_ok) {
            return Err("mcp_write");
        }
        if mcp_schreiben.iter().any(|n| !mcp.contains(n)) {
            return Err("mcp_write");
        }
        if risiko && mcp.is_empty() {
            return Err("allow_risk");
        }
        let skills = match skills {
            None => None,
            Some(SkillsFeld::Text(text)) => {
                if text == "all" || text == "none" {
                    Some(text)
                } else {
                    return Err("skills");
                }
            }
            Some(SkillsFeld::Liste(liste)) => {
                if liste.len() > 256
                    || liste.iter().any(|n| {
                        n.is_empty()
                            || n.contains(',')
                            || n.starts_with('-')
                            || n.contains('\0')
                            || n.len() > 128
                    })
                {
                    return Err("skills");
                }
                Some(liste.join(","))
            }
        };
        let _ = backend;
        Ok(Self {
            mcp,
            mcp_schreiben,
            risiko,
            skills,
            recherche: false,
            desktop: None,
            target: None,
        })
    }

    /// Auswahl des Vorlaufs aus dem vertrauenswuerdigen Ledger (`run_started`).
    /// Fail-closed: ist ein Feld nicht lesbar, gibt es weder MCP-Server noch Skills.
    pub(super) fn vom_vorlauf(gestartet: &kalnor_protokoll::ereignis::LaufGestartet) -> Self {
        let skills = match &gestartet.skills {
            None => Some(None),
            Some(serde_json::Value::String(t)) if t == "all" || t == "none" => {
                Some(Some(t.clone()))
            }
            Some(serde_json::Value::Array(l)) if l.is_empty() => Some(Some("none".to_owned())),
            Some(serde_json::Value::Array(l)) if l.iter().all(|x| x.is_string()) => Some(Some(
                l.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            )),
            Some(_) => None,
        };
        match skills {
            Some(skills) => Self {
                mcp: gestartet.mcp.clone().unwrap_or_default(),
                mcp_schreiben: gestartet.mcp_write.clone().unwrap_or_default(),
                risiko: gestartet.allow_risk.unwrap_or(false),
                skills,
                recherche: false,
                desktop: None,
                target: None,
            },
            None => {
                eprintln!(
                    "Hinweis: Werkzeugauswahl des Vorlaufs nicht lesbar; Folgeauftrag ohne MCP und Skills"
                );
                Self {
                    skills: Some("none".to_owned()),
                    ..Self::default()
                }
            }
        }
    }

    fn auswahl(&self, backend: Backend) -> Auswahl {
        if self.recherche {
            return Auswahl {
                mcp: vec![crate::recherche::SERVER.to_owned()],
                skills: SkillAuswahl::Keine,
                recherche: true,
                ..Auswahl::default()
            };
        }
        Auswahl {
            mcp: self.mcp.clone(),
            mcp_schreiben: self.mcp_schreiben.clone(),
            risiko_erlauben: self.risiko,
            // Provider: ohne Angabe alle Skills; claude und codex bekommen nur, was gewaehlt ist.
            skills: if backend.ist_provider() || self.skills.is_some() {
                SkillAuswahl::parsen(self.skills.as_deref())
            } else {
                SkillAuswahl::Keine
            },
            // Befehle haben auf keiner Stufe Netz (Websuche in codex ist abgeschaltet).
            lauf_hat_netz: false,
            skill_pfade_zeigen: false,
            recherche: self.recherche,
            wissen: None,
        }
    }

    /// Prueft Auswahl, Einstufung und Trifecta-Regel, ohne etwas zu starten.
    pub(super) async fn pruefen(
        &self,
        backend: Backend,
        cwd: &std::path::Path,
    ) -> Result<(), String> {
        if self.mcp.is_empty() && self.skills.is_none() && !self.recherche {
            return Ok(());
        }
        let auswahl = self.auswahl(backend);
        let cwd = cwd.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let satz = Werkzeugsatz::vorbereiten(&auswahl, backend.klasse(), PathBuf::new())
                .map_err(|fehler| fehler.to_string())?;
            // claude und codex bekommen den Broker: der Datenordner darf sich nicht mit
            // dem ueberschneiden, was das Modell schreiben kann.
            // Gespraech ohne Projekt (cwd noch leer): der Ordner entsteht erst spaeter, `run` prueft
            // ihn dann mit `schreibwurzeln_pruefen`.
            if satz.is_some() && !backend.ist_provider() && !cwd.as_os_str().is_empty() {
                let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
                crate::konfig::schreibwurzeln_pruefen(&cwd).map_err(|fehler| fehler.to_string())?;
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|_| Err("Prüfung fehlgeschlagen".to_owned()))
    }

    /// Ob keine Server und keine Skills gewaehlt sind.
    pub(super) fn ist_leer(&self) -> bool {
        self.mcp.is_empty()
            && self.mcp_schreiben.is_empty()
            && !self.risiko
            && self.desktop.is_none()
            && self.target.is_none()
            && self.skills.is_none()
    }

    /// Haengt die Optionen an den `kalnor run`-Aufruf.
    pub(super) fn argumente(&self, befehl: &mut tokio::process::Command) {
        if self.recherche {
            befehl.arg("--research-browser");
            return;
        }
        if !self.mcp.is_empty() {
            befehl.arg("--mcp").arg(self.mcp.join(","));
        }
        if !self.mcp_schreiben.is_empty() {
            befehl.arg("--mcp-write").arg(self.mcp_schreiben.join(","));
            // Ohne Terminal entscheidet die Arbeitsflaeche (oder `kalnor approve`).
            befehl.arg("--approval-external");
        }
        if self.risiko {
            befehl.arg("--mcp-allow-risk");
        }
        if let Some((app, minuten)) = &self.desktop {
            befehl
                .arg("--desktop-session")
                .arg(app)
                .arg("--desktop-minutes")
                .arg(minuten.to_string());
        }
        if let Some((server, ziel, minuten)) = &self.target {
            befehl
                .arg("--target-session")
                .arg(format!("{server}:{ziel}"))
                .arg("--target-minutes")
                .arg(minuten.to_string());
        }
        if let Some(skills) = &self.skills {
            befehl.arg("--skills").arg(skills);
        }
    }
}

/// `GET /api/catalog`: MCP-Server (mit Einstufung) und Skills.
pub(super) async fn katalog() -> Response {
    match tokio::task::spawn_blocking(crate::katalog::uebersicht).await {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(fehler)) => json_fehler(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Katalog nicht verfügbar: {fehler}"),
        ),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EntscheidungFormular {
    decision: String,
}

/// `POST /api/runs/{id}/approvals/{aid}`: Freigabe erlauben oder ablehnen.
pub(super) async fn freigabe_entscheiden(
    State(zustand): State<AppState>,
    AxumPfad((id, aid)): AxumPfad<(String, String)>,
    koerper: Result<Json<EntscheidungFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/approvals/{aid}");
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: body");
    };
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    };
    if !freigabe::id_gueltig(&aid) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Freigabe-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: approval_id");
    }
    let entscheidung = match formular.decision.as_str() {
        "allow" => FreigabeEntscheidung::Allow,
        "deny" => FreigabeEntscheidung::Deny,
        _ => {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "decision ungültig",
                &pfad,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: decision");
        }
    };
    let daten = zustand.daten.clone();
    let aid_arbeit = aid.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        freigabe::entscheiden(&daten, &run_id, &aid_arbeit, entscheidung, "web")
    })
    .await;
    match ergebnis {
        Ok(Ok(())) => Json(json!({
            "run_id": id,
            "approval_id": aid,
            "decision": formular.decision
        }))
        .into_response(),
        Ok(Err(FreigabeFehler::Unbekannt)) => {
            json_fehler(StatusCode::NOT_FOUND, "Keine offene Freigabe mit dieser ID")
        }
        Ok(Err(FreigabeFehler::SchonEntschieden)) => json_fehler(
            StatusCode::CONFLICT,
            "Die Freigabe wurde bereits entschieden",
        ),
        Ok(Err(_)) | Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kalnor_protokoll::Wert;
    use kalnor_protokoll::ereignis::LaufGestartet;
    use serde_json::json;

    fn gestartet(skills: Option<serde_json::Value>) -> LaufGestartet {
        LaufGestartet {
            backend: "local".into(),
            session_id: Wert::Unbekannt,
            model: Wert::Unbekannt,
            cwd: Wert::Unbekannt,
            server: None,
            server_kind: None,
            reasoning: None,
            mcp: Some(vec!["a".into()]),
            mcp_write: Some(vec!["a".into()]),
            allow_risk: Some(true),
            skills,
            workcopy_id: None,
            effort: None,
        }
    }

    #[test]
    fn zielbindung_bewahrt_grossschreibung_bis_zum_cli_argument() {
        let mut wahl = WerkzeugWahl::vom_vorlauf(&gestartet(None));
        wahl.target_setzen(
            Some(ZielFormular {
                server: "a".into(),
                target: "GerAet-1".into(),
                minutes: 1,
            }),
            Backend::Claude,
        )
        .unwrap();
        let mut befehl = tokio::process::Command::new("kalnor");
        wahl.argumente(&mut befehl);
        assert!(befehl.as_std().get_args().any(|arg| arg == "a:GerAet-1"));
    }

    #[test]
    fn folgeauftrag_uebernimmt_auswahl_aus_dem_ledger_und_ist_fail_closed() {
        let w = WerkzeugWahl::vom_vorlauf(&gestartet(Some(json!(["x", "y"]))));
        assert_eq!(
            (w.mcp, w.mcp_schreiben, w.risiko),
            (vec!["a".to_owned()], vec!["a".to_owned()], true)
        );
        assert_eq!(w.skills.as_deref(), Some("x,y"));
        assert_eq!(
            WerkzeugWahl::vom_vorlauf(&gestartet(Some(json!("none"))))
                .skills
                .as_deref(),
            Some("none")
        );
        assert_eq!(WerkzeugWahl::vom_vorlauf(&gestartet(None)).skills, None);
        // Unlesbare Auswahl: keine Server, keine Skills.
        for kaputt in [json!(42), json!(["x", 1]), json!("alle")] {
            let w = WerkzeugWahl::vom_vorlauf(&gestartet(Some(kaputt)));
            assert!(w.mcp.is_empty() && w.mcp_schreiben.is_empty() && !w.risiko);
            assert_eq!(w.skills.as_deref(), Some("none"));
        }
    }
}

/// `GET /api/settings/research`: `{enabled}` (Recherche im Browser in Gesprächen ohne Projekt).
pub(super) async fn recherche_lesen() -> Response {
    match tokio::task::spawn_blocking(allgemein::recherche_erlaubt).await {
        Ok(an) => Json(json!({"enabled": an})).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// Tolerante Sicht auf `desktop.v1.json` fuer Chip und Einstellungen. Fail-closed: fehlende,
/// unlesbare oder ungueltige Datei, fehlender Schalter oder unbekannter Modus heissen aus.
/// Einzelne falsche Eintraege fallen weg. Alte Felder werden in die App-Tabelle ueberfuehrt
/// (Widerspruch: gesperrt). Massgeblich bleibt der Server selbst.
struct DesktopSicht {
    an: bool,
    modus: SperrModus,
    tabelle: AppTabelle,
    minuten: u32,
}

/// Wirksamer Modus einer Datei: ausdruecklich, sonst `allowlist` bei vorhandenem Feld
/// `allowlist` (bestehende Dateien aendern ihr Verhalten nicht), sonst `sperrliste`.
fn modus_aus(wert: &serde_json::Value) -> Option<SperrModus> {
    match wert.get("modus") {
        None => Some(if wert.get("allowlist").is_some() {
            SperrModus::Allowlist
        } else {
            SperrModus::Sperrliste
        }),
        Some(serde_json::Value::String(m)) if m == "sperrliste" => Some(SperrModus::Sperrliste),
        Some(serde_json::Value::String(m)) if m == "allowlist" => Some(SperrModus::Allowlist),
        Some(_) => None,
    }
}

fn desktop_sicht() -> DesktopSicht {
    let aus = DesktopSicht {
        an: false,
        modus: SperrModus::Sperrliste,
        tabelle: AppTabelle::default(),
        minuten: 0,
    };
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join("desktop.v1.json")) else {
        return aus;
    };
    let Some(wert) = std::fs::read_to_string(datei)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return aus;
    };
    let Some(modus) = modus_aus(&wert) else {
        return aus;
    };
    // Dauer der Zustimmung: `zeitlimit_s` des Servers in Minuten (aufgerundet, 1 bis 60); Standard 10.
    let minuten = wert
        .get("zeitlimit_s")
        .and_then(serde_json::Value::as_u64)
        .map_or(10, |s| s.div_ceil(60).clamp(1, 60));
    DesktopSicht {
        an: wert.get("desktop_bedienen") == Some(&serde_json::Value::Bool(true)),
        modus,
        tabelle: tabelle_aus_wert(&wert, false).unwrap_or_default(),
        minuten: u32::try_from(minuten).unwrap_or(10),
    }
}

impl DesktopSicht {
    fn konfig(&self) -> Konfig {
        let mut k = Konfig::standard(PathBuf::new());
        k.desktop_bedienen = self.an;
        k.modus = self.modus;
        k.apps.clone_from(&self.tabelle.apps);
        k
    }
}

/// Installierte Apps, gecacht (die Ordner sind klein, aber nicht bei jedem Aufruf neu zu lesen).
fn installierte_apps() -> std::sync::Arc<Vec<InstallierteApp>> {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    type Eintrag = (Instant, Vec<PathBuf>, Arc<Vec<InstallierteApp>>);
    static CACHE: Mutex<Option<Eintrag>> = Mutex::new(None);
    let ordner = kalnor_desktop::installiert::standard_ordner();
    let Ok(mut c) = CACHE.lock() else {
        return Arc::new(kalnor_desktop::installiert::lesen(&ordner));
    };
    if let Some((t, o, liste)) = c.as_ref()
        && *o == ordner
        && t.elapsed() < Duration::from_secs(30)
    {
        return Arc::clone(liste);
    }
    let liste = Arc::new(kalnor_desktop::installiert::lesen(&ordner));
    *c = Some((Instant::now(), ordner, Arc::clone(&liste)));
    liste
}

/// Anzeigename einer App-ID aus den installierten Apps (ID oder Alias).
fn name_von(installiert: &[InstallierteApp], id: &str) -> Option<String> {
    installiert
        .iter()
        .find(|a| a.id == id || a.alias.as_deref() == Some(id))
        .map(|a| a.name.clone())
}

fn gruppen_json(gruppen: &[kalnor_desktop::sperre::Gruppe]) -> serde_json::Value {
    gruppen
        .iter()
        .map(|g| {
            let eintraege: Vec<_> = g
                .exakt
                .iter()
                .map(|k| json!({"key": k, "prefix": false}))
                .chain(g.praefix.iter().map(|k| json!({"key": k, "prefix": true})))
                .collect();
            json!({"name": g.name, "title": g.titel, "count": eintraege.len(), "entries": eintraege})
        })
        .collect()
}

/// Tabellenzeilen fuer die Oberflaeche: `{app_id, state, name}`.
fn tabelle_json(d: &DesktopSicht, installiert: &[InstallierteApp]) -> Vec<serde_json::Value> {
    d.tabelle
        .apps
        .iter()
        .map(|(id, z)| json!({"app_id": id, "state": z.name(), "name": name_von(installiert, id)}))
        .collect()
}

fn desktop_zustand_json(d: &DesktopSicht) -> serde_json::Value {
    let installiert = installierte_apps();
    json!({
        "enabled": d.an,
        "mode": d.modus.name(),
        "minutes": if d.an { d.minuten } else { 0 },
        "apps": tabelle_json(d, &installiert),
        "conflicts": d.tabelle.widerspruch,
        "discarded": d.tabelle.verworfen,
        "legacy": d.tabelle.altformat,
    })
}

/// `GET /api/settings/desktop`: `{enabled, mode, minutes, apps, conflicts, discarded, legacy, fixed, preset}`.
/// `apps` ist die eine App-Tabelle (`state` erlaubt oder gesperrt); `conflicts` sind alte Widersprueche
/// (gelten als gesperrt), `discarded` alte Eintraege ohne Wirkung, `legacy` ein noch altes Dateiformat.
pub(super) async fn desktop_lesen() -> Response {
    match tokio::task::spawn_blocking(|| {
        let mut wert = desktop_zustand_json(&desktop_sicht());
        wert["fixed"] = gruppen_json(kalnor_desktop::sperre::FEST);
        wert["preset"] = gruppen_json(kalnor_desktop::sperre::VORGABE);
        wert
    })
    .await
    {
        Ok(w) => Json(w).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `GET /api/settings/desktop/installed`: `{apps: [{app_id, alias, name, icon, category, blocked, reason,
/// stage}]}` aus den `.desktop`-Dateien (ohne Exec-Zeilen), mit der Einstufung der zentralen Pruefung.
pub(super) async fn desktop_installiert_lesen() -> Response {
    let r = tokio::task::spawn_blocking(|| {
        let k = desktop_sicht().konfig();
        let liste = installierte_apps();
        let apps: Vec<_> = liste
            .iter()
            .map(|a| {
                let sperre = kalnor_desktop::sperre::app_pruefen(&k, &a.id)
                    .err()
                    .or_else(|| {
                        a.alias
                            .as_deref()
                            .and_then(|al| kalnor_desktop::sperre::app_pruefen(&k, al).err())
                    });
                json!({"app_id": a.id, "alias": a.alias, "name": a.name, "icon": a.icon,
                    "category": a.kategorie, "blocked": sperre.is_some(),
                    "reason": sperre.as_ref().map(|s| s.grund.clone()),
                    "stage": sperre.as_ref().map(|s| s.stufe.name())})
            })
            .collect();
        json!({"apps": apps})
    })
    .await;
    match r {
        Ok(w) => Json(w).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// Fensterliste: Testhaken `KALNOR_DESKTOP_FENSTER_DATEI` (JSON-Liste im Format der KWin-Antwort),
/// sonst KWin ueber den Session-Bus (kurze Frist). Fehler sind feste Texte.
async fn fenster_laden() -> Result<Vec<Fenster>, &'static str> {
    if let Some(datei) = std::env::var_os("KALNOR_DESKTOP_FENSTER_DATEI").filter(|d| !d.is_empty())
    {
        let text = std::fs::read_to_string(datei).map_err(|_| "Fensterliste nicht lesbar")?;
        return serde_json::from_str(&text).map_err(|_| "Fensterliste ungueltig");
    }
    #[cfg(target_os = "linux")]
    {
        let abfrage = async {
            let mut kwin = Kwin::verbinden().await?;
            kwin.fenster().await
        };
        match tokio::time::timeout(std::time::Duration::from_secs(5), abfrage).await {
            Ok(Ok(liste)) => Ok(liste),
            Ok(Err(_)) => Err("KWin nicht erreichbar"),
            Err(_) => Err("KWin antwortet nicht"),
        }
    }
    #[cfg(windows)]
    {
        kalnor_desktop::windows::fenster_liste().map_err(|_| "Fensterliste nicht lesbar")
    }
    #[cfg(target_os = "macos")]
    {
        kalnor_desktop::macos::fenster_liste().map_err(|_| "Fensterliste nicht lesbar")
    }
}

/// Laufende Apps aus der Fensterliste, je App-ID eine Zeile. Titel nur bei nicht gesperrten
/// Apps (Titel sind nicht vertrauenswuerdig und werden hier gekuerzt und bereinigt).
fn apps_einstufen(
    k: &Konfig,
    fenster: &[Fenster],
    installiert: &[InstallierteApp],
) -> Vec<serde_json::Value> {
    let mut apps: Vec<(
        String,
        usize,
        String,
        Option<kalnor_desktop::sperre::Sperre>,
    )> = Vec::new();
    for f in fenster {
        let e = fenster_einstufen(k, f);
        if e.app_id.is_empty() {
            continue;
        }
        if let Some(a) = apps.iter_mut().find(|a| a.0 == e.app_id) {
            a.1 += 1;
            if a.3.is_none() {
                a.3 = e.sperre;
            }
        } else {
            let titel: String = titel_bereinigt(&f.titel).chars().take(80).collect();
            apps.push((e.app_id, 1, titel, e.sperre));
        }
    }
    apps.sort_by(|a, b| a.0.cmp(&b.0));
    apps.truncate(100);
    apps.into_iter()
        .map(|(id, n, titel, sperre)| {
            json!({
                "app_id": id,
                "name": name_von(installiert, &id),
                "title": if sperre.is_some() { String::new() } else { titel },
                "windows": n,
                "blocked": sperre.is_some(),
                "reason": sperre.as_ref().map(|s| s.grund.clone()),
                "stage": sperre.as_ref().map(|s| s.stufe.name()),
            })
        })
        .collect()
}

/// `GET /api/settings/desktop/apps`: `{enabled, mode, available, apps}`: die laufenden Apps (KWin-Fenster)
/// mit Einstufung `blocked` samt `reason` und `stage` (`fest`, `vorgabe`, `eigene`, `allowlist`). Nur lesend.
pub(super) async fn desktop_apps_lesen() -> Response {
    let Ok(d) = tokio::task::spawn_blocking(desktop_sicht).await else {
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler");
    };
    let (verfuegbar, apps, grund) = match fenster_laden().await {
        Ok(liste) => (
            true,
            apps_einstufen(&d.konfig(), &liste, &installierte_apps()),
            None,
        ),
        Err(g) => (false, Vec::new(), Some(g)),
    };
    Json(
        json!({"enabled": d.an, "mode": d.modus.name(), "available": verfuegbar,
        "reason": grund, "apps": apps}),
    )
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppEintrag {
    app_id: String,
    state: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopEinstellung {
    enabled: Option<bool>,
    mode: Option<String>,
    /// Die ganze App-Tabelle (ersetzt die bisherige). Eine App darf nur einmal vorkommen.
    apps: Option<Vec<AppEintrag>>,
    /// Pflicht, sobald die Tabelle neu eine Vorgabe-Sperre auf `erlaubt` setzt.
    confirm_release: Option<bool>,
}

type Abgelehnt = (StatusCode, &'static str);

/// Prueft und normalisiert die gelieferte Tabelle: gueltige IDs, gueltige Zustaende, keine
/// Widersprueche (dieselbe App mit beiden Zustaenden), keine fest gesperrten Apps.
fn tabelle_pruefen(
    roh: &[AppEintrag],
) -> Result<std::collections::BTreeMap<String, AppZustand>, Abgelehnt> {
    use kalnor_desktop::sperre::fest_gesperrt;
    if roh.len() > 400 {
        return Err((StatusCode::BAD_REQUEST, "apps"));
    }
    let mut aus = std::collections::BTreeMap::new();
    for e in roh {
        let id = e.app_id.trim().to_lowercase();
        let zeichen_ok = id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b' '));
        if id.is_empty() || id.len() > 128 || !zeichen_ok {
            return Err((StatusCode::BAD_REQUEST, "apps"));
        }
        let Some(z) = AppZustand::aus_name(&e.state) else {
            return Err((StatusCode::BAD_REQUEST, "apps"));
        };
        if fest_gesperrt(&id).is_some() {
            return Err((StatusCode::BAD_REQUEST, "fest"));
        }
        if let Some(alt) = aus.insert(id, z)
            && alt != z
        {
            return Err((StatusCode::BAD_REQUEST, "widerspruch"));
        }
    }
    Ok(aus)
}

/// Schreibt die Einstellung in `desktop.v1.json` (atomar, 0600, alle anderen Felder bleiben). Immer im
/// neuen Format: die alten Felder `allowlist`, `sperrliste` und `vorgabe_freigeben` gehen in `apps` auf.
/// Eine vorhandene, aber ungueltige Datei wird nie ueberschrieben. Ergebnis: Namen der geaenderten Felder.
fn desktop_schreiben(f: &DesktopEinstellung) -> Result<Vec<&'static str>, Abgelehnt> {
    use kalnor_desktop::sperre::vorgabe_treffer;
    let io: Abgelehnt = (StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler");
    let ordner = crate::konfig::konfig_verzeichnis().ok_or(io)?;
    let ziel = ordner.join("desktop.v1.json");
    let mut wert = if ziel.exists() {
        std::fs::read_to_string(&ziel)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .filter(serde_json::Value::is_object)
            .ok_or((
                StatusCode::CONFLICT,
                "desktop.v1.json ist ungültig; nichts geschrieben",
            ))?
    } else {
        json!({})
    };
    let Some(aktuell) = modus_aus(&wert) else {
        return Err((
            StatusCode::CONFLICT,
            "desktop.v1.json ist ungültig; nichts geschrieben",
        ));
    };
    let bisher = tabelle_aus_wert(&wert, false).unwrap_or_default();
    let mut geaendert = Vec::new();
    // Den wirksamen Modus ausdruecklich festhalten, damit neue Felder ihn nie still kippen.
    let modus = match f.mode.as_deref() {
        None => aktuell,
        Some("sperrliste") => SperrModus::Sperrliste,
        Some("allowlist") => SperrModus::Allowlist,
        Some(_) => return Err((StatusCode::BAD_REQUEST, "mode")),
    };
    if let Some(an) = f.enabled {
        wert["desktop_bedienen"] = json!(an);
        geaendert.push("enabled");
    }
    if f.mode.is_some() {
        geaendert.push("mode");
    }
    let tabelle = if let Some(roh) = &f.apps {
        let neu = tabelle_pruefen(roh)?;
        let freigabe_neu = neu.iter().any(|(id, z)| {
            *z == AppZustand::Erlaubt
                && vorgabe_treffer(id).is_some()
                && bisher.apps.get(id) != Some(&AppZustand::Erlaubt)
        });
        if freigabe_neu && f.confirm_release != Some(true) {
            return Err((StatusCode::BAD_REQUEST, "confirm_release"));
        }
        geaendert.push("apps");
        neu
    } else {
        bisher.apps
    };
    if geaendert.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "leer"));
    }
    let obj = wert.as_object_mut().ok_or(io)?;
    for alt in ["allowlist", "sperrliste", "vorgabe_freigeben"] {
        obj.remove(alt);
    }
    let apps: serde_json::Map<String, serde_json::Value> = tabelle
        .iter()
        .map(|(id, z)| (id.clone(), json!(z.name())))
        .collect();
    wert["apps"] = serde_json::Value::Object(apps);
    wert["modus"] = json!(modus.name());
    let mut text = serde_json::to_string_pretty(&wert).map_err(|_| io)?;
    text.push('\n');
    // Was der Server nicht lesen koennte, wird nicht geschrieben.
    if Konfig::aus_text(&text, PathBuf::new()).is_err() {
        return Err((
            StatusCode::CONFLICT,
            "desktop.v1.json wäre ungültig; nichts geschrieben",
        ));
    }
    std::fs::create_dir_all(&ordner).map_err(|_| io)?;
    crate::kette::dateien::atomar_schreiben(&ziel, text.as_bytes()).map_err(|_| io)?;
    Ok(geaendert)
}

/// `POST /api/settings/desktop`: `{enabled?, mode?, apps?: [{app_id, state}], confirm_release?}`.
/// Wirkt ab dem naechsten Auftrag (der Server liest die Datei beim Start; eine laufende Sitzung bleibt).
pub(super) async fn desktop_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<DesktopEinstellung>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/desktop";
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    match tokio::task::spawn_blocking(move || desktop_schreiben(&formular)).await {
        Ok(Ok(felder)) => {
            let felder = felder.join(",");
            audit_lokal(
                &zustand,
                "desktop_settings_set",
                "ok",
                "desktop",
                Some(("fields", &felder)),
            );
            let mut wert = desktop_zustand_json(&desktop_sicht());
            wert["ok"] = json!(true);
            Json(wert).into_response()
        }
        Ok(Err((status, grund))) => {
            audit_lokal(
                &zustand,
                "desktop_settings_set",
                "failed",
                "desktop",
                Some(("reason", grund)),
            );
            let text = if status == StatusCode::BAD_REQUEST {
                format!("Eingabe ungültig: {grund}")
            } else {
                grund.to_owned()
            };
            json_fehler(status, &text)
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RechercheFormular {
    enabled: bool,
}

/// `POST /api/settings/research` `{enabled}`: schaltet die Recherche ohne Projekt (Standard aus).
pub(super) async fn recherche_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<RechercheFormular>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/research";
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: enabled");
    };
    let an = formular.enabled;
    match tokio::task::spawn_blocking(move || allgemein::recherche_setzen(an)).await {
        Ok(Ok(())) => {
            audit_lokal(
                &zustand,
                "research_without_project_set",
                "ok",
                "research",
                Some(("enabled", if an { "true" } else { "false" })),
            );
            Json(json!({"ok": true, "enabled": an})).into_response()
        }
        Ok(Err(grund)) => {
            audit_lokal(
                &zustand,
                "research_without_project_set",
                "failed",
                "research",
                Some(("reason", grund)),
            );
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund)
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// Stand der Desktop-Sitzung eines Laufs aus dem Lauf-Ordner des Brokers: `(app, ende_epoch_s, gestoppt)`.
/// Die Datei gibt es nur, solange der Lauf mit `--desktop-session` laeuft; sonst `None`.
fn desktop_stand(run_id: &RunId) -> Option<(String, u64, bool)> {
    let ordner = crate::broker::lauf_ordner(run_id).ok()?;
    let text =
        std::fs::read_to_string(ordner.join(crate::werkzeugsatz::DESKTOP_STAND_DATEI)).ok()?;
    let wert: serde_json::Value = serde_json::from_str(&text).ok()?;
    let app = wert.get("app")?.as_str()?.to_owned();
    let ende = wert.get("ende_epoch_s")?.as_u64()?;
    let gestoppt = ordner
        .join(crate::werkzeugsatz::DESKTOP_STOPP_DATEI)
        .symlink_metadata()
        .is_ok();
    Some((app, ende, gestoppt))
}

fn jetzt_epoch_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `GET /api/runs/{id}/desktop`: `{active, app, remaining_s, stopped}` der Desktop-Sitzung
/// eines Laufs (nur lesend; ohne Sitzung `{active: false}`).
pub(super) async fn desktop_stand_lesen(AxumPfad(id): AxumPfad<String>) -> Response {
    let Ok(run_id) = RunId::parse(&id) else {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    };
    match tokio::task::spawn_blocking(move || desktop_stand(&run_id)).await {
        Ok(Some((app, ende, gestoppt))) => {
            let rest = ende.saturating_sub(jetzt_epoch_s());
            Json(json!({"active": rest > 0 && !gestoppt, "app": app,
                "remaining_s": rest, "stopped": gestoppt}))
            .into_response()
        }
        Ok(None) => Json(json!({"active": false})).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `POST /api/runs/{id}/desktop/stop`: Not-Aus der Desktop-Sitzung. Legt die Stopp-Datei im
/// Lauf-Ordner an (der Server beendet die Sitzung innerhalb von 250 ms und bleibt gesperrt)
/// und bricht den Lauf ab. Ohne Desktop-Sitzung 404.
pub(super) async fn desktop_stoppen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/desktop/stop");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    };
    let rid = run_id.clone();
    let angelegt = tokio::task::spawn_blocking(move || -> Result<bool, std::io::Error> {
        let Ok(ordner) = crate::broker::lauf_ordner(&rid) else {
            return Ok(false);
        };
        if desktop_stand(&rid).is_none() {
            return Ok(false);
        }
        use std::os::unix::fs::OpenOptionsExt as _;
        match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(ordner.join(crate::werkzeugsatz::DESKTOP_STOPP_DATEI))
        {
            Ok(_) => Ok(true),
            Err(f) => Err(f),
        }
    })
    .await;
    match angelegt {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => {
            return json_fehler(
                StatusCode::NOT_FOUND,
                "Keine Desktop-Sitzung in diesem Lauf",
            );
        }
        Ok(Err(_)) | Err(_) => {
            audit_lokal(&zustand, "desktop_stop", "failed", &id, None);
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler");
        }
    }
    audit_lokal(&zustand, "desktop_stop", "ok", &id, None);
    // Danach den Lauf abbrechen (wie "Abbrechen"); die Sitzung ist auch ohne das schon zu.
    let antwort = super::abbrechen(State(zustand), AxumPfad(id.clone())).await;
    if antwort.status().is_success() {
        Json(json!({"run_id": id, "stopped": true})).into_response()
    } else {
        // Sitzung gestoppt, Abbruch des Laufs nicht gelungen (etwa schon beendet).
        Json(json!({"run_id": id, "stopped": true, "run_cancelled": false})).into_response()
    }
}

/// Stand der zielgebundenen Sitzung eines Laufs: `(server, target, ende_epoch_s)`.
fn target_stand_vorhanden(run_id: &RunId) -> Option<PathBuf> {
    let ordner = crate::broker::lauf_ordner(run_id).ok()?;
    let stand = ordner.join(crate::werkzeugsatz::TARGET_STAND_DATEI);
    if stand.symlink_metadata().is_ok() {
        Some(ordner)
    } else {
        None
    }
}

/// `POST /api/runs/{id}/target-stop`: Not-Aus der zielgebundenen Sitzungsfreigabe.
/// Legt `target-stopp` (`0600`, `O_NOFOLLOW`) im Lauf-Ordner an; danach erzwingt der
/// Broker sofort wieder Einzelfreigabe je Aufruf und bricht den Lauf ab. Ohne Sitzung 404.
pub(super) async fn target_stoppen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/target-stop");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    };
    let rid = run_id.clone();
    let angelegt = tokio::task::spawn_blocking(move || -> Result<bool, std::io::Error> {
        let Some(ordner) = target_stand_vorhanden(&rid) else {
            return Ok(false);
        };
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(ordner.join(crate::werkzeugsatz::TARGET_STOPP_DATEI))?;
        Ok(true)
    })
    .await;
    match angelegt {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => {
            return json_fehler(
                StatusCode::NOT_FOUND,
                "Keine zielgebundene Sitzungsfreigabe in diesem Lauf",
            );
        }
        Ok(Err(_)) | Err(_) => {
            audit_lokal(&zustand, "target_stop", "failed", &id, None);
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler");
        }
    }
    audit_lokal(&zustand, "target_stop", "ok", &id, None);
    let antwort = super::abbrechen(State(zustand), AxumPfad(id.clone())).await;
    if antwort.status().is_success() {
        Json(json!({"run_id": id, "stopped": true})).into_response()
    } else {
        Json(json!({"run_id": id, "stopped": true, "run_cancelled": false})).into_response()
    }
}
