//! Structured audit logging helpers with terminal-control and secret filtering.

use super::*;

pub(super) fn audit_json(zustand: &AppState, wert: Value) {
    // Anfragetext (Namen, Pfade) steht im Audit: DEL, C1 und Bidi maskiert, damit ein `cat`
    // der Datei im Terminal nichts ausloest. Das gelesene JSON bleibt gleich.
    // Geheimnisfilter vor dem Schreiben (Namen und Fehlertexte aus Anfragen).
    let Ok(zeile) = crate::terminal::json_zeile(&kalnor_security::filtern_wert(&wert)) else {
        return;
    };
    let _guard = match zustand.audit_sperre.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    if let Err(fehler) = auth::rotate_audit_if_needed(
        &zustand.audit,
        auth::MAX_AUDIT_BYTES,
        auth::MAX_AUDIT_ARCHIVES,
    ) {
        eprintln!("Warning: could not rotate audit log: {fehler}");
        return;
    }
    let mut datei = match OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&zustand.audit)
    {
        Ok(datei) => datei,
        Err(fehler) => {
            eprintln!("Warning: audit file could not be opened: {fehler}");
            return;
        }
    };
    if writeln!(datei, "{zeile}").is_err() {
        eprintln!("Warning: audit line could not be written");
    }
    setze_datei_rechte(&zustand.audit);
}

pub(super) fn audit(zustand: &AppState, aktion: &str, ergebnis: &str) {
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": aktion,
            "result": ergebnis,
        }),
    );
}

/// Audit-Zeile fuer das Anlegen und Entfernen lokaler Server (`local_add`, `local_remove`):
/// Aktion, Ergebnis (`ok`, `rejected`, `failed`) und Servername, nie Adresse oder Pfade.
/// Der Name stammt aus der Anfrage und ist bei Abweisungen ungeprueft: gekuerzt (JSON maskiert
/// Steuerzeichen). `zusatz` ist ein fester Grund oder Kategoriename, nie ein Fehlertext.
pub(super) fn audit_lokal(
    zustand: &AppState,
    aktion: &str,
    ergebnis: &str,
    name: &str,
    zusatz: Option<(&str, &str)>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": aktion,
        "result": ergebnis,
        "name": kuerzen_zeichen(name, MAX_AUDIT_NAME),
    });
    if let Some((feld, text)) = zusatz {
        wert[feld] = json!(kuerzen_zeichen(text, MAX_AUDIT_DETAIL));
    }
    audit_json(zustand, wert);
}

/// `failed`-Zeile zu einem fehlgeschlagenen Schreibvorgang auf der Serverliste; ohne
/// `fehler` hat der Hintergrundauftrag abgebrochen. Als `reason` steht nur ein fester
/// Kategoriename, nie der Fehlertext: der enthaelt Pfade und kann Inhalte der (womoeglich
/// fremden oder kaputten) Konfigurationsdatei wiedergeben, etwa eine Adresse mit Zugangsdaten.
pub(super) fn audit_lokal_fehler(
    zustand: &AppState,
    aktion: &str,
    name: &str,
    fehler: Option<&crate::fehler::Fehler>,
) {
    let kategorie = match fehler {
        None => "aborted",
        Some(crate::fehler::Fehler::Io(_)) => "io",
        Some(crate::fehler::Fehler::Schreiben(s)) => s.kat.name(),
        Some(f) => crate::llama::kategorie(f).name(),
    };
    audit_lokal(zustand, aktion, "failed", name, Some(("reason", kategorie)));
}

pub(super) fn audit_anmeldung(zustand: &AppState, ergebnis: &str, grund: &str) {
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "login",
            "result": ergebnis,
            "reason": grund,
            "path": "/login",
        }),
    );
}

pub(super) fn audit_abgewiesen(zustand: &AppState, status: StatusCode, grund: &str, pfad: &str) {
    let status_code = status.as_u16();
    let pfad = kuerzen_zeichen(pfad, MAX_AUDIT_PFAD);
    if status_code == StatusCode::UNAUTHORIZED.as_u16()
        || status_code == StatusCode::MISDIRECTED_REQUEST.as_u16()
    {
        let (fluss, schreibe) = zustand.abweisungs_drossel.registriere(status_code);
        if let Some(anzahl) = fluss {
            audit_json(
                zustand,
                json!({
                    "ts": konfig::jetzt_ts(),
                    "action": "rejected",
                    "status": status_code,
                    "reason": format!("{anzahl} weitere Abweisungen unterdrueckt"),
                }),
            );
        }
        if !schreibe {
            return;
        }
    }
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "rejected",
            "status": status_code,
            "reason": grund,
            "path": pfad,
        }),
    );
}

pub(super) fn audit_start(
    zustand: &AppState,
    kontext: &StartKontext,
    lauf_id: Option<&str>,
    ergebnis: &str,
    grund: Option<&str>,
    detail: Option<&str>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": "started_at",
        "result": ergebnis,
        "backend": kontext.backend,
        "class": kontext.klasse,
        "cwd": kontext.cwd.to_string_lossy(),
    });
    if let Some(zugriff) = &kontext.zugriff {
        wert["access"] = json!(zugriff);
    }
    if let Some(vorgaenger) = &kontext.vorgaenger {
        wert["predecessor"] = json!(vorgaenger);
    }
    if let Some(lauf_id) = lauf_id {
        wert["run_id"] = json!(lauf_id);
    }
    if let Some(grund) = grund {
        wert["reason"] = json!(grund);
    }
    if let Some(detail) = detail {
        wert["detail"] = json!(detail);
    }
    audit_json(zustand, wert);
}

pub(super) fn audit_fehler(zustand: &AppState, aktion: &str, detail: &str, pfad: Option<&str>) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": aktion,
        "result": "failed",
        "detail": detail,
    });
    if let Some(pfad) = pfad {
        wert["path"] = json!(pfad);
    }
    audit_json(zustand, wert);
}

/// Der Client eines Laufstarts hat getrennt, bevor er die Lauf-ID bekam. Die Lauf-ID fehlt,
/// wenn das vor der ersten stderr-Zeile des Kindes geschah; die Start-Zeile folgt dann.
pub(super) fn audit_client_getrennt(
    zustand: &AppState,
    kontext: &StartKontext,
    lauf_id: Option<&str>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": "client_closed",
        "backend": kontext.backend,
        "cwd": kontext.cwd.to_string_lossy(),
    });
    if let Some(lauf_id) = lauf_id {
        wert["run_id"] = json!(lauf_id);
    }
    audit_json(zustand, wert);
}

/// Ein ueber die Arbeitsflaeche gestartetes Kind ist beendet und eingesammelt; sein Platz
/// im Laufzaehler ist frei.
pub(super) fn audit_kind_eingesammelt(zustand: &AppState, lauf_id: &str) {
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "child_exit",
            "result": "eingesammelt",
            "run_id": lauf_id,
        }),
    );
}

pub(super) fn audit_abbrechen(
    zustand: &AppState,
    lauf_id: &str,
    ergebnis: &str,
    grund: Option<&str>,
    detail: Option<&str>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": "cancel",
        "result": ergebnis,
        "run_id": lauf_id,
    });
    if let Some(grund) = grund {
        wert["reason"] = json!(grund);
    }
    if let Some(detail) = detail {
        wert["detail"] = json!(detail);
    }
    audit_json(zustand, wert);
}
