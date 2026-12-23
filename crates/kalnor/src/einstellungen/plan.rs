//! Plaene des Einstellungs-Assistenten (P3): rechnen, ablegen, anzeigen.
//!
//! Ein Plan betrifft genau eine Datei und aendert beim Erzeugen nichts an der Konfiguration. Er
//! liegt unter `KALNOR_DATA/settings/plans/<plan_id>.json` (Datei 0600, Ordner 0700), gilt 60
//! Minuten und wird beim Uebernehmen verbraucht. Uebernommen wird genau der abgelegte Plan; beim
//! Uebernehmen wird nicht neu gerechnet. Anzeige (`ansicht`, `text`) und Ablage trennen sich: die
//! Ablage haelt den vollen Wert (auch Modellpfade), JSON und Web zeigen Modelle nur als Dateiname.

use std::fs;
use std::path::Path;

use kalnor_protocol::kanonisch::{hash_wert, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::optimieren::{self, Ausgang, Ziel};
use super::schreiber::{self, Kat, SchreibFehler, fehler};
use crate::lokal::{self, Server};

/// Gueltigkeit eines Plans in Sekunden (60 Minuten).
pub const GUELTIG_SEKUNDEN: u64 = 3600;
/// Hoechstens so viele offene Plaene.
pub const MAX_OFFEN: usize = 20;

/// Eine Zeile der Vorschau.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Aenderung {
    /// Laufende Kennung der Aenderungszeile innerhalb des Plans.
    pub id: String,
    /// Name des betroffenen Servers.
    pub server: String,
    /// Punktpfad im Serverobjekt; `None` fuer einen hinzugefuegten oder entfernten Server.
    pub field: Option<String>,
    /// `add`, `remove` oder `replace`.
    pub op: String,
    /// Bisheriger Wert (oder `null` bei `add`).
    pub old: Value,
    /// Neuer Wert (oder `null` bei `remove`).
    pub new: Value,
    /// `rule`, `estimate` oder `measured`.
    pub source: String,
    /// `next_start` oder `immediate`.
    pub effect: String,
    /// Begruendung fuer den Anwender.
    pub reason: String,
}

impl Aenderung {
    /// Wert ohne Pfade; bei einer Feldaenderung gilt der letzte Pfadteil als Schluessel
    /// (`managed.model` ist ein Modellpfad, auch wenn der Wert ein blanker String ist).
    fn anzeige(&self, wert: &Value) -> Value {
        let schluessel = self
            .field
            .as_deref()
            .map(|f| f.rsplit('.').next().unwrap_or(f));
        ohne_pfade_mit(wert, schluessel)
    }

    /// Anzeigeform ohne Pfade (Modelle nur als Dateiname).
    #[must_use]
    pub fn ansicht(&self) -> Value {
        json!({
            "id": self.id, "server": self.server, "field": self.field, "op": self.op,
            "old": self.anzeige(&self.old), "new": self.anzeige(&self.new),
            "source": self.source, "effect": self.effect, "reason": self.reason,
        })
    }
}

/// Ersetzt Modellpfade (`model`, `draft_model`) durch den Anzeigenamen und Pfade in `extra_args`
/// durch den Dateinamen: JSON, Web und Verlauf zeigen nie Pfade.
#[must_use]
pub fn ohne_pfade(wert: &Value) -> Value {
    ohne_pfade_mit(wert, None)
}

/// Wie [`ohne_pfade`], mit dem Schluessel, unter dem `wert` steht.
#[must_use]
pub fn ohne_pfade_mit(wert: &Value, schluessel: Option<&str>) -> Value {
    fn rekursiv(w: &Value, schluessel: Option<&str>) -> Value {
        match w {
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, v)| (k.clone(), rekursiv(v, Some(k))))
                    .collect(),
            ),
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|v| match (schluessel, v) {
                        (Some("extra_args"), Value::String(s)) if s.starts_with('/') => {
                            json!(crate::llama::konfig::modell_anzeigename(s))
                        }
                        _ => rekursiv(v, None),
                    })
                    .collect(),
            ),
            Value::String(s) if matches!(schluessel, Some("model" | "draft_model")) => {
                json!(crate::llama::konfig::modell_anzeigename(s))
            }
            andere => andere.clone(),
        }
    }
    rekursiv(wert, schluessel)
}

/// Hinweis zu einem Plan (`unchanged`, `warnings`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hinweis {
    /// Geltungsbereich des Hinweises (z.B. `server:<name>`).
    pub scope: String,
    /// Maschinenlesbarer Hinweiscode.
    pub code: String,
    /// Menschenlesbarer Hinweistext.
    pub text: String,
}

/// Ein abgelegter Plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    /// Eindeutige Plankennung (`p-...`).
    pub plan_id: String,
    /// SHA-256-Pruefsumme ueber den kanonischen Planinhalt.
    pub plan_sha256: String,
    /// `adopt`, `optimize` oder `undo`.
    pub kind: String,
    /// Zieldateiname (z.B. `local-servers.json`).
    pub file: String,
    /// SHA-256-Pruefsumme des Ausgangsstands (`None`, falls die Datei fehlte).
    pub base_sha256: Option<String>,
    /// Revision des Ausgangsstands.
    pub base_revision: u64,
    /// Nur `undo`: Hash der Sicherungsbytes, `None` heisst „Datei fehlt“.
    pub target_sha256: Option<String>,
    /// Nur `undo`: Sicherungsdatei im Sicherungsordner, `None` heisst „Datei fehlt“.
    pub backup: Option<String>,
    /// Nur `undo`: die zurueckzunehmende Aenderung.
    pub change_id: Option<String>,
    /// Erstellungszeitpunkt als Unix-Sekunden.
    pub created: u64,
    /// Ablaufzeitpunkt als Unix-Sekunden.
    pub expires: u64,
    /// Liste der geplanten Aenderungszeilen.
    pub changes: Vec<Aenderung>,
    /// Ergaenzende Statusflags (z.B. `ends_autodetect`, `estimate_only`).
    pub flags: Vec<String>,
    /// Hinweise zu bewusst unveraenderten Punkten.
    pub unchanged: Vec<Hinweis>,
    /// Warnhinweise zur Planung.
    pub warnings: Vec<Hinweis>,
    /// Nur `optimize`: Ziel (`speed`, `balanced`, `context`).
    #[serde(default)]
    pub goal: Option<String>,
    /// Nur `optimize`: Name des verwalteten Servers.
    #[serde(default)]
    pub server: Option<String>,
}

impl Plan {
    /// SHA-256 ueber die kanonische Serialisierung von `kind`, `file`, `base.sha256`,
    /// `target_sha256` und `changes[].{server, field, op, old, new}`; Anzeigetexte gehoeren nicht
    /// dazu.
    #[must_use]
    pub fn berechne_hash(&self) -> String {
        let zeilen: Vec<Value> = self
            .changes
            .iter()
            .map(|c| {
                json!({"server": c.server, "field": c.field, "op": c.op, "old": c.old, "new": c.new})
            })
            .collect();
        let wert = json!({
            "kind": self.kind, "file": self.file, "base_sha256": self.base_sha256,
            "target_sha256": self.target_sha256, "changes": zeilen,
        });
        hash_wert(&wert).unwrap_or_default()
    }

    fn fertig(mut self) -> Self {
        self.plan_sha256 = self.berechne_hash();
        self.plan_id = format!("p-{}", &self.plan_sha256[..12.min(self.plan_sha256.len())]);
        self
    }

    /// Ist der Plan abgelaufen?
    #[must_use]
    pub fn abgelaufen(&self, jetzt: u64) -> bool {
        jetzt >= self.expires
    }

    /// JSON-Form fuer CLI `--json` und Web: nie Pfade, nie Geheimnisse.
    #[must_use]
    pub fn ansicht(&self) -> Value {
        let mut j = json!({
            "plan_id": self.plan_id, "plan_sha256": self.plan_sha256, "kind": self.kind,
            "file": self.file,
            "base": {"sha256": self.base_sha256, "revision": self.base_revision},
            "goal": self.goal, "server": self.server,
            "created_at": schreiber::rfc3339(self.created),
            "expires_at": schreiber::rfc3339(self.expires),
            "changes": self.changes.iter().map(Aenderung::ansicht).collect::<Vec<_>>(),
            "flags": self.flags, "unchanged": self.unchanged, "warnings": self.warnings,
        });
        if self.kind == "undo" {
            j["target_sha256"] = json!(self.target_sha256);
            j["change_id"] = json!(self.change_id);
        }
        j
    }

    /// Deutsche Textausgabe der Vorschau fuer die CLI (ohne Pfade, Fremdtext bereinigt).
    #[must_use]
    pub fn text(&self) -> String {
        use crate::terminal::terminal_sicher_zeile as sicher;
        let art = match self.kind.as_str() {
            "adopt" => "Erkannte Server eintragen".to_owned(),
            "undo" => "Änderung zurücknehmen".to_owned(),
            _ => match self.goal.as_deref().and_then(Ziel::parse) {
                Some(z) => format!("Optimieren ({})", z.titel()),
                None => "Optimieren".to_owned(),
            },
        };
        let mut t = format!(
            "{art}: {} ({} Änderung{}), Plan {}\n",
            self.file,
            self.changes.len(),
            if self.changes.len() == 1 { "" } else { "en" },
            self.plan_id
        );
        for c in &self.changes {
            let ziel = match &c.field {
                Some(f) => format!("{}.{f}", c.server),
                None => c.server.clone(),
            };
            let zeige = |w: &Value| match c.anzeige(w) {
                Value::Null => "–".to_owned(),
                Value::String(s) => s,
                andere => andere.to_string(),
            };
            t.push_str(&format!(
                "  {:<8} {}: {} -> {}\n",
                c.op,
                sicher(&ziel),
                sicher(&zeige(&c.old)),
                sicher(&zeige(&c.new))
            ));
            t.push_str(&format!("           {}\n", sicher(&c.reason)));
        }
        for f in &self.flags {
            if let Some(s) = flag_text(f) {
                t.push_str(&format!("Hinweis: {s}\n"));
            }
        }
        for h in self.unchanged.iter().chain(&self.warnings) {
            t.push_str(&format!("Nicht geändert: {}\n", sicher(&h.text)));
        }
        t.push_str(
            "Wirkt beim nächsten Start und ist jederzeit zurücknehmbar (kalnor settings undo).\n",
        );
        t
    }
}

fn flag_text(flag: &str) -> Option<&'static str> {
    Some(match flag {
        "estimate_only" => "Schätzung, nicht gemessen.",
        "ends_autodetect" => {
            "Kalnor legt die Serverliste an. Ab dann gilt nur diese Liste, die automatische Erkennung endet."
        }
        "starts_autodetect" => "Die Datei wird entfernt, die automatische Erkennung gilt wieder.",
        "foreign_change_seen" => {
            "Die Datei wurde außerhalb von Kalnor geändert; die Sicherung bewahrt diese Fassung."
        }
        "restarts_needed" => {
            "Der Server läuft: die neuen Werte gelten erst nach einem Neustart (kalnor local stop, dann local start)."
        }
        "later_changes" => {
            "Die Datei wurde danach erneut geändert. Zurücknehmen setzt auch diese Änderungen zurück."
        }
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Ablage

fn id_gueltig(id: &str) -> bool {
    id.len() == 14
        && id.starts_with("p-")
        && id[2..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Liest einen abgelegten Plan; unbekannt oder unlesbar ist `plan_unknown`.
///
/// # Errors
/// Gibt [`SchreibFehler`] mit `Kat::PlanUnknown` zurueck, wenn die Kennung ungueltig ist, die
/// Plandatei fehlt oder das JSON nicht lesbar ist.
pub fn laden(daten: &Path, plan_id: &str) -> Result<Plan, SchreibFehler> {
    if !id_gueltig(plan_id) {
        return Err(fehler(Kat::PlanUnknown, "Plan-Kennung"));
    }
    let text = fs::read_to_string(schreiber::plaene_ordner(daten).join(format!("{plan_id}.json")))
        .map_err(|_| fehler(Kat::PlanUnknown, plan_id))?;
    serde_json::from_str(&text).map_err(|_| fehler(Kat::PlanUnknown, plan_id))
}

/// Legt den Plan ab. Abgelaufene Plaene werden dabei entfernt; gibt es danach noch
/// [`MAX_OFFEN`], faellt der aelteste weg.
fn ablegen(daten: &Path, plan: &Plan) -> Result<(), SchreibFehler> {
    let ordner = schreiber::plaene_ordner(daten);
    schreiber::ordner_anlegen(&ordner)
        .map_err(|f| fehler(Kat::WriteFailed, format!("Planordner: {f}")))?;
    let jetzt = schreiber::jetzt();
    let mut offen: Vec<(u64, std::path::PathBuf)> = Vec::new();
    for e in fs::read_dir(&ordner).into_iter().flatten().flatten() {
        let pfad = e.path();
        if pfad.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let stand = fs::read_to_string(&pfad)
            .ok()
            .and_then(|t| serde_json::from_str::<Plan>(&t).ok());
        match stand {
            Some(p) if !p.abgelaufen(jetzt) => offen.push((p.created, pfad)),
            _ => {
                let _ = fs::remove_file(&pfad);
            }
        }
    }
    offen.sort();
    let eigene = ordner.join(format!("{}.json", plan.plan_id));
    offen.retain(|(_, p)| *p != eigene);
    let zu_viel = (offen.len() + 1).saturating_sub(MAX_OFFEN);
    for (_, p) in offen.into_iter().take(zu_viel) {
        let _ = fs::remove_file(p);
    }
    let text = serde_json::to_string(plan).map_err(|f| fehler(Kat::WriteFailed, f.to_string()))?;
    schreiber::plan_schreiben(&eigene, text.as_bytes())
        .map_err(|f| fehler(Kat::WriteFailed, format!("Plan ablegen: {f}")))
}

// ---------------------------------------------------------------------------
// Diff und Anwenden

fn blatt_diff(
    server: &str,
    pfad: &str,
    alt: &Value,
    neu: &Value,
    quelle: &str,
    zeilen: &mut Vec<Aenderung>,
) {
    if alt == neu {
        return;
    }
    if let (Value::Object(a), Value::Object(n)) = (alt, neu) {
        let mut namen: Vec<&String> = a.keys().chain(n.keys()).collect();
        namen.sort();
        namen.dedup();
        for k in namen {
            let unterpfad = if pfad.is_empty() {
                k.clone()
            } else {
                format!("{pfad}.{k}")
            };
            blatt_diff(
                server,
                &unterpfad,
                a.get(k).unwrap_or(&Value::Null),
                n.get(k).unwrap_or(&Value::Null),
                quelle,
                zeilen,
            );
        }
        return;
    }
    let op = if alt.is_null() {
        "add"
    } else if neu.is_null() {
        "remove"
    } else {
        "replace"
    };
    zeilen.push(zeile(
        server,
        Some(pfad.to_owned()),
        op,
        alt.clone(),
        neu.clone(),
        format!("{quelle}: {pfad} wird {op_text}.", op_text = op_wort(op)),
    ));
}

fn op_wort(op: &str) -> &'static str {
    match op {
        "add" => "gesetzt",
        "remove" => "entfernt",
        _ => "geändert",
    }
}

fn zeile(
    server: &str,
    field: Option<String>,
    op: &str,
    old: Value,
    new: Value,
    reason: String,
) -> Aenderung {
    Aenderung {
        id: String::new(),
        server: server.to_owned(),
        field,
        op: op.to_owned(),
        old,
        new,
        source: "rule".to_owned(),
        effect: "next_start".to_owned(),
        reason,
    }
}

fn nummerieren(mut zeilen: Vec<Aenderung>) -> Vec<Aenderung> {
    for (i, z) in zeilen.iter_mut().enumerate() {
        z.id = format!("c{}", i + 1);
    }
    zeilen
}

/// Feld-Diff zwischen zwei Serverlisten, nach Name verbunden. Ein neuer oder entfernter Server ist
/// eine Zeile mit `field: None`.
#[must_use]
pub fn diff_server(alt: &[Server], neu: &[Server], quelle: &str) -> Vec<Aenderung> {
    let wert = |s: &Server| serde_json::to_value(s).unwrap_or(Value::Null);
    let mut zeilen = Vec::new();
    for a in alt {
        match neu.iter().find(|n| n.name == a.name) {
            None => zeilen.push(zeile(
                &a.name,
                None,
                "remove",
                wert(a),
                Value::Null,
                format!("{quelle}: Server {} wird entfernt.", a.name),
            )),
            Some(n) => blatt_diff(&a.name, "", &wert(a), &wert(n), quelle, &mut zeilen),
        }
    }
    for n in neu.iter().filter(|n| !alt.iter().any(|a| a.name == n.name)) {
        zeilen.push(zeile(
            &n.name,
            None,
            "add",
            Value::Null,
            wert(n),
            format!("{quelle}: Server {} wird eingetragen.", n.name),
        ));
    }
    nummerieren(zeilen)
}

fn pfad_setzen(wurzel: &mut Value, pfad: &str, wert: Option<&Value>) -> Result<(), String> {
    let teile: Vec<&str> = pfad.split('.').collect();
    let (letzter, vorn) = teile.split_last().ok_or("leerer Pfad")?;
    let mut knoten = wurzel;
    for t in vorn {
        if !knoten.get(*t).is_some_and(Value::is_object) {
            knoten
                .as_object_mut()
                .ok_or("kein Objekt")?
                .insert((*t).to_owned(), Value::Object(Map::new()));
        }
        knoten = knoten.get_mut(*t).ok_or("Pfad")?;
    }
    let objekt = knoten.as_object_mut().ok_or("kein Objekt")?;
    match wert {
        Some(w) if !w.is_null() => {
            objekt.insert((*letzter).to_owned(), w.clone());
        }
        _ => {
            objekt.remove(*letzter);
        }
    }
    Ok(())
}

/// Wendet die Zeilen eines Plans auf eine Serverliste an. Das Ergebnis wird erst vom Schreiber
/// geprueft; hier scheitert nur, was nicht anwendbar ist.
///
/// # Errors
/// Gibt [`SchreibFehler`] mit `Kat::RuleViolation` zurueck, wenn ein Server fehlt, doppelt
/// vorkommt, eine Aenderung unbekannt ist oder ein Feldpfad ungueltig ist.
pub fn anwenden(liste: &mut Vec<Server>, changes: &[Aenderung]) -> Result<(), SchreibFehler> {
    let verletzt = |t: String| fehler(Kat::RuleViolation, t);
    for c in changes {
        match (&c.field, c.op.as_str()) {
            (None, "add") => {
                let s: Server = serde_json::from_value(c.new.clone())
                    .map_err(|f| verletzt(format!("Server {}: {f}", c.server)))?;
                if liste.iter().any(|v| v.name == s.name) {
                    return Err(verletzt(format!("Server {} existiert schon", s.name)));
                }
                liste.push(s);
            }
            (None, "remove") => {
                let vorher = liste.len();
                liste.retain(|s| s.name != c.server);
                if liste.len() == vorher {
                    return Err(verletzt(format!("Server {} fehlt", c.server)));
                }
            }
            (Some(feld), "add" | "replace" | "remove") => {
                let Some(pos) = liste.iter().position(|s| s.name == c.server) else {
                    return Err(verletzt(format!("Server {} fehlt", c.server)));
                };
                let mut v =
                    serde_json::to_value(&liste[pos]).map_err(|f| verletzt(f.to_string()))?;
                let neu = (c.op != "remove").then_some(&c.new);
                pfad_setzen(&mut v, feld, neu).map_err(verletzt)?;
                liste[pos] = serde_json::from_value(v)
                    .map_err(|f| verletzt(format!("{}: {f}", c.server)))?;
            }
            _ => return Err(verletzt("unbekannte Änderung".to_owned())),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Planen

fn neuer_plan(
    kind: &str,
    base_sha256: Option<String>,
    base_revision: u64,
    changes: Vec<Aenderung>,
    flags: Vec<String>,
) -> Plan {
    let jetzt = schreiber::jetzt();
    Plan {
        plan_id: String::new(),
        plan_sha256: String::new(),
        kind: kind.to_owned(),
        file: lokal::DATEI.to_owned(),
        base_sha256,
        base_revision,
        target_sha256: None,
        backup: None,
        change_id: None,
        created: jetzt,
        expires: jetzt + GUELTIG_SEKUNDEN,
        changes,
        flags,
        unchanged: Vec::new(),
        warnings: Vec::new(),
        goal: None,
        server: None,
    }
}

fn port_von(url: &str) -> Option<u16> {
    crate::llama::konfig::port_aus_url(url).ok().or_else(|| {
        let uri: ureq::http::Uri = url.parse().ok()?;
        uri.port_u16()
    })
}

/// Plan `adopt`: erkannte, noch nicht eingetragene Server eintragen, optional zusammen mit einem
/// zusaetzlichen Server (`add`, aus `local add` oder dem Formular). Fehlt die Datei, legt nur
/// dieser Plan sie an (E4). Server auf Ports anderer Benutzer kommen nie hinein (E17).
///
/// # Errors
/// Gibt [`SchreibFehler`] zurueck, wenn die Konfiguration ungueltig oder unsicher ist, der
/// zusaetzliche Server schon existiert oder seinen Port belegt, nichts zu uebernehmen ist oder
/// der Plan nicht abgelegt werden kann.
#[allow(clippy::too_many_lines)]
pub fn planen_adopt(add: Option<Server>) -> Result<Plan, SchreibFehler> {
    let (daten, konfig_ordner) = schreiber::ordner()?;
    schreiber::ziel_pruefen(&konfig_ordner)?;
    schreiber::wiederanlauf_wenn_noetig(&daten, &konfig_ordner)?;
    let stand = schreiber::lies_stand(&konfig_ordner)?;
    let eingetragen = match &stand.server {
        Err(f) => return Err(fehler(Kat::ConfigInvalid, f.clone())),
        Ok(l) => l.clone(),
    };
    let mut add = add;
    if let Some(s) = &mut add {
        // Ein verwalteter Server ohne Adresse bekommt den ersten freien Port, der auch von den
        // eingetragenen Servern nicht belegt ist.
        if s.managed.is_some() && s.base_url.is_empty() {
            let port = crate::llama::befehl::freier_port(eingetragen.as_deref().unwrap_or(&[]))
                .map_err(|f| fehler(Kat::InputInvalid, f.to_string()))?;
            s.base_url = format!("http://127.0.0.1:{port}/v1");
        }
        s.pruefen().map_err(|t| fehler(Kat::InputInvalid, t))?;
        let port = port_von(&s.base_url);
        if port.is_some()
            && eingetragen
                .as_ref()
                .is_some_and(|l| l.iter().any(|v| port_von(&v.base_url) == port))
        {
            return Err(fehler(Kat::InputInvalid, "Port ist schon eingetragen"));
        }
        if eingetragen
            .as_ref()
            .is_some_and(|l| l.iter().any(|v| v.name == s.name))
        {
            return Err(fehler(Kat::ServerExists, s.name.clone()));
        }
    }
    let mut ergebnis: Vec<Server> = eingetragen.clone().unwrap_or_default();
    let mut zeilen: Vec<Aenderung> = Vec::new();
    let mut unveraendert: Vec<Hinweis> = Vec::new();
    let belegt = |liste: &[Server], port: Option<u16>| {
        port.is_some() && liste.iter().any(|v| port_von(&v.base_url) == port)
    };
    if let Some(s) = &add {
        // Der ausdrueckliche Server geht vor: erkannte mit gleichem Namen oder Port entfallen.
        ergebnis.push(s.clone());
    }
    for erkannt in lokal::erkennen().into_iter().filter(|s| s.reachable) {
        let port = port_von(&erkannt.base_url);
        if belegt(&ergebnis, port) {
            continue;
        }
        let art = lokal::ARTEN
            .iter()
            .find(|a| **a == erkannt.kind)
            .copied()
            .unwrap_or("openai");
        if let Some(p) = port
            && super::uebersicht::port_besitzer(p) == super::uebersicht::Besitzer::AnderesKonto
        {
            unveraendert.push(Hinweis {
                scope: format!("server:{}", erkannt.name),
                code: "port_owner_other".to_owned(),
                text: format!(
                    "Port {p} gehört einem anderen Benutzer und kommt nicht in die Liste; mit `kalnor local add` ausdrücklich eintragen."
                ),
            });
            continue;
        }
        let mut name = erkannt.name.clone();
        if ergebnis.iter().any(|v| v.name == name) {
            name = format!("{name}-{}", port.unwrap_or(0));
        }
        if ergebnis.iter().any(|v| v.name == name) {
            continue;
        }
        let server = Server {
            name,
            kind: art.to_owned(),
            base_url: erkannt.base_url.clone(),
            managed: None,
        };
        if server.pruefen().is_err() {
            continue;
        }
        zeilen.push(zeile(
            &server.name,
            None,
            "add",
            Value::Null,
            serde_json::to_value(&server).unwrap_or(Value::Null),
            format!(
                "Erkannt auf Port {}, noch nicht eingetragen.",
                port.unwrap_or(0)
            ),
        ));
        ergebnis.push(server);
    }
    if let Some(s) = add {
        zeilen.push(zeile(
            &s.name,
            None,
            "add",
            Value::Null,
            serde_json::to_value(&s).unwrap_or(Value::Null),
            "Von dir angegeben.".to_owned(),
        ));
    }
    if zeilen.is_empty() {
        return Err(fehler(Kat::NothingToChange, "nichts zu übernehmen"));
    }
    let verlauf = schreiber::verlauf_lesen(&daten);
    let mut flags = Vec::new();
    if eingetragen.is_none() {
        flags.push("ends_autodetect".to_owned());
    }
    if schreiber::fremd_geaendert(&verlauf, stand.sha.as_deref()) {
        flags.push("foreign_change_seen".to_owned());
    }
    let mut plan = neuer_plan(
        "adopt",
        stand.sha.clone(),
        schreiber::aktuelle_revision(&verlauf, stand.sha.is_some()),
        nummerieren(zeilen),
        flags,
    );
    plan.unchanged = unveraendert;
    let plan = plan.fertig();
    ablegen(&daten, &plan)?;
    Ok(plan)
}

/// Plan `undo`: stellt den Stand vor `change_id` (ohne Angabe: der letzten Aenderung) aus der
/// Sicherung wieder her. Ist die Datei ungueltig, gilt die juengste Sicherung, die die
/// Ladepruefung besteht („Letzte gueltige Fassung wiederherstellen“). Geschrieben werden spaeter
/// die geprueften Sicherungsbytes unveraendert; der Diff dient nur der Vorschau.
///
/// # Errors
/// Gibt [`SchreibFehler`] zurueck, wenn die Kennung ungueltig ist, die Aenderung unbekannt oder
/// ihre Sicherung entfernt wurde, oder der Plan nicht abgelegt werden kann.
#[allow(clippy::too_many_lines)]
pub fn planen_undo(change_id: Option<&str>) -> Result<Plan, SchreibFehler> {
    let (daten, konfig_ordner) = schreiber::ordner()?;
    schreiber::ziel_pruefen(&konfig_ordner)?;
    schreiber::wiederanlauf_wenn_noetig(&daten, &konfig_ordner)?;
    let stand = schreiber::lies_stand(&konfig_ordner)?;
    let verlauf = schreiber::verlauf_lesen(&daten);
    if let Some(id) = change_id
        && !(id.len() >= 6
            && id.len() <= 10
            && id.starts_with("c-")
            && id[2..].bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(fehler(Kat::InputInvalid, "Änderungskennung"));
    }
    let gueltig = |bytes: &[u8]| {
        std::str::from_utf8(bytes)
            .ok()
            .is_some_and(|t| lokal::parsen(t).is_ok())
    };
    let aktuell_server: Vec<Server> = stand
        .server
        .as_ref()
        .ok()
        .and_then(Clone::clone)
        .unwrap_or_default();
    // Ziel bestimmen: (Sicherungsdatei, Hash, Aenderung, Hash der Datei nach dieser Aenderung).
    let (backup, ziel_bytes, id, nach_sha): (
        Option<String>,
        Option<Vec<u8>>,
        String,
        Option<String>,
    ) = if stand.server.is_err() && change_id.is_none() {
        // Ungueltige Datei: juengste gueltige Sicherung, nachher vor vorher.
        let mut gefunden = None;
        'suche: for z in verlauf.iter().rev() {
            for feld in ["backup_after", "backup_before"] {
                let Some(name) = z[feld].as_str() else {
                    continue;
                };
                if let Some(b) = schreiber::sicherung_bytes(&daten, name)
                    && gueltig(&b)
                    && Some(sha256_hex(&b)) != stand.sha
                {
                    gefunden = Some((
                        Some(name.to_owned()),
                        Some(b),
                        z["change_id"].as_str().unwrap_or_default().to_owned(),
                        None,
                    ));
                    break 'suche;
                }
            }
        }
        gefunden.ok_or_else(|| {
            fehler(
                Kat::ConfigInvalid,
                "keine gültige Sicherung zum Wiederherstellen",
            )
        })?
    } else {
        let zeile = match change_id {
            Some(id) => schreiber::verlauf_zeile(&daten, id)
                .ok_or_else(|| fehler(Kat::ChangeUnknown, id))?,
            None => verlauf
                .last()
                .cloned()
                .ok_or_else(|| fehler(Kat::ChangeUnknown, "Verlauf ist leer"))?,
        };
        let id = zeile["change_id"].as_str().unwrap_or_default().to_owned();
        if zeile["recovery"] == "unknown" {
            return Err(fehler(
                Kat::BackupPruned,
                "wiederhergestellt ohne Sicherung",
            ));
        }
        let nach = zeile["revision"]["new_sha256"].as_str().map(str::to_owned);
        if zeile["revision"]["previous_sha256"].is_null() {
            (None, None, id, nach)
        } else {
            let name = zeile["backup_before"]
                .as_str()
                .ok_or_else(|| fehler(Kat::BackupPruned, id.clone()))?
                .to_owned();
            let bytes = schreiber::sicherung_bytes(&daten, &name)
                .ok_or_else(|| fehler(Kat::BackupPruned, id.clone()))?;
            if Some(sha256_hex(&bytes))
                != zeile["revision"]["previous_sha256"]
                    .as_str()
                    .map(str::to_owned)
                || !gueltig(&bytes)
            {
                return Err(fehler(Kat::BackupPruned, "Sicherung unbrauchbar"));
            }
            (Some(name), Some(bytes), id, nach)
        }
    };
    let ziel_sha = ziel_bytes.as_deref().map(sha256_hex);
    if ziel_sha == stand.sha {
        return Err(fehler(
            Kat::NothingToChange,
            "Stand entspricht schon dem Ziel",
        ));
    }
    let ziel_server: Vec<Server> = ziel_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|t| lokal::parsen(t).ok())
        .unwrap_or_default();
    let mut zeilen = diff_server(
        &aktuell_server,
        &ziel_server,
        &format!("Zurücknehmen von {id}"),
    );
    let mut flags = Vec::new();
    let mut warnungen = Vec::new();
    if ziel_bytes.is_none() {
        flags.push("starts_autodetect".to_owned());
    }
    if stand.server.is_ok() && stand.sha.is_some() && nach_sha != stand.sha {
        flags.push("later_changes".to_owned());
    }
    if schreiber::fremd_geaendert(&verlauf, stand.sha.as_deref()) {
        flags.push("foreign_change_seen".to_owned());
    }
    if stand.server.is_err() {
        warnungen.push(Hinweis {
            scope: "file".to_owned(),
            code: "config_invalid".to_owned(),
            text: "Die aktuelle Datei ist ungültig; die letzte gültige Fassung wird wiederhergestellt."
                .to_owned(),
        });
        zeilen.clear();
    }
    let mut plan = neuer_plan(
        "undo",
        stand.sha.clone(),
        schreiber::aktuelle_revision(&verlauf, stand.sha.is_some()),
        zeilen,
        flags,
    );
    plan.target_sha256 = ziel_sha;
    plan.backup = backup;
    plan.change_id = Some(id);
    plan.warnings = warnungen;
    let plan = plan.fertig();
    ablegen(&daten, &plan)?;
    Ok(plan)
}

// ---------------------------------------------------------------------------
// Optimieren (P6)

/// Ergebnis von `optimize` ohne Plan: schon passend oder nicht bewertbar (L5: kein leerer Plan,
/// keine Ablage).
#[derive(Debug, Clone)]
pub struct Keine {
    /// `nothing_to_change` oder `not_rated`.
    pub status: &'static str,
    /// Gewaehltes Optimierungsziel.
    pub goal: String,
    /// Name des geprueften Servers.
    pub server: String,
    /// Maschinenlesbarer Grund bei `not_rated` (etwa `extra_args_unrated`), sonst `None`.
    pub code: Option<String>,
    /// Menschenlesbare Zusammenfassung.
    pub text: String,
    /// Hinweise zu unveraenderten Feldern.
    pub unchanged: Vec<Hinweis>,
    /// Zusaetzliche Warnhinweise.
    pub warnings: Vec<Hinweis>,
}

impl Keine {
    /// JSON-Form (gleich fuer CLI `--json` und Web, Status 200, `plan_id: null`).
    #[must_use]
    pub fn ansicht(&self) -> Value {
        json!({
            "kind": "optimize", "status": self.status, "code": self.code, "plan_id": Value::Null,
            "goal": self.goal, "server": self.server, "text": self.text,
            "changes": Vec::<Value>::new(), "flags": Vec::<String>::new(),
            "unchanged": self.unchanged, "warnings": self.warnings,
        })
    }

    /// Deutsche Textausgabe fuer die CLI.
    #[must_use]
    pub fn text(&self) -> String {
        use crate::terminal::terminal_sicher_zeile as sicher;
        let mut t = format!(
            "Optimieren {}: {}\n",
            sicher(&self.server),
            sicher(&self.text)
        );
        for h in self.unchanged.iter().chain(&self.warnings) {
            t.push_str(&format!("Nicht geändert: {}\n", sicher(&h.text)));
        }
        t
    }
}

/// Ergebnis von [`planen_optimize`].
#[derive(Debug, Clone)]
pub enum Optimiert {
    /// Es gibt mindestens eine empfohlene Aenderung; abgelegter Plan.
    Plan(Box<Plan>),
    /// Es entsteht kein Plan (schon passend oder nicht bewertbar).
    Keine(Box<Keine>),
}

fn gpu_status_text(status: super::hardware::GpuStatus) -> &'static str {
    use super::hardware::GpuStatus;
    match status {
        GpuStatus::Ok => "Die Grafikkarte dieses Servers wurde nicht gefunden.",
        GpuStatus::None => {
            "Keine Grafikkarte erkannt; ohne Grafikspeicher schlägt Kalnor nichts vor."
        }
        GpuStatus::ToolMissing => {
            "NVIDIA-Grafikkarte gefunden, aber nvidia-smi fehlt; ohne Treiberwerkzeug kann Kalnor den Grafikspeicher nicht lesen."
        }
        GpuStatus::Unsupported => {
            "Den Grafikspeicher dieser Grafikkarte liest Kalnor noch nicht; es gibt keinen Vorschlag."
        }
        GpuStatus::Timeout => "Die Grafikkarte antwortet nicht. Später erneut prüfen.",
    }
}

fn gguf_lesen(angabe: &str) -> Result<crate::llama::gguf::GgufInfo, String> {
    let g = crate::llama::ollama::modell_datei_kategorisiert(angabe).map_err(|(_, t)| t)?;
    crate::llama::gguf::datei_lesen(&g.pfad)
}

/// Plan `optimize`: rechnet fuer einen verwalteten llama.cpp-Server aus Hardware, GGUF-Kopf und
/// aktueller Einstellung eine Empfehlung fuer das Ziel (O1 bis O8) und legt sie als Plan ab. Der
/// Plan ist reine Schaetzung (`estimate_only`) und bleibt im VRAM-Budget. Ist nichts zu aendern
/// oder der Server nicht bewertbar, entsteht kein Plan ([`Optimiert::Keine`]).
///
/// # Errors
/// Gibt [`SchreibFehler`] zurueck, wenn Konfiguration oder Ordner ungueltig/unsicher sind, der
/// Server unbekannt oder nicht verwaltet ist oder der Plan nicht abgelegt werden kann.
#[allow(clippy::too_many_lines)]
pub fn planen_optimize(name: &str, ziel: Ziel) -> Result<Optimiert, SchreibFehler> {
    let (daten, konfig_ordner) = schreiber::ordner()?;
    schreiber::ziel_pruefen(&konfig_ordner)?;
    schreiber::wiederanlauf_wenn_noetig(&daten, &konfig_ordner)?;
    let stand = schreiber::lies_stand(&konfig_ordner)?;
    let liste = match &stand.server {
        Err(f) => return Err(fehler(Kat::ConfigInvalid, f.clone())),
        Ok(None) => return Err(fehler(Kat::ServerUnknown, name)),
        Ok(Some(l)) => l.clone(),
    };
    let Some(server) = liste.iter().find(|s| s.name == name) else {
        return Err(fehler(Kat::ServerUnknown, name));
    };
    let Some(verwaltet) = &server.managed else {
        let hinweis = if server.kind == "ollama" {
            " Bei Ollama gelten OLLAMA_CONTEXT_LENGTH und OLLAMA_KV_CACHE_TYPE (extern)."
        } else {
            ""
        };
        return Err(fehler(
            Kat::InputInvalid,
            format!(
                "settings optimize: Server {name} ist nicht verwaltet; Kalnor ändert fremde Dienstkonfiguration nicht.{hinweis}"
            ),
        ));
    };
    let keine = |status: &'static str,
                 code: Option<&str>,
                 text: String,
                 unchanged: Vec<Hinweis>,
                 warnings: Vec<Hinweis>| {
        Ok(Optimiert::Keine(Box::new(Keine {
            status,
            goal: ziel.name().to_owned(),
            server: name.to_owned(),
            code: code.map(str::to_owned),
            text,
            unchanged,
            warnings,
        })))
    };
    let hinweis = |code: &str, text: &str| Hinweis {
        scope: format!("server:{name}"),
        code: code.to_owned(),
        text: text.to_owned(),
    };
    let bild = super::hardware::erkennen(verwaltet.gpu);
    let hw = bild.fuer_rechnung(verwaltet.gpu);
    if hw.vram_frei_mib.is_none() {
        let text = gpu_status_text(bild.gpu_status);
        return keine(
            "not_rated",
            Some("gpu_unavailable"),
            text.to_owned(),
            vec![hinweis("gpu_unavailable", text)],
            Vec::new(),
        );
    }
    let modell = match gguf_lesen(&verwaltet.model) {
        Ok(m) => m,
        Err(_) => {
            let text = "Das Modell ist nicht lesbar (Details: kalnor local status).";
            return keine(
                "not_rated",
                Some("model_unreadable"),
                text.to_owned(),
                vec![hinweis("model_unreadable", text)],
                Vec::new(),
            );
        }
    };
    let entwurf = match verwaltet.draft_model.as_deref().map(gguf_lesen) {
        None => None,
        Some(Ok(d)) => Some(d),
        Some(Err(_)) => {
            let text =
                "Das Entwurfsmodell ist nicht lesbar; ohne seine Größe rechnet Kalnor nicht.";
            return keine(
                "not_rated",
                Some("draft_unreadable"),
                text.to_owned(),
                vec![hinweis("draft_unreadable", text)],
                Vec::new(),
            );
        }
    };
    let laeuft = {
        use crate::llama::lauf::{self, Art};
        matches!(lauf::status(server), Ok(z) if matches!(z.state, Art::Bereit | Art::Startet))
    };
    let mut warnungen = Vec::new();
    if laeuft
        || bild
            .gpus
            .iter()
            .any(|g| g.index == Some(verwaltet.gpu) && g.managed_server_running)
    {
        warnungen.push(hinweis(
            "managed_server_running",
            "Auf dieser GPU läuft ein verwalteter Server und belegt selbst Grafikspeicher; der Vorschlag fällt deshalb eher zu vorsichtig aus.",
        ));
    }
    let empfehlung = optimieren::empfehlen(name, verwaltet, &hw, &modell, entwurf.as_ref(), ziel);
    let felder = match empfehlung.ausgang {
        Ausgang::Passt => {
            return keine(
                "nothing_to_change",
                None,
                format!("Schon passend für das Ziel „{}“.", ziel.titel()),
                empfehlung.unchanged,
                warnungen,
            );
        }
        Ausgang::NichtBewertbar { code, text } => {
            return keine(
                "not_rated",
                Some(code),
                text,
                empfehlung.unchanged,
                warnungen,
            );
        }
        Ausgang::ZuGross { text } => {
            return keine(
                "not_rated",
                Some("too_large"),
                text,
                empfehlung.unchanged,
                warnungen,
            );
        }
        Ausgang::Aenderungen(f) => f,
    };
    let zeilen: Vec<Aenderung> = felder
        .into_iter()
        .map(|f| {
            let op = if f.old.is_null() { "add" } else { "replace" };
            let mut z = zeile(name, Some(f.field.to_owned()), op, f.old, f.new, f.reason);
            z.source = "estimate".to_owned();
            z
        })
        .collect();
    let zeilen = nummerieren(zeilen);
    // Probe (L3): die Zeilen anwenden und das Ergebnis pruefen.
    let mut probe = liste.clone();
    anwenden(&mut probe, &zeilen)?;
    if let Some(s) = probe.iter().find(|s| s.name == name) {
        s.pruefen().map_err(|t| fehler(Kat::RuleViolation, t))?;
    }
    let verlauf = schreiber::verlauf_lesen(&daten);
    let mut flags = vec!["estimate_only".to_owned()];
    if laeuft {
        flags.push("restarts_needed".to_owned());
    }
    if schreiber::fremd_geaendert(&verlauf, stand.sha.as_deref()) {
        flags.push("foreign_change_seen".to_owned());
    }
    let mut plan = neuer_plan(
        "optimize",
        stand.sha.clone(),
        schreiber::aktuelle_revision(&verlauf, stand.sha.is_some()),
        zeilen,
        flags,
    );
    plan.goal = Some(ziel.name().to_owned());
    plan.server = Some(name.to_owned());
    plan.unchanged = empfehlung.unchanged;
    plan.warnings = warnungen;
    let plan = plan.fertig();
    ablegen(&daten, &plan)?;
    Ok(Optimiert::Plan(Box::new(plan)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str, port: u16) -> Server {
        Server {
            name: name.to_owned(),
            kind: "ollama".to_owned(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            managed: None,
        }
    }

    fn plan(changes: Vec<Aenderung>) -> Plan {
        neuer_plan("adopt", Some("ab".repeat(32)), 1, changes, Vec::new()).fertig()
    }

    #[test]
    fn hash_ist_stabil_und_ignoriert_anzeigetexte() {
        let a = diff_server(&[], &[server("x", 11434)], "A");
        let mut b = a.clone();
        b[0].reason = "ganz anderer Text".to_owned();
        b[0].id = "c9".to_owned();
        assert_eq!(plan(a.clone()).plan_sha256, plan(b).plan_sha256);
        let mut c = a.clone();
        c[0].new["base_url"] = json!("http://127.0.0.1:1/v1");
        assert_ne!(plan(a.clone()).plan_sha256, plan(c).plan_sha256);
        // Reihenfolge der Schluessel im Wert aendert den Hash nicht (kanonisch sortiert).
        let p = plan(a);
        assert_eq!(p.plan_sha256, p.berechne_hash());
        assert!(p.plan_id.starts_with("p-") && p.plan_id.len() == 14);
    }

    #[test]
    fn diff_deckt_hinzufuegen_entfernen_aendern_und_null() {
        let mut neu = server("b", 2);
        neu.kind = "lmstudio".to_owned();
        let d = diff_server(
            &[server("a", 1), server("b", 1)],
            &[neu, server("c", 3)],
            "T",
        );
        let ops: Vec<(&str, Option<&str>, &str)> = d
            .iter()
            .map(|z| (z.server.as_str(), z.field.as_deref(), z.op.as_str()))
            .collect();
        assert_eq!(
            ops,
            [
                ("a", None, "remove"),
                ("b", Some("base_url"), "replace"),
                ("b", Some("kind"), "replace"),
                ("c", None, "add"),
            ]
        );
        assert!(d[0].new.is_null() && d[3].old.is_null());
    }

    #[test]
    fn anwenden_setzt_felder_und_server() {
        let mut liste = vec![server("a", 1)];
        let aenderungen = diff_server(&liste.clone(), &[server("a", 7), server("n", 9)], "T");
        anwenden(&mut liste, &aenderungen).unwrap();
        assert_eq!(liste, [server("a", 7), server("n", 9)]);
        // Doppelt hinzufuegen ist ein Planfehler, kein stilles Ersetzen.
        let doppelt = diff_server(&[], &[server("n", 9)], "T");
        assert_eq!(
            anwenden(&mut liste, &doppelt).unwrap_err().kat,
            Kat::RuleViolation
        );
    }

    #[test]
    fn ansicht_zeigt_modelle_nie_als_pfad() {
        let mut s = server("m", 8091);
        s.kind = "llamacpp".to_owned();
        let mut v = crate::llama::Verwaltet::neu("/home/x/modelle/geheim.gguf");
        v.draft_model = Some("/home/x/entwurf.gguf".to_owned());
        v.extra_args = vec!["--x".to_owned(), "/home/x/y.bin".to_owned()];
        s.managed = Some(v);
        let p = plan(diff_server(&[], &[s], "T"));
        let text = p.ansicht().to_string();
        assert!(!text.contains("/home/x"), "{text}");
        assert!(
            text.contains("geheim.gguf") && text.contains("y.bin"),
            "{text}"
        );
        assert!(!p.text().contains("/home/x"));
        // Die Ablage haelt den vollen Wert.
        assert!(
            serde_json::to_string(&p)
                .unwrap()
                .contains("/home/x/modelle/geheim.gguf")
        );
    }

    #[test]
    fn plan_kennung_wird_streng_geprueft() {
        assert!(id_gueltig("p-0123456789ab"));
        for schlecht in [
            "",
            "p-",
            "p-0123456789AB",
            "p-0123456789a",
            "../x",
            "p-0123456789abc",
        ] {
            assert!(!id_gueltig(schlecht), "{schlecht}");
        }
    }
}
