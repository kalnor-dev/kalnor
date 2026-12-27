//! Volltextsuche-Typen, sichere FTS5-Query-Bereinigung und Ereignis-Extraktion.
//!
//! Dieses Modul ist frei von `rusqlite`; die SQLite-Ausfuehrung liegt
//! ausschliesslich in `crate::sqlite`.

use std::collections::HashSet;

use kalnor_protocol::{Ereignis, Payload, Wert};
use serde::Serialize;
use serde_json::Value;

/// Standard-Limit fuer Suchergebnisse.
pub const STANDARD_SUCH_LIMIT: usize = 20;
/// Maximales Limit fuer Suchergebnisse.
pub const MAX_SUCH_LIMIT: usize = 200;
/// Hoechstlaenge einer Suchanfrage in Unicode-Zeichen.
pub const MAX_SUCH_LAENGE: usize = 512;
/// Hoechstzahl einzelner Suchwoerter in einer FTS5-Abfrage.
const MAX_SUCH_TOKENS: usize = 24;
/// Hoechstlaenge eines einzelnen Suchworts in Unicode-Zeichen.
const MAX_TOKEN_ZEICHEN: usize = 64;

/// Maximale Laenge der indexierten Textspalten je Lauf (Zeichen).
pub(crate) const MAX_TASK_ZEICHEN: usize = 32_768;
pub(crate) const MAX_ASSISTENT_ZEICHEN: usize = 131_072;
pub(crate) const MAX_TOOL_ZEICHEN: usize = 32_768;
pub(crate) const MAX_FEHLER_ZEICHEN: usize = 32_768;

/// Maximale Laenge eines einzelnen Tool-Ziels bzw. Tool-Fehlers.
const MAX_TOOL_ZIEL_JE_EREIGNIS: usize = 256;
const MAX_TOOL_FEHLER_JE_EREIGNIS: usize = 512;
/// Maximale Laenge der Aufgaben-Vorschau im Suchtreffer.
const MAX_VORSCHAU_ZEICHEN: usize = 160;

/// Parameter fuer eine Volltextsuche ueber alle Laeufe im Ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuchAnfrage {
    /// Freitext-Suchanfrage des Nutzers (wird fuer FTS5 bereinigt).
    pub query: String,
    /// Maximale Anzahl zurueckgegebener Treffer (wird auf `1..=MAX_SUCH_LIMIT` begrenzt).
    pub limit: usize,
    /// Optionaler Filter auf den normalisierten Backend-Namen.
    pub backend: Option<String>,
    /// Optionaler Teilstring-Filter auf das Arbeitsverzeichnis (`cwd`).
    pub projekt: Option<String>,
}

impl SuchAnfrage {
    /// Erzeugt eine Suchanfrage mit Standard-Limit und ohne Filter.
    #[must_use]
    pub fn neu(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            limit: STANDARD_SUCH_LIMIT,
            backend: None,
            projekt: None,
        }
    }
}

/// Ein Treffer der Volltextsuche (ein Lauf je Treffer, ohne Gleitkommazahlen).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuchTreffer {
    /// Kennung des gefundenen Laufs.
    pub run_id: String,
    /// Normalisierter Backend-Name oder `"unknown"`.
    pub backend: String,
    /// Modellname oder `"unknown"`.
    pub model: String,
    /// Arbeitsverzeichnis des Laufs.
    pub cwd: String,
    /// Aktueller Laufzustand oder `"unknown"`.
    pub state: String,
    /// Zeitstempel des ersten indexierten Ereignisses.
    pub started_ts: String,
    /// Zeitstempel des letzten indexierten Ereignisses.
    pub updated_ts: String,
    /// Gekuerzte, geheimnisgefilterte Vorschau des Auftrags.
    pub task_preview: String,
    /// Ausgewaehlter, geheimnisgefilterter Trefferausschnitt.
    pub snippet: String,
    /// Name des Felds, aus dem `snippet` stammt.
    pub matched_field: String,
    /// Relevanzwert als Ganzzahl (hoeher = relevanter; skaliertes `-bm25 * 1000`).
    pub rank_score: i64,
}

/// Normalisiert einen Backend-Namen fuer Speicherung und Filterung (`lokal` -> `local`).
#[must_use]
pub(crate) fn normalisiere_backend(name: &str) -> String {
    let getrimmt = name.trim();
    if getrimmt.eq_ignore_ascii_case("lokal") {
        "local".to_owned()
    } else {
        getrimmt.to_ascii_lowercase()
    }
}

/// Extrahiert sichere Suchwoerter aus freier Nutzereingabe.
///
/// Schneidet ueberlange Eingaben bei `MAX_SUCH_LAENGE` Zeichen ab, spaltet an
/// allen Nicht-Wortzeichen (Steuerzeichen, Quotes, Operatoren, Interpunktion),
/// kuerzt einzelne Tokens auf `MAX_TOKEN_ZEICHEN` und dedupliziert bis
/// `MAX_SUCH_TOKENS`.
#[must_use]
pub fn such_woerter(eingabe: &str) -> Vec<String> {
    let begrenzt: String = eingabe.chars().take(MAX_SUCH_LAENGE).collect();
    let mut ergebnis = Vec::new();
    let mut gesehen = HashSet::new();
    let mut aktuell = String::new();

    let mut abschliessen = |wort: &mut String| {
        if wort.is_empty() || ergebnis.len() >= MAX_SUCH_TOKENS {
            wort.clear();
            return;
        }
        let gekuerzt: String = wort.chars().take(MAX_TOKEN_ZEICHEN).collect();
        let schluessel = gekuerzt.to_lowercase();
        if gesehen.insert(schluessel) {
            ergebnis.push(gekuerzt);
        }
        wort.clear();
    };

    for zeichen in begrenzt.chars() {
        if zeichen.is_alphabetic() || zeichen.is_ascii_digit() {
            aktuell.push(zeichen);
        } else {
            abschliessen(&mut aktuell);
        }
    }
    abschliessen(&mut aktuell);
    ergebnis
}

/// Baut aus beliebiger Nutzereingabe eine syntaktisch garantiert sichere
/// SQLite-FTS5-`MATCH`-Abfrage.
///
/// Jedes extrahierte Wort besteht ausschliesslich aus Buchstaben oder
/// ASCII-Ziffern und wird in doppelte Anfuehrungszeichen eingeschlossen.
/// Dadurch koennen FTS5-Operatoren (`OR`, `AND`, `NOT`, `NEAR`), Spaltenfilter
/// (`col:`), Quotes, Wildcards oder SQL-Metazeichen niemals zu Syntaxfehlern
/// oder Injection fuehren. Ab 3 Zeichen wird Praefix-Suche (`"wort"*`)
/// aktiviert, damit zusammengesetzte Woerter und Lauf-ID-Praefixe treffen.
///
/// Liefert `None`, wenn keine verwertbaren Suchwoerter enthalten sind.
#[must_use]
pub fn sanitisiere_fts5_query(eingabe: &str) -> Option<String> {
    let woerter = such_woerter(eingabe);
    if woerter.is_empty() {
        return None;
    }
    let teile: Vec<String> = woerter
        .into_iter()
        .map(|wort| {
            if wort.chars().count() >= 3 {
                format!("\"{wort}\"*")
            } else {
                format!("\"{wort}\"")
            }
        })
        .collect();
    Some(teile.join(" "))
}

/// Extrahierte Such-Aenderung eines einzelnen (bereits geheimnisgefilterten) Ereignisses.
#[derive(Debug, Default)]
pub(crate) struct SuchAenderung {
    pub backend: Option<String>,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub ts: String,
    pub task: Option<String>,
    pub assistant_text: Option<String>,
    pub tool_text: Option<String>,
    pub error_text: Option<String>,
}

impl SuchAenderung {
    /// True, wenn mindestens ein durchsuchbares Textfeld gesetzt ist.
    #[must_use]
    pub(crate) fn hat_text(&self) -> bool {
        self.task.is_some()
            || self.assistant_text.is_some()
            || self.tool_text.is_some()
            || self.error_text.is_some()
    }
}

/// Akkumuliertes Suchdokument eines Laufs (fuer Backfill und Fallback).
#[derive(Debug, Default)]
pub(crate) struct SuchDokument {
    pub run_id: String,
    pub backend: String,
    pub model: String,
    pub cwd: String,
    pub started_ts: String,
    pub updated_ts: String,
    pub task: String,
    pub assistant_text: String,
    pub tool_text: String,
    pub error_text: String,
}

impl SuchDokument {
    #[must_use]
    pub(crate) fn neu(run_id: String) -> Self {
        Self {
            run_id,
            ..Self::default()
        }
    }

    pub(crate) fn uebernehme(&mut self, aenderung: &SuchAenderung) {
        if self.started_ts.is_empty() {
            self.started_ts.clone_from(&aenderung.ts);
        }
        self.updated_ts.clone_from(&aenderung.ts);
        if let Some(backend) = &aenderung.backend
            && !backend.is_empty()
        {
            self.backend.clone_from(backend);
        }
        if let Some(model) = &aenderung.model
            && !model.is_empty()
        {
            self.model.clone_from(model);
        }
        if let Some(cwd) = &aenderung.cwd
            && !cwd.is_empty()
        {
            self.cwd.clone_from(cwd);
        }
        if let Some(task) = &aenderung.task {
            text_anhaengen(&mut self.task, task, MAX_TASK_ZEICHEN);
        }
        if let Some(text) = &aenderung.assistant_text {
            text_anhaengen(&mut self.assistant_text, text, MAX_ASSISTENT_ZEICHEN);
        }
        if let Some(tool) = &aenderung.tool_text {
            text_anhaengen(&mut self.tool_text, tool, MAX_TOOL_ZEICHEN);
        }
        if let Some(fehler) = &aenderung.error_text {
            text_anhaengen(&mut self.error_text, fehler, MAX_FEHLER_ZEICHEN);
        }
    }
}

/// Haengt `neu` mit Zeilenumbruch an `ziel` an, bis `max_zeichen` erreicht ist.
/// Liefert `true`, wenn `ziel` geaendert wurde.
pub(crate) fn text_anhaengen(ziel: &mut String, neu: &str, max_zeichen: usize) -> bool {
    let sauber = neu.trim();
    if sauber.is_empty() {
        return false;
    }
    let aktuell = ziel.chars().count();
    if aktuell >= max_zeichen {
        return false;
    }
    let trenner = if ziel.is_empty() { 0 } else { 1 };
    let frei = max_zeichen.saturating_sub(aktuell + trenner);
    if frei == 0 {
        return false;
    }
    if trenner == 1 {
        ziel.push('\n');
    }
    for zeichen in sauber.chars().take(frei) {
        ziel.push(zeichen);
    }
    true
}

/// Extrahiert die fuer den Suchindex relevanten Felder aus einem bereits
/// geheimnisgefilterten Ereignis. System-Messereignisse (`quota_observed`)
/// und reine Telemetrie (`usage`, `rate_limit`) liefern `None`.
#[must_use]
pub(crate) fn aenderung_aus_ereignis(ereignis: &Ereignis) -> Option<SuchAenderung> {
    let mut aenderung = SuchAenderung {
        ts: ereignis.ts.clone(),
        ..SuchAenderung::default()
    };
    match &ereignis.payload {
        Payload::TaskSubmitted(auftrag) => {
            aenderung.task = Some(nicht_leer(&auftrag.prompt)?);
        }
        Payload::RunStarted(gestartet) => {
            aenderung.backend = Some(normalisiere_backend(&gestartet.backend));
            aenderung.model = gestartet.model.bekannt().and_then(|m| nicht_leer(m));
            aenderung.cwd = gestartet.cwd.bekannt().and_then(|c| nicht_leer(c));
        }
        Payload::AssistantText(text) => {
            aenderung.assistant_text = Some(nicht_leer(&text.text)?);
        }
        Payload::ToolCall(aufruf) => {
            aenderung.tool_text = Some(extrahiere_tool_ziel(&aufruf.name, &aufruf.input)?);
        }
        Payload::ToolResult(ergebnis) => {
            let ist_fehler = matches!(ergebnis.is_error, Wert::Bekannt(true))
                || matches!(ergebnis.exit_code, Wert::Bekannt(code) if code != 0);
            if !ist_fehler {
                return None;
            }
            aenderung.error_text =
                Some(kuerze_text(&ergebnis.output, MAX_TOOL_FEHLER_JE_EREIGNIS)?);
        }
        Payload::RunFinished(beendet) => {
            aenderung.error_text = Some(run_finished_fehlertext(beendet)?);
        }
        Payload::RunResolved(aufgeloest) => {
            aenderung.error_text = Some(run_resolved_fehlertext(aufgeloest)?);
        }
        Payload::ApprovalRequested(freigabe) => {
            let name = format!("{}:{}", freigabe.server, freigabe.tool);
            aenderung.tool_text = Some(extrahiere_tool_ziel(&name, &freigabe.input)?);
        }
        Payload::ChangesApplied(angewandt) => {
            let pfade: Vec<&str> = angewandt
                .entries
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .take(32)
                .map(|e| e.path.as_str())
                .filter(|p| !p.trim().is_empty())
                .collect();
            aenderung.tool_text = Some(kuerze_pfade(&pfade)?);
        }
        Payload::ChainPlanRejected(abgelehnt) => {
            aenderung.error_text =
                Some(kuerze_text(&abgelehnt.reason, MAX_TOOL_FEHLER_JE_EREIGNIS)?);
        }
        Payload::ChainReady(bereit) => {
            let pfade: Vec<&str> = bereit
                .changed_paths
                .iter()
                .take(32)
                .map(String::as_str)
                .filter(|p| !p.trim().is_empty())
                .collect();
            if !pfade.is_empty() {
                aenderung.tool_text = kuerze_pfade(&pfade);
            }
            if let Some(notiz) = bereit.note.as_deref() {
                aenderung.error_text = kuerze_text(notiz, MAX_TOOL_FEHLER_JE_EREIGNIS);
            }
            if aenderung.tool_text.is_none() && aenderung.error_text.is_none() {
                return None;
            }
        }
        Payload::CheckResult(pruefung) => {
            let fehlgeschlagen = pruefung.timed_out
                || pruefung.signal.is_some()
                || pruefung.exit_code.is_some_and(|code| code != 0);
            if !fehlgeschlagen {
                return None;
            }
            aenderung.error_text = Some(kuerze_text(&pruefung.label, MAX_TOOL_ZIEL_JE_EREIGNIS)?);
        }
        Payload::QuotaObserved(_)
        | Payload::Usage(_)
        | Payload::RateLimit(_)
        | Payload::Unknown(_)
        | Payload::RoutingDecision(_)
        | Payload::ChangesDiscarded(_)
        | Payload::ApprovalDecided(_)
        | Payload::ChainStarted(_)
        | Payload::ChainStepStarted(_)
        | Payload::ChainStepFinished(_)
        | Payload::ChainPlanAccepted(_)
        | Payload::ReviewRecorded(_)
        | Payload::ChainWait(_)
        | Payload::ChainStepReset(_) => return None,
    }
    Some(aenderung)
}

fn run_finished_fehlertext(beendet: &kalnor_protocol::ereignis::LaufBeendet) -> Option<String> {
    let mut teile = Vec::new();
    if let Some(detail) = beendet.detail.bekannt().and_then(|d| nicht_leer(d)) {
        teile.push(detail);
    }
    if let Some(fehler) = &beendet.failure {
        teile.push(fehler.class.name().to_owned());
        teile.push(fehler.class.beschreibung().to_owned());
        if let Some(code) = fehler.code.bekannt().and_then(|c| nicht_leer(c)) {
            teile.push(code);
        }
    }
    if teile.is_empty() {
        return None;
    }
    kuerze_text(&teile.join(" — "), MAX_TOOL_FEHLER_JE_EREIGNIS)
}

fn run_resolved_fehlertext(
    aufgeloest: &kalnor_protocol::ereignis::LaufAufgeloest,
) -> Option<String> {
    let zustand = match aufgeloest.state {
        kalnor_protocol::ereignis::Aufloesungszustand::Cancelled => "cancelled",
        kalnor_protocol::ereignis::Aufloesungszustand::CancelledByOperator => {
            "cancelled-by-operator"
        }
        kalnor_protocol::ereignis::Aufloesungszustand::Tombstoned => "tombstoned",
        kalnor_protocol::ereignis::Aufloesungszustand::Superseded => "superseded",
    };
    let text = format!("{zustand}: {}", aufgeloest.reason);
    kuerze_text(&text, MAX_TOOL_FEHLER_JE_EREIGNIS)
}

fn kuerze_pfade(pfade: &[&str]) -> Option<String> {
    if pfade.is_empty() {
        return None;
    }
    kuerze_text(&pfade.join(" "), MAX_TOOL_ZIEL_JE_EREIGNIS)
}

/// Schluessel in `tool_call.input`, die relevante Ziele (Pfade, Befehle, Suchmuster,
/// URLs) tragen, ohne grosse Dateiinhalte (`content`, `new_string`) zu indexieren.
const TOOL_ZIEL_SCHLUESSEL: &[&str] = &[
    "path",
    "file_path",
    "file",
    "dir",
    "directory",
    "command",
    "cmd",
    "argv",
    "pattern",
    "query",
    "url",
    "target",
    "server",
    "tool",
    "name",
    "branch",
    "id",
];

fn extrahiere_tool_ziel(name: &str, input: &Value) -> Option<String> {
    let mut teile = Vec::new();
    let sauber_name = name.trim();
    if !sauber_name.is_empty() {
        teile.push(sauber_name.to_owned());
    }
    if let Some(objekt) = input.as_object() {
        for schluessel in TOOL_ZIEL_SCHLUESSEL {
            let Some(wert) = objekt.get(*schluessel) else {
                continue;
            };
            match wert {
                Value::String(text) => {
                    if let Some(kurz) = kuerze_text(text, 128) {
                        teile.push(kurz);
                    }
                }
                Value::Array(liste) => {
                    let eintraege: Vec<&str> = liste
                        .iter()
                        .take(8)
                        .filter_map(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .collect();
                    if !eintraege.is_empty()
                        && let Some(kurz) = kuerze_text(&eintraege.join(" "), 128)
                    {
                        teile.push(kurz);
                    }
                }
                _ => {}
            }
        }
    }
    if teile.is_empty() {
        None
    } else {
        kuerze_text(&teile.join(" "), MAX_TOOL_ZIEL_JE_EREIGNIS)
    }
}

fn nicht_leer(text: &str) -> Option<String> {
    let getrimmt = text.trim();
    if getrimmt.is_empty() {
        None
    } else {
        Some(getrimmt.to_owned())
    }
}

fn kuerze_text(text: &str, max_zeichen: usize) -> Option<String> {
    let sauber = einzeilig(text);
    if sauber.is_empty() {
        return None;
    }
    if sauber.chars().count() <= max_zeichen {
        return Some(sauber);
    }
    let mut aus: String = sauber.chars().take(max_zeichen.saturating_sub(1)).collect();
    aus.push('…');
    Some(aus)
}

/// Baut eine kompakte einzeilige Vorschau des Auftrags.
#[must_use]
pub(crate) fn auftrag_vorschau(task: &str) -> String {
    kuerze_text(task, MAX_VORSCHAU_ZEICHEN).unwrap_or_default()
}

/// Normalisiert Leerraum zu einzelnen Leerzeichen fuer kompakte Snippets/Vorschauen.
#[must_use]
pub(crate) fn einzeilig(text: &str) -> String {
    let mut aus = String::with_capacity(text.len().min(512));
    let mut vorher_leerraum = true;
    for zeichen in text.chars() {
        if zeichen.is_whitespace() || zeichen.is_control() {
            if !vorher_leerraum {
                aus.push(' ');
                vorher_leerraum = true;
            }
        } else {
            aus.push(zeichen);
            vorher_leerraum = false;
        }
    }
    if aus.ends_with(' ') {
        aus.pop();
    }
    aus
}

/// Wandelt einen SQLite-`bm25`-Wert (kleiner/negativer = besser) deterministisch
/// in eine Ganzzahl um (groesser = besser).
#[must_use]
pub(crate) fn bm25_zu_rank_score(bm25: f64) -> i64 {
    if !bm25.is_finite() {
        return 0;
    }
    let skaliert = (-bm25 * 1000.0).round();
    if skaliert >= i64::MAX as f64 {
        i64::MAX
    } else if skaliert <= i64::MIN as f64 {
        i64::MIN
    } else {
        skaliert as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizer_leere_und_sonderzeichen_anfragen() {
        assert_eq!(sanitisiere_fts5_query(""), None);
        assert_eq!(sanitisiere_fts5_query("   \t\n  "), None);
        assert_eq!(sanitisiere_fts5_query("\"\"\" *** --- () {} ^ : +"), None);
        assert_eq!(sanitisiere_fts5_query("\0\x07\x1b"), None);
    }

    #[test]
    fn sanitizer_entschaerft_fts5_operatoren_und_sql_injection() {
        assert_eq!(
            sanitisiere_fts5_query("foo\" OR 1=1 --"),
            Some("\"foo\"* \"OR\" \"1\"".to_owned())
        );
        assert_eq!(
            sanitisiere_fts5_query("NEAR(alpha beta, 5) NOT task:secret*"),
            Some("\"NEAR\"* \"alpha\"* \"beta\"* \"5\" \"NOT\"* \"task\"* \"secret\"*".to_owned())
        );
        assert_eq!(
            sanitisiere_fts5_query("-exclude +include ^start"),
            Some("\"exclude\"* \"include\"* \"start\"*".to_owned())
        );
    }

    #[test]
    fn sanitizer_erhaelt_unicode_und_umlaute() {
        assert_eq!(
            sanitisiere_fts5_query("Änderung Übersicht Straße café"),
            Some("\"Änderung\"* \"Übersicht\"* \"Straße\"* \"café\"*".to_owned())
        );
    }

    #[test]
    fn sanitizer_begrenzt_ueberlange_anfragen() {
        let lang = (0..1000)
            .map(|i| format!("wort{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let bereinigt = sanitisiere_fts5_query(&lang).expect("Tokens");
        assert!(bereinigt.split(' ').count() <= MAX_SUCH_TOKENS);

        let riesen_wort = "x".repeat(5_000);
        let einzeln = sanitisiere_fts5_query(&riesen_wort).expect("ein Token");
        // 64 Zeichen + 2 Quotes + 1 Stern
        assert_eq!(einzeln.chars().count(), MAX_TOKEN_ZEICHEN + 3);
    }
}
