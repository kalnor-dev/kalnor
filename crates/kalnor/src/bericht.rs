//! Gemeinsamer Berichtskern fuer CLI und Web.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::PathBuf;

use kalnor_ledger::bericht::{
    Berichtszeitraum, FeldSumme, KostenSummen, ModellBericht, TokenSummen,
    bericht_je_backend_modell, bericht_je_monat_backend_modell, usage_tage,
};
use kalnor_ledger::preise::{PreisTabelle, TokenZaehler, listenpreis};
use kalnor_ledger::projektion::{BillingEingaben, BillingModus, Quelle, projiziere};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{Ereignis, Payload, Wert};
use serde::Serialize;

use crate::anbieter::Abrechnung;
use crate::extern_verbrauch::{
    ExternGruppe, ExternIndex, GeteilterStatus, Grenzen, ImportStatus, QUELLE_CLAUDE, Wurzeln,
};
use crate::verbrauch_archiv::{ArchivGruppe, ArchivUeberlappung};

/// Einheitliche Antwort fuer CLI-JSON und `/api/report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BerichtAntwort {
    /// Gewaehlte Herkunft: `all`, `kalnor` oder `external`.
    pub origin: String,
    /// Gesamtsumme über alle enthaltenen Quellen.
    pub total: ModellBericht,
    /// Aufschlüsselung je Backend.
    pub by_backend: BTreeMap<String, ModellBericht>,
    /// Aufschlüsselung je Modell.
    pub by_model: Vec<ModellBericht>,
    /// Verlauf je UTC-Monat und Backend ueber alle Herkuenfte; folgt dem Zeitraum.
    pub by_month: Vec<MonatsZeile>,
    /// Frueheste und spaeteste Tage je Quelle (ohne Zeitfilter).
    pub coverage: Vec<Abdeckung>,
    /// Stand des Imports externer Sitzungen; fehlt, wenn er nicht lief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_import: Option<ImportStatus>,
    /// Verbrauch je Maschine (lokale Maschine + synchronisierte/archivierte Maschinen).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_machine: Vec<MaschinenZeile>,
    /// Archivtage, die wegen moeglicher Doppelzaehlung entfallen sind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive_overlap: Option<ArchivUeberlappung>,
}

/// Summe einer Maschine im Bericht.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaschinenZeile {
    /// Maschinenkennung (`usage_sync` bzw. Archiv).
    pub machine: String,
    /// Anzahl der enthaltenen Anfragen.
    #[serde(rename = "request_count")]
    pub anzahl_requests: u64,
    /// Aufsummierte Token-Zahlen.
    pub tokens: TokenSummen,
    /// Aufsummierte Kosten.
    #[serde(rename = "cost")]
    pub kosten: KostenSummen,
}

/// Summe eines Backends in einem UTC-Monat (`month` = `YYYY-MM`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MonatsZeile {
    /// UTC-Monat (`YYYY-MM`).
    pub month: String,
    /// Backend-Name.
    pub backend: String,
    /// Anzahl der enthaltenen Anfragen.
    #[serde(rename = "request_count")]
    pub anzahl_requests: u64,
    /// Aufsummierte Token-Zahlen.
    pub tokens: TokenSummen,
    /// Aufsummierte Kosten.
    #[serde(rename = "cost")]
    pub kosten: KostenSummen,
}

/// Zeitspanne (UTC-Tage `YYYY-MM-DD`), die eine Quelle abdeckt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Abdeckung {
    /// `ledger`, `claude_code`, `codex_cli` oder `archive`.
    pub source: String,
    /// Maschine eines Archivs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Frühester abgedeckter UTC-Tag (`YYYY-MM-DD`).
    #[serde(rename = "from")]
    pub von: String,
    /// Spätester abgedeckter UTC-Tag (`YYYY-MM-DD`).
    #[serde(rename = "to")]
    pub bis: String,
}

/// Ergebnis des externen Teils: Modellzeilen, Monatszeilen, Maschinenzeilen und Abdeckung.
#[derive(Default)]
struct ExternErgebnis {
    zeilen: Vec<ModellBericht>,
    monate: Vec<(String, ModellBericht)>,
    maschinen: Vec<(String, ModellBericht)>,
    abdeckung: Vec<Abdeckung>,
    archiv_ueberlappung: Option<ArchivUeberlappung>,
}

/// Faltet (Monat, Zeile)-Paare zu Monatszeilen je Backend.
fn monatszeilen(paare: &[(String, ModellBericht)]) -> Vec<MonatsZeile> {
    let mut karte: BTreeMap<(String, String), ModellBericht> = BTreeMap::new();
    for (monat, zeile) in paare {
        let ziel = karte
            .entry((monat.clone(), zeile.backend.clone()))
            .or_insert_with(|| leer(&zeile.backend, "all"));
        addiere(ziel, zeile);
    }
    karte
        .into_iter()
        .map(|((month, backend), z)| MonatsZeile {
            month,
            backend,
            anzahl_requests: z.anzahl_requests,
            tokens: z.tokens,
            kosten: z.kosten,
        })
        .collect()
}

/// Herkunft des Verbrauchs im Bericht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Herkunft {
    /// Alle Quellen (Kalnor-Ledger und externe Sitzungen/Archive).
    Alle,
    /// Nur Läufe aus dem lokalen Kalnor-Ledger.
    Kalnor,
    /// Nur externe Sitzungen und Archive.
    Extern,
}

impl Herkunft {
    /// Stabiler CLI-/JSON-Name der Herkunft (`all`, `kalnor` oder `external`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Alle => "all",
            Self::Kalnor => "kalnor",
            Self::Extern => "external",
        }
    }
}

/// Parst die Herkunft; fehlende Auswahl bedeutet `all`.
///
/// # Errors
///
/// Gibt [`crate::fehler::Fehler::Bedienung`] zurück, wenn `auswahl` unbekannt ist.
pub fn herkunft(auswahl: Option<&str>) -> Result<Herkunft, crate::fehler::Fehler> {
    match auswahl.unwrap_or("all") {
        "all" => Ok(Herkunft::Alle),
        "kalnor" => Ok(Herkunft::Kalnor),
        "external" => Ok(Herkunft::Extern),
        wert => Err(crate::fehler::Fehler::Bedienung(format!(
            "Unbekannte Herkunft `{wert}`; erlaubt sind all, kalnor, external"
        ))),
    }
}

/// Wer den Import externer Sitzungen ausfuehrt.
#[derive(Debug, Clone)]
pub enum ImportModus {
    /// Der Bericht liest selbst nach, begrenzt durch die Frist (CLI).
    Selbst(Grenzen),
    /// Ein Hintergrund-Thread importiert; der Bericht liest nur den Index (Web).
    Hintergrund(GeteilterStatus),
}

/// Wo der Import externer Sitzungen liest und seinen Index fuehrt.
#[derive(Debug, Clone)]
pub struct ExternKonfig {
    /// Pfad zur SQLite-Indexdatei `extern-usage.sqlite`.
    pub index: PathBuf,
    /// Wurzelordner der zu lesenden externen Sitzungsdateien.
    pub wurzeln: Wurzeln,
    /// Ausführungsmodus des externen Imports (synchron oder Hintergrund).
    pub modus: ImportModus,
    /// Hostname dieses Rechners; Archive dieser Maschine werden gegen den
    /// Live-Index entdoppelt.
    pub host: Option<String>,
}

impl ExternKonfig {
    /// Index im Datenordner, Sitzungsordner aus der Umgebung.
    #[must_use]
    pub fn fuer(daten: &std::path::Path) -> Self {
        Self {
            index: daten.join("extern-usage.sqlite"),
            wurzeln: Wurzeln::aus_umgebung(),
            modus: ImportModus::Selbst(Grenzen::CLI),
            host: crate::verbrauch_archiv::lokaler_host(),
        }
    }

    /// Wie `fuer`, aber der Import laeuft im Hintergrund (`status`).
    #[must_use]
    pub fn fuer_hintergrund(daten: &std::path::Path, status: GeteilterStatus) -> Self {
        Self {
            modus: ImportModus::Hintergrund(status),
            ..Self::fuer(daten)
        }
    }
}

/// Parst den CLI- und Web-Zeitraum; fehlende Auswahl bedeutet `all`.
///
/// # Errors
///
/// Gibt [`crate::fehler::Fehler::Bedienung`] zurück, wenn `auswahl` unbekannt ist.
pub fn zeitraum(auswahl: Option<&str>) -> Result<Berichtszeitraum, crate::fehler::Fehler> {
    match auswahl.unwrap_or("all") {
        "today" => Ok(Berichtszeitraum::Heute),
        "week" => Ok(Berichtszeitraum::Woche),
        "month" => Ok(Berichtszeitraum::Monat),
        "all" => Ok(Berichtszeitraum::Gesamt),
        wert => Err(crate::fehler::Fehler::Bedienung(format!(
            "Unbekannter Zeitraum `{wert}`; erlaubt sind today, week, month, all"
        ))),
    }
}

/// Baut den Verbrauchsbericht aus Ledger und externen Sitzungen. Zeitgrenzen
/// gelten fuer einzelne Usage-Zeitstempel, damit ein Lauf ueber eine UTC-
/// Tagesgrenze korrekt geteilt wird. Externer Verbrauch kennt keinen Lauf und
/// entfaellt bei `run`.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn Lauf-IDs oder Ereignisse nicht aus dem Ledger
/// gelesen werden können.
pub fn laden(
    ledger: Option<&SqliteLedger>,
    preise: &PreisTabelle,
    zeitraum: Berichtszeitraum,
    run: Option<&str>,
    jetzt_utc: time::OffsetDateTime,
    herkunft: Herkunft,
    extern_konfig: Option<&ExternKonfig>,
) -> Result<BerichtAntwort, String> {
    let menge: Option<HashSet<String>> = run.map(|r| HashSet::from([r.to_owned()]));
    laden_fuer(
        ledger,
        preise,
        zeitraum,
        menge.as_ref(),
        jetzt_utc,
        herkunft,
        extern_konfig,
    )
}

/// Wie [`laden`], aber fuer eine Menge von Laeufen (etwa eine Kette samt Schrittlaeufen).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn Lauf-IDs oder Ereignisse nicht aus dem Ledger
/// gelesen werden können.
pub fn laden_fuer(
    ledger: Option<&SqliteLedger>,
    preise: &PreisTabelle,
    zeitraum: Berichtszeitraum,
    laeufe: Option<&HashSet<String>>,
    jetzt_utc: time::OffsetDateTime,
    herkunft: Herkunft,
    extern_konfig: Option<&ExternKonfig>,
) -> Result<BerichtAntwort, String> {
    let (input, kalnor_sitzungen, ledger_tage) =
        sammle_ledger_eingaben(ledger, preise, laeufe, herkunft)?;
    let mut abdeckung: Vec<Abdeckung> = Vec::new();
    let mut by_model = if herkunft == Herkunft::Extern {
        Vec::new()
    } else {
        bericht_je_backend_modell(&input, zeitraum, jetzt_utc)
    };
    let mut by_month_roh = if herkunft == Herkunft::Extern {
        Vec::new()
    } else {
        bericht_je_monat_backend_modell(&input, zeitraum, jetzt_utc)
    };
    if let Some((von, bis)) = ledger_tage {
        abdeckung.push(Abdeckung {
            source: "ledger".to_owned(),
            machine: None,
            von,
            bis,
        });
    }
    let lokal_maschine = crate::usage_sync::aktuelle_maschine();
    let mut by_machine_map: BTreeMap<String, ModellBericht> = BTreeMap::new();
    for zeile in &by_model {
        let m = by_machine_map
            .entry(lokal_maschine.clone())
            .or_insert_with(|| leer(&lokal_maschine, "all"));
        addiere(m, zeile);
    }
    let mut import = None;
    let mut archiv_ueberlappung = None;
    if herkunft != Herkunft::Kalnor
        && laeufe.is_none()
        && let Some(konfig) = extern_konfig
    {
        let (ergebnis, status) =
            extern_zeilen(konfig, preise, zeitraum, jetzt_utc, &kalnor_sitzungen);
        by_model.extend(ergebnis.zeilen);
        by_month_roh.extend(ergebnis.monate);
        for (maschine, zeile) in &ergebnis.maschinen {
            let ziel = if maschine.is_empty() {
                &lokal_maschine
            } else {
                maschine
            };
            let m = by_machine_map
                .entry(ziel.clone())
                .or_insert_with(|| leer(ziel, "all"));
            addiere(m, zeile);
        }
        abdeckung.extend(ergebnis.abdeckung);
        archiv_ueberlappung = ergebnis.archiv_ueberlappung;
        import = Some(status);
    }
    let by_machine = baue_maschinenzeilen(by_machine_map);
    let (total, by_backend) = falte_backends(&by_model);
    Ok(BerichtAntwort {
        origin: herkunft.name().to_owned(),
        total,
        by_backend,
        by_model,
        by_month: monatszeilen(&by_month_roh),
        coverage: abdeckung,
        external_import: import,
        by_machine,
        archive_overlap: archiv_ueberlappung,
    })
}

type LedgerEingaben = (
    Vec<(Vec<kalnor_protocol::Ereignis>, kalnor_ledger::Projektion)>,
    HashSet<String>,
    Option<(String, String)>,
);

fn sammle_ledger_eingaben(
    ledger: Option<&SqliteLedger>,
    preise: &PreisTabelle,
    laeufe: Option<&HashSet<String>>,
    herkunft: Herkunft,
) -> Result<LedgerEingaben, String> {
    let mut input = Vec::new();
    let mut kalnor_sitzungen: HashSet<String> = HashSet::new();
    let mut ledger_tage: Option<(String, String)> = None;
    if let Some(ledger) = ledger {
        for run_id in ledger.lauf_ids().map_err(|fehler| fehler.to_string())? {
            let ereignisse = ledger
                .ereignisse(&run_id)
                .map_err(|fehler| fehler.to_string())?;
            for ereignis in &ereignisse {
                if let Payload::RunStarted(gestartet) = &ereignis.payload
                    && let Wert::Bekannt(sitzung) = &gestartet.session_id
                {
                    kalnor_sitzungen.insert(sitzung.clone());
                }
            }
            if herkunft != Herkunft::Extern
                && let Some((von, bis)) = usage_tage(std::slice::from_ref(&ereignisse))
            {
                ledger_tage = Some(match ledger_tage {
                    Some((v, b)) => (v.min(von), b.max(bis)),
                    None => (von, bis),
                });
            }
            if herkunft == Herkunft::Extern
                || laeufe.is_some_and(|menge| !menge.contains(run_id.as_str()))
                || ereignisse.is_empty()
            {
                continue;
            }
            let projektion = projiziere(
                &ereignisse,
                Quelle::Live,
                billing_modus(&ereignisse),
                preise,
                &BillingEingaben::default(),
            );
            input.push((ereignisse, projektion));
        }
    }
    Ok((input, kalnor_sitzungen, ledger_tage))
}

fn baue_maschinenzeilen(by_machine_map: BTreeMap<String, ModellBericht>) -> Vec<MaschinenZeile> {
    let mut by_machine: Vec<MaschinenZeile> = by_machine_map
        .into_iter()
        .filter(|(_, z)| z.anzahl_requests > 0)
        .map(|(machine, z)| MaschinenZeile {
            machine,
            anzahl_requests: z.anzahl_requests,
            tokens: z.tokens,
            kosten: z.kosten,
        })
        .collect();
    by_machine.sort_by(|a, b| {
        let tok_sum = |t: &TokenSummen| {
            t.input_uncached
                .bekannt
                .saturating_add(t.cache_read.bekannt)
                .saturating_add(t.cache_write.bekannt)
                .saturating_add(t.output.bekannt)
        };
        tok_sum(&b.tokens)
            .cmp(&tok_sum(&a.tokens))
            .then_with(|| a.machine.cmp(&b.machine))
    });
    by_machine
}

fn falte_backends(by_model: &[ModellBericht]) -> (ModellBericht, BTreeMap<String, ModellBericht>) {
    let mut by_backend: BTreeMap<String, ModellBericht> = BTreeMap::new();
    let mut total = leer("all", "all");
    let mut runs_by_backend: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut runs_total = BTreeSet::new();
    for zeile in by_model {
        addiere(&mut total, zeile);
        let backend = by_backend
            .entry(zeile.backend.clone())
            .or_insert_with(|| leer(&zeile.backend, "all"));
        addiere(backend, zeile);
        for run_id in &zeile.run_ids {
            runs_total.insert(run_id.clone());
            runs_by_backend
                .entry(zeile.backend.clone())
                .or_default()
                .insert(run_id.clone());
        }
    }
    total.anzahl_laeufe = runs_total.len() as u64;
    for (backend, zeile) in &mut by_backend {
        zeile.anzahl_laeufe = runs_by_backend
            .get(backend)
            .map_or(0, |runs| runs.len() as u64);
    }
    setze_tokens_pro_sekunde(&mut total);
    for zeile in by_backend.values_mut() {
        setze_tokens_pro_sekunde(zeile);
    }
    (total, by_backend)
}

fn extern_archiv_laden(
    index: &ExternIndex,
    ab_tag: Option<&str>,
    host: Option<&str>,
    preise: &PreisTabelle,
    ergebnis: &mut ExternErgebnis,
) -> Option<String> {
    match index.archiv_bericht(ab_tag, host) {
        Ok(archiv) => {
            ergebnis.zeilen.extend(
                archiv
                    .gruppen
                    .iter()
                    .map(|gruppe| archiv_zeile(gruppe, preise)),
            );
            ergebnis.monate.extend(
                archiv
                    .monate
                    .iter()
                    .map(|(monat, gruppe)| (monat.clone(), archiv_zeile(gruppe, preise))),
            );
            ergebnis.maschinen.extend(
                archiv
                    .maschinen
                    .iter()
                    .map(|(maschine, gruppe)| (maschine.clone(), archiv_zeile(gruppe, preise))),
            );
            ergebnis.archiv_ueberlappung = archiv.ueberlappung;
        }
        Err(e) => return Some(format!("Archiv: {e}")),
    }
    match index.archiv_liste() {
        Ok(liste) => {
            ergebnis
                .abdeckung
                .extend(
                    liste
                        .into_iter()
                        .filter(|m| !m.from.is_empty())
                        .map(|m| Abdeckung {
                            source: "archive".to_owned(),
                            machine: Some(m.machine),
                            von: m.from,
                            bis: m.to,
                        }),
                )
        }
        Err(e) => return Some(format!("Archiv: {e}")),
    }
    None
}

/// Importiert Neues und liefert die externen Zeilen. Fehler machen den Bericht
/// nicht ungueltig; sie stehen im Importstatus.
fn extern_zeilen(
    konfig: &ExternKonfig,
    preise: &PreisTabelle,
    zeitraum: Berichtszeitraum,
    jetzt_utc: time::OffsetDateTime,
    ausgeschlossen: &HashSet<String>,
) -> (ExternErgebnis, ImportStatus) {
    let start = zeitraum.start_utc(jetzt_utc);
    let fehler_status = |fehler: String| ImportStatus {
        error: Some(fehler),
        ..ImportStatus::default()
    };
    let (index, status) = match &konfig.modus {
        ImportModus::Selbst(grenzen) => {
            let mut index = match ExternIndex::oeffnen_ohne_anlegen(&konfig.index) {
                Ok(index) => index,
                Err(fehler) => return (ExternErgebnis::default(), fehler_status(fehler)),
            };
            let seit = start.map(std::time::SystemTime::from);
            let status = index.importiere(&konfig.wurzeln, seit, *grenzen);
            (index, status)
        }
        ImportModus::Hintergrund(geteilt) => {
            let status = geteilt.lock().map(|s| s.clone()).unwrap_or_default();
            match ExternIndex::oeffnen_lesend(&konfig.index) {
                Ok(Some(index)) => (index, status),
                Ok(None) => return (ExternErgebnis::default(), status),
                Err(fehler) => return (ExternErgebnis::default(), fehler_status(fehler)),
            }
        }
    };
    let ab_tag = start.map(|zeit| zeit.date().to_string());
    let mut ergebnis = ExternErgebnis::default();
    let mut fehler: Option<String> = None;
    match index.gruppen(ab_tag.as_deref(), ausgeschlossen) {
        Ok(gruppen) => {
            for gruppe in &gruppen {
                let z = extern_zeile(gruppe, preise);
                ergebnis.maschinen.push((String::new(), z.clone()));
                ergebnis.zeilen.push(z);
            }
        }
        Err(e) => fehler = Some(e),
    }
    match index.gruppen_je_monat(ab_tag.as_deref(), ausgeschlossen) {
        Ok(gruppen) => ergebnis.monate.extend(
            gruppen
                .iter()
                .map(|(monat, gruppe)| (monat.clone(), extern_zeile(gruppe, preise))),
        ),
        Err(e) => fehler = fehler.or(Some(e)),
    }
    match index.live_abdeckung() {
        Ok(liste) => ergebnis
            .abdeckung
            .extend(liste.into_iter().map(|(source, von, bis)| Abdeckung {
                source,
                machine: None,
                von,
                bis,
            })),
        Err(e) => fehler = fehler.or(Some(e)),
    }
    if fehler.is_none() {
        fehler = extern_archiv_laden(
            &index,
            ab_tag.as_deref(),
            konfig.host.as_deref(),
            preise,
            &mut ergebnis,
        );
    }
    let status = match fehler {
        Some(fehler) => ImportStatus {
            error: Some(fehler),
            ..status
        },
        None => status,
    };
    (ergebnis, status)
}

/// Preiseintrag zum Modell: zuerst beim Haupt-Provider des Backends, sonst
/// exakt (gleiche Modell-ID) bei genau einem anderen Provider. Claude Code und
/// Codex laufen teils gegen fremde APIs (etwa DeepSeek). Mehrdeutig oder
/// nirgends gefunden: `None`.
fn preis_eintrag<'a>(
    preise: &'a PreisTabelle,
    haupt: &str,
    model: &str,
) -> Option<&'a kalnor_ledger::preise::PreisEintrag> {
    if let Some(eintrag) = preise.finde_eintrag(haupt, model) {
        return Some(eintrag);
    }
    let mut treffer = preise
        .eintraege
        .iter()
        .filter(|eintrag| eintrag.model == model && eintrag.provider != haupt);
    match (treffer.next(), treffer.next()) {
        (Some(eintrag), None) => Some(eintrag),
        _ => None,
    }
}

/// Listenpreis fuer aggregierte Tokens. Ohne Tageszeit ist ein Zeitfenster nur
/// eindeutig, wenn es genau eines gibt oder `always` existiert; bei
/// Peak/Off-Peak (DeepSeek) gilt die teurere Peak-Obergrenze. Fenster nach
/// Promptlaenge (Haiku 5.5) brauchen die Laenge je Request, die aggregierte
/// Tokens nicht mehr tragen; solche Eintraege bleiben `unknown`.
fn api_gegenwert(
    preise: &PreisTabelle,
    haupt: &str,
    model: &str,
    zaehler: &TokenZaehler,
) -> Wert<u64> {
    preis_eintrag(preise, haupt, model)
        // Strukturell pruefen, nicht ueber Fensternamen: Der Name des Basisfensters
        // ist in einer Konfig-Ueberschreibung frei waehlbar (etwa `always`).
        .filter(|eintrag| eintrag.fenster.iter().all(|f| f.prompt_ueber.is_none()))
        .and_then(|eintrag| match eintrag.fenster.as_slice() {
            [einziges] => Some(einziges),
            fenster => fenster
                .iter()
                .find(|f| f.name == "always")
                .or_else(|| fenster.iter().find(|f| f.name == "peak")),
        })
        .map_or(Wert::Unbekannt, |fenster| listenpreis(fenster, zaehler))
}

/// API-Gegenwert einer externen Gruppe aus der Preistabelle. Reasoning steckt in
/// den Output-Tokens und wird deshalb nicht zusaetzlich bepreist.
fn extern_zeile(gruppe: &ExternGruppe, preise: &PreisTabelle) -> ModellBericht {
    let anbieter = if gruppe.quelle == QUELLE_CLAUDE {
        "anthropic"
    } else {
        "openai"
    };
    let berechnet = api_gegenwert(
        preise,
        anbieter,
        &gruppe.model,
        &TokenZaehler {
            input_uncached: Wert::Bekannt(gruppe.input_uncached),
            cache_read: Wert::Bekannt(gruppe.cache_read),
            cache_write: Wert::Bekannt(gruppe.cache_write),
            output: Wert::Bekannt(gruppe.output),
            reasoning: Wert::Bekannt(0),
        },
    );
    let bekannt = |zahl: u64| FeldSumme {
        bekannt: zahl,
        unbekannt: 0,
    };
    let unbekannt = FeldSumme {
        bekannt: 0,
        unbekannt: gruppe.anfragen,
    };
    let mut zeile = leer(gruppe.backend, &gruppe.model);
    zeile.origin = "external".to_owned();
    zeile.source = gruppe.quelle.to_owned();
    zeile.anzahl_requests = gruppe.anfragen;
    zeile.anzahl_sitzungen = gruppe.sitzungen;
    zeile.tokens = TokenSummen {
        input_uncached: bekannt(gruppe.input_uncached),
        cache_read: bekannt(gruppe.cache_read),
        cache_write: bekannt(gruppe.cache_write),
        output: bekannt(gruppe.output),
        reasoning: bekannt(gruppe.reasoning),
    };
    zeile.kosten = KostenSummen {
        reported: unbekannt,
        computed: match berechnet {
            Wert::Bekannt(mikro) => bekannt(mikro),
            Wert::Unbekannt => unbekannt,
        },
        billed: unbekannt,
    };
    // Dauer unbekannt: Tokens/s bleibt unbekannt.
    zeile.dauer_ms = unbekannt;
    zeile
}

/// Zeile einer Archivgruppe: API-Gegenwert wie bei externen Zeilen, Sitzungen
/// und Reasoning sind im Archiv nicht vorhanden.
fn archiv_zeile(gruppe: &ArchivGruppe, preise: &PreisTabelle) -> ModellBericht {
    let anbieter = match gruppe.agent {
        "claude" => "anthropic",
        "codex" => "openai",
        _ => "kimi",
    };
    let berechnet = api_gegenwert(
        preise,
        anbieter,
        &gruppe.model,
        &TokenZaehler {
            input_uncached: Wert::Bekannt(gruppe.input_uncached),
            cache_read: Wert::Bekannt(gruppe.cache_read),
            cache_write: Wert::Bekannt(gruppe.cache_write),
            output: Wert::Bekannt(gruppe.output),
            reasoning: Wert::Bekannt(0),
        },
    );
    let bekannt = |zahl: u64| FeldSumme {
        bekannt: zahl,
        unbekannt: 0,
    };
    let unbekannt = FeldSumme {
        bekannt: 0,
        unbekannt: gruppe.anfragen,
    };
    let mut zeile = leer(gruppe.agent, &gruppe.model);
    zeile.origin = "external".to_owned();
    zeile.source = "archive".to_owned();
    zeile.machine = Some(gruppe.machine.clone());
    zeile.anzahl_requests = gruppe.anfragen;
    zeile.tokens = TokenSummen {
        input_uncached: bekannt(gruppe.input_uncached),
        cache_read: bekannt(gruppe.cache_read),
        cache_write: bekannt(gruppe.cache_write),
        output: bekannt(gruppe.output),
        // Das Archiv kennt kein Reasoning.
        reasoning: unbekannt,
    };
    zeile.kosten = KostenSummen {
        reported: unbekannt,
        computed: match berechnet {
            Wert::Bekannt(mikro) => bekannt(mikro),
            Wert::Unbekannt => unbekannt,
        },
        billed: unbekannt,
    };
    zeile.dauer_ms = unbekannt;
    zeile
}

/// Deutsch formatierte Ganzzahl mit Tausenderpunkten.
#[must_use]
pub fn zahl_de(n: u64) -> String {
    let ziffern = n.to_string();
    let mut aus = String::with_capacity(ziffern.len() + ziffern.len() / 3);
    for (i, c) in ziffern.chars().enumerate() {
        if i > 0 && (ziffern.len() - i).is_multiple_of(3) {
            aus.push('.');
        }
        aus.push(c);
    }
    aus
}

pub(crate) fn summe_de(summe: FeldSumme) -> String {
    match (summe.bekannt, summe.unbekannt) {
        (0, u) if u > 0 => "–".to_owned(),
        (b, 0) => zahl_de(b),
        (b, _) => format!("≥ {}", zahl_de(b)),
    }
}

/// Berechnete Kosten als deutscher Dollarbetrag (`≥` bei unbekannten Anteilen).
pub(crate) fn usd_de(summe: FeldSumme) -> String {
    match (summe.bekannt, summe.unbekannt) {
        (0, u) if u > 0 => "–".to_owned(),
        // Unter einem halben Cent nicht als 0,00 zeigen; mit unbekannten
        // Teilen ist nur die Untergrenze 0,00 sicher.
        (b, 0) if b > 0 && b < 5_000 => "< 0,01 $".to_owned(),
        (b, u) => {
            let cent = (b + 5_000) / 10_000;
            let betrag = format!("{},{:02} $", zahl_de(cent / 100), cent % 100);
            if u > 0 {
                format!("≥ {betrag}")
            } else {
                betrag
            }
        }
    }
}

fn kosten_de(zeile: &ModellBericht) -> String {
    let text = usd_de(zeile.kosten.computed);
    if text == "–" {
        return text;
    }
    if zeile.origin == "external" {
        format!("{text} (API-Gegenwert)")
    } else {
        text
    }
}

/// Rechnet ein Raster aus Zellen zu Text: Spalten in `links` linksbuendig,
/// alle anderen rechtsbuendig; Kopfzeile mit Trennlinie.
fn raster_text(raster: &[Vec<String>], links: &[usize]) -> String {
    // Modell- und Maschinennamen stammen auch aus Sitzungsdateien und Archiven
    // (Fremdtext): einzeilig filtern, bevor die Spaltenbreite berechnet wird.
    let raster: Vec<Vec<String>> = raster
        .iter()
        .map(|zeile| {
            zeile
                .iter()
                .map(|zelle| crate::terminal::terminal_sicher_zeile(zelle).into_owned())
                .collect()
        })
        .collect();
    let spalten = raster.first().map_or(0, Vec::len);
    let breite: Vec<usize> = (0..spalten)
        .map(|i| {
            raster
                .iter()
                .map(|z| z[i].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut aus = String::new();
    for (n, zeile) in raster.iter().enumerate() {
        let felder: Vec<String> = zeile
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let luecke = " ".repeat(breite[i] - text.chars().count());
                if links.contains(&i) {
                    format!("{text}{luecke}")
                } else {
                    format!("{luecke}{text}")
                }
            })
            .collect();
        aus.push_str(felder.join("  ").trim_end());
        aus.push('\n');
        if n == 0 {
            aus.push_str(&"-".repeat(breite.iter().sum::<usize>() + 2 * spalten.saturating_sub(1)));
            aus.push('\n');
        }
    }
    aus
}

/// Lesbare Tabelle fuer `kalnor report --by model` (eine Zeile je Modell).
#[must_use]
pub fn text_tabelle(zeilen: &[ModellBericht]) -> String {
    let kopf = [
        "Modell / Backend",
        "Herkunft",
        "Läufe/Sitzungen",
        "Anfragen",
        "Neu",
        "Cache gelesen",
        "Ausgabe",
        "Tokens/s",
        "Kosten",
    ];
    let mut raster: Vec<Vec<String>> = vec![kopf.map(str::to_owned).to_vec()];
    for zeile in zeilen {
        let extern_ = zeile.origin == "external";
        let archiv = zeile.source == "archive";
        raster.push(vec![
            match &zeile.machine {
                Some(maschine) if archiv => {
                    format!("{} / {} (Archiv {maschine})", zeile.model, zeile.backend)
                }
                _ => format!("{} / {}", zeile.model, zeile.backend),
            },
            if extern_ { "extern" } else { "Kalnor" }.to_owned(),
            match (
                archiv,
                extern_,
                if extern_ {
                    zeile.anzahl_sitzungen
                } else {
                    zeile.anzahl_laeufe
                },
            ) {
                (true, _, _) => "–".to_owned(),
                (_, true, 1) => "1 Sitzung".to_owned(),
                (_, true, n) => format!("{} Sitzungen", zahl_de(n)),
                (_, false, 1) => "1 Lauf".to_owned(),
                (_, false, n) => format!("{} Läufe", zahl_de(n)),
            },
            zahl_de(zeile.anzahl_requests),
            summe_de(zeile.tokens.neu()),
            summe_de(zeile.tokens.cache_read),
            summe_de(zeile.tokens.output),
            match zeile.tokens_pro_sekunde {
                Wert::Bekannt(rate) => zahl_de(rate),
                Wert::Unbekannt => "–".to_owned(),
            },
            kosten_de(zeile),
        ]);
    }
    raster_text(&raster, &[0, 1, 8])
}

/// Lesbare Tabelle fuer `kalnor report --by system` (eine Zeile je Backend,
/// ueber alle Herkuenfte).
#[must_use]
pub fn text_tabelle_system(je_backend: &BTreeMap<String, ModellBericht>) -> String {
    let kopf = [
        "System",
        "Läufe",
        "Sitzungen",
        "Anfragen",
        "Neu",
        "Cache gelesen",
        "Ausgabe",
        "Kosten",
    ];
    let mut raster: Vec<Vec<String>> = vec![kopf.map(str::to_owned).to_vec()];
    for (name, zeile) in je_backend {
        raster.push(vec![
            name.clone(),
            zahl_de(zeile.anzahl_laeufe),
            zahl_de(zeile.anzahl_sitzungen),
            zahl_de(zeile.anzahl_requests),
            summe_de(zeile.tokens.neu()),
            summe_de(zeile.tokens.cache_read),
            summe_de(zeile.tokens.output),
            usd_de(zeile.kosten.computed),
        ]);
    }
    raster_text(&raster, &[0])
}

/// Lesbare Tabelle fuer `kalnor report --by month`: eine Zeile je Monat,
/// Spalten je System (Tokens neu), dazu Summe, Cache gelesen und Kosten.
#[must_use]
pub fn text_tabelle_monat(zeilen: &[MonatsZeile]) -> String {
    let systeme: BTreeSet<&str> = zeilen.iter().map(|z| z.backend.as_str()).collect();
    let monate: BTreeSet<&str> = zeilen.iter().map(|z| z.month.as_str()).collect();
    let mut kopf = vec!["Monat".to_owned()];
    kopf.extend(systeme.iter().map(|s| (*s).to_owned()));
    kopf.extend(["Summe neu", "Cache gelesen", "Kosten"].map(str::to_owned));
    let mut raster = vec![kopf];
    for monat in monate {
        let mut summe = leer("all", "all");
        let mut zeile = vec![monat.to_owned()];
        for system in &systeme {
            let treffer = zeilen
                .iter()
                .find(|z| z.month == monat && z.backend == *system);
            zeile.push(treffer.map_or_else(|| "–".to_owned(), |z| summe_de(z.tokens.neu())));
            if let Some(z) = treffer {
                summe.tokens.input_uncached =
                    feld_plus(summe.tokens.input_uncached, z.tokens.input_uncached);
                summe.tokens.cache_write =
                    feld_plus(summe.tokens.cache_write, z.tokens.cache_write);
                summe.tokens.output = feld_plus(summe.tokens.output, z.tokens.output);
                summe.tokens.cache_read = feld_plus(summe.tokens.cache_read, z.tokens.cache_read);
                summe.kosten.computed = feld_plus(summe.kosten.computed, z.kosten.computed);
            }
        }
        zeile.push(summe_de(summe.tokens.neu()));
        zeile.push(summe_de(summe.tokens.cache_read));
        zeile.push(usd_de(summe.kosten.computed));
        raster.push(zeile);
    }
    raster_text(&raster, &[0])
}

/// `2026-11-13` als `13.11.2026`; unlesbare Eingaben bleiben unveraendert.
#[must_use]
pub fn datum_de(tag: &str) -> String {
    match tag.split('-').collect::<Vec<_>>().as_slice() {
        [j, m, t] if j.len() == 4 && m.len() == 2 && t.len() == 2 => format!("{t}.{m}.{j}"),
        _ => tag.to_owned(),
    }
}

/// Eine „Daten seit“-Zeile fuer die CLI.
#[must_use]
pub fn abdeckung_text(abdeckung: &Abdeckung) -> String {
    let name = match (abdeckung.source.as_str(), &abdeckung.machine) {
        ("ledger", _) => "Kalnor-Ledger".to_owned(),
        ("claude_code", _) => "Claude Code (live)".to_owned(),
        ("codex_cli", _) => "Codex (live)".to_owned(),
        ("archive", Some(maschine)) => format!("Archiv {maschine}"),
        (anderes, _) => anderes.to_owned(),
    };
    format!(
        "Daten seit: {name}: {} bis {}",
        datum_de(&abdeckung.von),
        datum_de(&abdeckung.bis)
    )
}

/// Leitet den Abrechnungsmodus aus dem Backend des Laufs ab.
pub(crate) fn billing_modus(ereignisse: &[Ereignis]) -> BillingModus {
    let backend = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet.backend.as_str()),
            _ => None,
        })
        .unwrap_or("unknown");
    match backend {
        "claude" | "codex" | "agy" => BillingModus::SubscriptionSeat,
        "local" | "lokal" => BillingModus::Local,
        id => match crate::backend::registry_anbieter(id).map(|a| a.billing_mode) {
            Some(Abrechnung::ApiMetered) => BillingModus::ApiMetered,
            Some(Abrechnung::SelfHosted) => BillingModus::Local,
            None => BillingModus::Unbekannt,
        },
    }
}

fn setze_tokens_pro_sekunde(bericht: &mut ModellBericht) {
    bericht.tokens_pro_sekunde =
        kalnor_ledger::bericht::rate_aus(bericht.rate_output_tokens, bericht.rate_duration_ms);
}

/// Fasst Zeilen zu einer Summenzeile samt Tokens pro Sekunde zusammen.
pub(crate) fn summiere(zeilen: &[ModellBericht]) -> ModellBericht {
    let mut summe = leer("all", "all");
    for zeile in zeilen {
        addiere(&mut summe, zeile);
    }
    setze_tokens_pro_sekunde(&mut summe);
    summe
}

fn leer(backend: &str, model: &str) -> ModellBericht {
    ModellBericht {
        backend: backend.to_owned(),
        model: model.to_owned(),
        origin: "all".to_owned(),
        source: "all".to_owned(),
        machine: None,
        anzahl_sitzungen: 0,
        anzahl_laeufe: 0,
        anzahl_requests: 0,
        tokens: TokenSummen::default(),
        kosten: KostenSummen::default(),
        dauer_ms: Default::default(),
        tokens_pro_sekunde: Wert::Unbekannt,
        run_ids: Vec::new(),
        rate_duration_ms: 0,
        rate_output_tokens: 0,
    }
}

fn addiere(ziel: &mut ModellBericht, quelle: &ModellBericht) {
    ziel.anzahl_laeufe = ziel.anzahl_laeufe.saturating_add(quelle.anzahl_laeufe);
    ziel.anzahl_requests = ziel.anzahl_requests.saturating_add(quelle.anzahl_requests);
    ziel.anzahl_sitzungen = ziel
        .anzahl_sitzungen
        .saturating_add(quelle.anzahl_sitzungen);
    ziel.tokens.input_uncached =
        feld_plus(ziel.tokens.input_uncached, quelle.tokens.input_uncached);
    ziel.tokens.cache_read = feld_plus(ziel.tokens.cache_read, quelle.tokens.cache_read);
    ziel.tokens.cache_write = feld_plus(ziel.tokens.cache_write, quelle.tokens.cache_write);
    ziel.tokens.output = feld_plus(ziel.tokens.output, quelle.tokens.output);
    ziel.tokens.reasoning = feld_plus(ziel.tokens.reasoning, quelle.tokens.reasoning);
    ziel.kosten.reported = feld_plus(ziel.kosten.reported, quelle.kosten.reported);
    ziel.kosten.computed = feld_plus(ziel.kosten.computed, quelle.kosten.computed);
    ziel.kosten.billed = feld_plus(ziel.kosten.billed, quelle.kosten.billed);
    ziel.dauer_ms = feld_plus(ziel.dauer_ms, quelle.dauer_ms);
    ziel.rate_duration_ms = ziel
        .rate_duration_ms
        .saturating_add(quelle.rate_duration_ms);
    ziel.rate_output_tokens = ziel
        .rate_output_tokens
        .saturating_add(quelle.rate_output_tokens);
}

fn feld_plus(
    a: kalnor_ledger::bericht::FeldSumme,
    b: kalnor_ledger::bericht::FeldSumme,
) -> kalnor_ledger::bericht::FeldSumme {
    kalnor_ledger::bericht::FeldSumme {
        bekannt: a.bekannt.saturating_add(b.bekannt),
        unbekannt: a.unbekannt.saturating_add(b.unbekannt),
    }
}

#[cfg(test)]
mod tests {
    use kalnor_ledger::preise::{FensterEintrag, PreisEintrag};

    use super::*;

    #[test]
    fn kosten_mit_zwei_nachkommastellen() {
        let s = |bekannt, unbekannt| usd_de(FeldSumme { bekannt, unbekannt });
        assert_eq!(s(18_400, 0), "0,02 $");
        assert_eq!(s(53_613_209, 0), "53,61 $");
        assert_eq!(s(4_000, 0), "< 0,01 $");
        assert_eq!(s(0, 0), "0,00 $");
        assert_eq!(s(0, 3), "–");
    }

    fn tabelle(eintraege: Vec<PreisEintrag>) -> PreisTabelle {
        PreisTabelle {
            version: "test".to_owned(),
            quelle: "test".to_owned(),
            eintraege,
        }
    }

    fn gruppe(model: &str) -> ExternGruppe {
        ExternGruppe {
            quelle: QUELLE_CLAUDE,
            backend: "claude",
            model: model.to_owned(),
            anfragen: 4,
            sitzungen: 2,
            input_uncached: 1_000_000,
            cache_read: 2_000_000,
            cache_write: 0,
            output: 1_000_000,
            reasoning: 500_000,
        }
    }

    #[test]
    fn externe_zeile_rechnet_api_gegenwert_ohne_reasoning_doppelt() {
        let preise = tabelle(vec![PreisEintrag {
            provider: "anthropic".to_owned(),
            model: "m1".to_owned(),
            fenster: vec![FensterEintrag {
                name: "always".to_owned(),
                prompt_ueber: None,
                input_uncached_micro_usd_per_mtok: Wert::Bekannt(1_000_000),
                cache_read_micro_usd_per_mtok: Wert::Bekannt(100_000),
                cache_write_micro_usd_per_mtok: Wert::Bekannt(1_250_000),
                output_micro_usd_per_mtok: Wert::Bekannt(5_000_000),
                reasoning_micro_usd_per_mtok: Wert::Bekannt(5_000_000),
            }],
        }]);
        let zeile = extern_zeile(&gruppe("m1"), &preise);
        assert_eq!(zeile.origin, "external");
        assert_eq!(zeile.anzahl_sitzungen, 2);
        assert_eq!(
            zeile.kosten.computed.bekannt,
            1_000_000 + 200_000 + 5_000_000
        );
        assert_eq!(zeile.tokens.reasoning.bekannt, 500_000);
        assert_eq!(zeile.tokens_pro_sekunde, Wert::Unbekannt);
        let ohne = extern_zeile(&gruppe("unbekannt"), &preise);
        assert_eq!(ohne.kosten.computed.unbekannt, 4);
        assert_eq!(ohne.kosten.computed.bekannt, 0);
    }

    #[test]
    fn zahlen_deutsch_und_tabelle_ohne_interne_schluessel() {
        assert_eq!(zahl_de(0), "0");
        assert_eq!(zahl_de(999), "999");
        assert_eq!(zahl_de(1_234_567), "1.234.567");
        let mut zeile = leer("claude", "mx");
        zeile.origin = "external".to_owned();
        zeile.anzahl_sitzungen = 2;
        zeile.anzahl_requests = 1500;
        zeile.tokens.output = FeldSumme {
            bekannt: 10,
            unbekannt: 0,
        };
        zeile.tokens.cache_read = FeldSumme {
            bekannt: 9_000,
            unbekannt: 0,
        };
        zeile.kosten.computed = FeldSumme {
            bekannt: 1_234_000,
            unbekannt: 0,
        };
        let text = text_tabelle(&[zeile]);
        assert!(text.contains("mx / claude"), "{text}");
        assert!(
            text.contains("2 Sitzungen") && text.contains("1.500"),
            "{text}"
        );
        assert!(
            text.contains("9.000") && text.contains("1,23 $ (API-Gegenwert)"),
            "{text}"
        );
        assert!(
            !text.contains("anzahl_") && !text.contains("bekannt"),
            "{text}"
        );
    }

    #[test]
    fn herkunft_trennt_und_summiert_ohne_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("projects/p");
        std::fs::create_dir_all(&claude).unwrap();
        let jetzt = time::OffsetDateTime::now_utc();
        let zeile = format!(
            r#"{{"type":"assistant","timestamp":"{}","sessionId":"s","requestId":"r","message":{{"id":"m","model":"mx","usage":{{"input_tokens":1,"output_tokens":9}}}}}}"#,
            jetzt
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        );
        std::fs::write(claude.join("a.jsonl"), zeile + "\n").unwrap();
        let konfig = ExternKonfig {
            index: tmp.path().join("d/idx.sqlite"),
            wurzeln: Wurzeln {
                claude_projekte: Some(tmp.path().join("projects")),
                codex_sitzungen: None,
            },
            modus: ImportModus::Selbst(Grenzen::CLI),
            host: None,
        };
        let preise = tabelle(vec![]);
        let hole = |herkunft| {
            laden(
                None,
                &preise,
                Berichtszeitraum::Heute,
                None,
                jetzt,
                herkunft,
                Some(&konfig),
            )
            .unwrap()
        };
        let alle = hole(Herkunft::Alle);
        assert_eq!(alle.origin, "all");
        assert_eq!(alle.total.anzahl_requests, 1);
        assert_eq!(alle.by_model[0].origin, "external");
        assert_eq!(alle.by_backend["claude"].tokens.output.bekannt, 9);
        assert_eq!(hole(Herkunft::Extern).total.anzahl_requests, 1);
        let nur_kalnor = hole(Herkunft::Kalnor);
        assert!(nur_kalnor.by_model.is_empty() && nur_kalnor.external_import.is_none());
    }

    #[test]
    fn archivueberlappung_erscheint_im_bericht_ohne_doppelzaehlung() {
        use crate::verbrauch_archiv::{Archiv, ArchivZeile};

        let dir = tempfile::tempdir().unwrap();
        let mut konfig = ExternKonfig {
            index: dir.path().join("extern.sqlite"),
            wurzeln: Wurzeln::default(),
            modus: ImportModus::Selbst(Grenzen::CLI),
            host: Some("test-win".to_owned()),
        };
        let mut index = ExternIndex::oeffnen(&konfig.index).unwrap();
        index
            .archiv_ersetzen(&Archiv {
                machine: "desktop-test-win".to_owned(),
                host: "test-win".to_owned(),
                source_rows: 1,
                rows: vec![ArchivZeile {
                    agent: "codex",
                    day: "2026-10-01".to_owned(),
                    model: "m".to_owned(),
                    inp: 90,
                    cr: 0,
                    cw: 0,
                    out: 12,
                    requests: 3,
                }],
            })
            .unwrap();
        index.conn.execute(
            "INSERT INTO requests VALUES('codex_cli','test-request','test-session','2026-10-01','m',1,0,0,1,0)",
            [],
        ).unwrap();
        drop(index);
        let vor = time::OffsetDateTime::now_utc();
        let berichte = |konfig: &ExternKonfig, herkunft| {
            laden(
                None,
                &tabelle(vec![]),
                Berichtszeitraum::Gesamt,
                None,
                vor,
                herkunft,
                Some(konfig),
            )
            .unwrap()
        };
        let bericht = berichte(&konfig, Herkunft::Extern);
        assert_eq!(bericht.total.anzahl_requests, 1);
        assert_eq!(bericht.by_month[0].anzahl_requests, 1);
        assert_eq!(
            serde_json::to_value(bericht).unwrap()["archive_overlap"],
            serde_json::json!({"affected_agent_days": 1, "local_host_known": true})
        );
        konfig.host = None;
        let bericht = berichte(&konfig, Herkunft::Extern);
        assert_eq!(bericht.total.anzahl_requests, 1);
        assert!(!bericht.archive_overlap.unwrap().local_host_known);
        assert!(
            berichte(&konfig, Herkunft::Kalnor)
                .archive_overlap
                .is_none()
        );
    }

    #[test]
    fn archivzeilen_tragen_kennzeichen_und_beachten_zeitraum_und_herkunft() {
        use crate::verbrauch_archiv::{Archiv, ArchivZeile};
        let tmp = tempfile::tempdir().unwrap();
        let index = tmp.path().join("d/idx.sqlite");
        let zeile = |agent: &'static str, day: &str| ArchivZeile {
            agent,
            day: day.to_owned(),
            model: if agent == "kimi" { "k3" } else { "m1" }.to_owned(),
            inp: 10,
            cr: 20,
            cw: 5,
            out: 7,
            requests: 3,
        };
        let jetzt = time::OffsetDateTime::now_utc();
        let heute = jetzt.date().to_string();
        ExternIndex::oeffnen(&index)
            .unwrap()
            .archiv_ersetzen(&Archiv {
                machine: "host-win".to_owned(),
                host: "host-win".to_owned(),
                source_rows: 3,
                rows: vec![
                    zeile("claude", "2026-01-01"),
                    zeile("kimi", "2026-01-01"),
                    zeile("claude", &heute),
                ],
            })
            .unwrap();
        let konfig = ExternKonfig {
            index,
            wurzeln: Wurzeln::default(),
            modus: ImportModus::Selbst(Grenzen::CLI),
            host: Some("fremd".to_owned()),
        };
        let preise = tabelle(vec![PreisEintrag {
            provider: "anthropic".to_owned(),
            model: "m1".to_owned(),
            fenster: vec![FensterEintrag {
                name: "always".to_owned(),
                prompt_ueber: None,
                input_uncached_micro_usd_per_mtok: Wert::Bekannt(1_000_000),
                cache_read_micro_usd_per_mtok: Wert::Bekannt(0),
                cache_write_micro_usd_per_mtok: Wert::Bekannt(0),
                output_micro_usd_per_mtok: Wert::Bekannt(0),
                reasoning_micro_usd_per_mtok: Wert::Bekannt(0),
            }],
        }]);
        let hole = |zeitraum, herkunft| {
            laden(
                None,
                &preise,
                zeitraum,
                None,
                jetzt,
                herkunft,
                Some(&konfig),
            )
            .unwrap()
        };
        let alle = hole(Berichtszeitraum::Gesamt, Herkunft::Alle);
        assert_eq!(alle.total.anzahl_requests, 9);
        let claude = alle
            .by_model
            .iter()
            .filter(|z| z.backend == "claude")
            .max_by_key(|z| z.anzahl_requests)
            .unwrap();
        assert_eq!(claude.source, "archive");
        assert_eq!(claude.machine.as_deref(), Some("host-win"));
        assert_eq!(claude.origin, "external");
        assert_eq!(claude.anzahl_sitzungen, 0);
        assert_eq!(claude.tokens.input_uncached.bekannt, 20);
        // Preis nur fuer claude/m1: 20 Tokens zu 1 USD/Mtok = 20 Mikro-USD
        assert_eq!(claude.kosten.computed.bekannt, 20);
        let kimi = alle.by_model.iter().find(|z| z.backend == "kimi").unwrap();
        assert_eq!(kimi.kosten.computed.unbekannt, 3);
        assert!(text_tabelle(&alle.by_model).contains("m1 / claude (Archiv host-win)"));
        // Zeitraum heute: nur die Zeile von heute
        assert_eq!(
            hole(Berichtszeitraum::Heute, Herkunft::Alle)
                .total
                .anzahl_requests,
            3
        );
        // nur Kalnor: kein Archiv
        assert_eq!(
            hole(Berichtszeitraum::Gesamt, Herkunft::Kalnor)
                .total
                .anzahl_requests,
            0
        );
        assert_eq!(
            hole(Berichtszeitraum::Gesamt, Herkunft::Extern)
                .total
                .anzahl_requests,
            9
        );
    }

    #[test]
    fn system_monat_und_abdeckung_ueber_alle_herkuenfte_mit_entdoppelung() {
        use crate::verbrauch_archiv::{Archiv, ArchivZeile};
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("projects/p");
        std::fs::create_dir_all(&claude).unwrap();
        // Live: ein Claude-Request am 2026-11-02
        let live = r#"{"type":"assistant","timestamp":"2026-11-02T10:00:00Z","sessionId":"s","requestId":"r","message":{"id":"m","model":"mx","usage":{"input_tokens":1,"output_tokens":9}}}"#;
        std::fs::write(claude.join("a.jsonl"), format!("{live}\n")).unwrap();
        let index = tmp.path().join("d/idx.sqlite");
        let zeile = |agent: &'static str, day: &str, requests: u64| ArchivZeile {
            agent,
            day: day.to_owned(),
            model: "mx".to_owned(),
            inp: 10,
            cr: 20,
            cw: 5,
            out: 7,
            requests,
        };
        let rows = vec![
            // vor Live-Beginn und ueber die Monatsgrenze: zaehlt
            zeile("claude", "2026-10-31", 2),
            zeile("claude", "2026-09-15", 4),
            // Live hat diesen Tag: faellt fuer die eigene Maschine weg
            zeile("claude", "2026-11-02", 100),
            // Kimi zaehlt immer
            zeile("kimi", "2026-11-02", 3),
        ];
        let mut idx = ExternIndex::oeffnen(&index).unwrap();
        idx.archiv_ersetzen(&Archiv {
            machine: "eigene".to_owned(),
            host: "dieser-host".to_owned(),
            source_rows: 4,
            rows,
        })
        .unwrap();
        drop(idx);
        let konfig = ExternKonfig {
            index,
            wurzeln: Wurzeln {
                claude_projekte: Some(tmp.path().join("projects")),
                codex_sitzungen: None,
            },
            modus: ImportModus::Selbst(Grenzen::CLI),
            host: Some("dieser-host".to_owned()),
        };
        let jetzt = time::OffsetDateTime::now_utc();
        let bericht = laden(
            None,
            &tabelle(vec![]),
            Berichtszeitraum::Gesamt,
            None,
            jetzt,
            Herkunft::Alle,
            Some(&konfig),
        )
        .unwrap();
        // je System: Live (1) + Archiv ohne den doppelten Tag (2 + 4), Kimi 3
        assert_eq!(bericht.by_backend["claude"].anzahl_requests, 7);
        assert_eq!(bericht.by_backend["kimi"].anzahl_requests, 3);
        assert_eq!(bericht.total.anzahl_requests, 10);
        let monat = |m: &str, b: &str| {
            bericht
                .by_month
                .iter()
                .find(|z| z.month == m && z.backend == b)
                .map(|z| z.anzahl_requests)
        };
        assert_eq!(monat("2026-09", "claude"), Some(4));
        assert_eq!(monat("2026-10", "claude"), Some(2));
        assert_eq!(monat("2026-11", "claude"), Some(1));
        assert_eq!(monat("2026-11", "kimi"), Some(3));
        assert_eq!(monat("2026-12", "claude"), None);
        let summe: u64 = bericht.by_month.iter().map(|z| z.anzahl_requests).sum();
        assert_eq!(summe, bericht.total.anzahl_requests);
        // Neu-Tokens im November: Live 1 + 9, Kimi 10 + 5 + 7
        let nov_claude = bericht
            .by_month
            .iter()
            .find(|z| z.month == "2026-11" && z.backend == "claude")
            .unwrap();
        assert_eq!(nov_claude.tokens.neu().bekannt, 10);
        // Abdeckung je Quelle, ohne Zeitfilter
        let quelle = |s: &str| bericht.coverage.iter().find(|a| a.source == s);
        let live = quelle("claude_code").unwrap();
        assert_eq!(
            (live.von.as_str(), live.bis.as_str()),
            ("2026-11-02", "2026-11-02")
        );
        let archiv = quelle("archive").unwrap();
        assert_eq!(archiv.machine.as_deref(), Some("eigene"));
        assert_eq!(
            (archiv.von.as_str(), archiv.bis.as_str()),
            ("2026-09-15", "2026-11-02")
        );
        assert!(quelle("ledger").is_none() && quelle("codex_cli").is_none());
        // Zeitraum heute: Monatsverlauf folgt dem Zeitraum (kein Archiv von 2026)
        let heute = laden(
            None,
            &tabelle(vec![]),
            Berichtszeitraum::Heute,
            None,
            jetzt,
            Herkunft::Alle,
            Some(&konfig),
        )
        .unwrap();
        assert!(heute.by_month.is_empty());
        assert_eq!(heute.coverage.len(), bericht.coverage.len());
        // Tabellen
        assert!(datum_de("2026-11-02") == "02.11.2026");
        let text = text_tabelle_monat(&bericht.by_month);
        assert!(
            text.contains("2026-10") && text.contains("claude") && text.contains("kimi"),
            "{text}"
        );
        let text = text_tabelle_system(&bericht.by_backend);
        assert!(
            text.contains("claude") && text.contains("Sitzungen"),
            "{text}"
        );
        assert_eq!(
            abdeckung_text(archiv),
            "Daten seit: Archiv eigene: 15.09.2026 bis 02.11.2026"
        );
    }

    #[test]
    fn preis_fallback_nur_bei_exaktem_eindeutigem_treffer() {
        let fenster = |preis| FensterEintrag {
            name: "always".to_owned(),
            prompt_ueber: None,
            input_uncached_micro_usd_per_mtok: Wert::Bekannt(preis),
            cache_read_micro_usd_per_mtok: Wert::Bekannt(0),
            cache_write_micro_usd_per_mtok: Wert::Bekannt(0),
            output_micro_usd_per_mtok: Wert::Bekannt(0),
            reasoning_micro_usd_per_mtok: Wert::Bekannt(0),
        };
        let eintrag = |provider: &str, model: &str, preis| PreisEintrag {
            provider: provider.to_owned(),
            model: model.to_owned(),
            fenster: vec![fenster(preis)],
        };
        let preise = tabelle(vec![
            eintrag("anthropic", "claude-x", 1_000_000),
            eintrag("deepseek", "deepseek-flash", 2_000_000),
            eintrag("deepseek", "doppelt", 3_000_000),
            eintrag("kimi", "doppelt", 4_000_000),
        ]);
        let zaehler = TokenZaehler {
            input_uncached: Wert::Bekannt(1_000_000),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(0),
            reasoning: Wert::Bekannt(0),
        };
        let preis = |haupt: &str, modell: &str| api_gegenwert(&preise, haupt, modell, &zaehler);
        // Haupt-Provider hat Vorrang
        assert_eq!(preis("anthropic", "claude-x"), Wert::Bekannt(1_000_000));
        // Fallback: eindeutig bei genau einem anderen Provider (claude und codex)
        assert_eq!(
            preis("anthropic", "deepseek-flash"),
            Wert::Bekannt(2_000_000)
        );
        assert_eq!(preis("openai", "deepseek-flash"), Wert::Bekannt(2_000_000));
        // mehrdeutig, Praefix und unbekannt bleiben unbekannt
        assert_eq!(preis("anthropic", "doppelt"), Wert::Unbekannt);
        assert_eq!(preis("anthropic", "deepseek"), Wert::Unbekannt);
        assert_eq!(preis("anthropic", "nirgends"), Wert::Unbekannt);
        // Archivzeile (Backend codex) nutzt denselben Fallback
        let mut g = gruppe("deepseek-flash");
        g.quelle = crate::extern_verbrauch::QUELLE_CODEX;
        g.backend = "codex";
        let zeile = extern_zeile(&g, &preise);
        assert_eq!(zeile.kosten.computed.bekannt, 2_000_000);
    }

    #[test]
    fn promptlaengen_stufen_bleiben_bei_aggregierten_tokens_unbekannt() {
        let preise = PreisTabelle::eingebettet().unwrap();
        let zaehler = TokenZaehler {
            input_uncached: Wert::Bekannt(1_000),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(1_000),
            reasoning: Wert::Bekannt(0),
        };
        assert_eq!(
            api_gegenwert(preise, "anthropic", "claude-haiku-5-5", &zaehler),
            Wert::Unbekannt
        );
        // Andere Modelle bleiben bepreist.
        assert!(
            api_gegenwert(preise, "anthropic", "claude-haiku-4-5", &zaehler)
                .bekannt()
                .is_some()
        );
    }

    #[test]
    fn promptlaengen_stufen_sind_unabhaengig_vom_fensternamen_unbekannt() {
        // Konfig-Ueberschreibung mit Basisfenster `always` und einer Stufe: gueltig
        // fuer `laden`, aber ohne Promptlaenge je Request nicht bepreisbar.
        let fenster = |name: &str, ueber: &str| {
            format!(
                r#"{{"name":"{name}",{ueber}"input_uncached_micro_usd_per_mtok":100000,"cache_read_micro_usd_per_mtok":10000,"cache_write_micro_usd_per_mtok":200000,"output_micro_usd_per_mtok":500000,"reasoning_micro_usd_per_mtok":500000}}"#
            )
        };
        let text = format!(
            r#"{{"version":"v3","source":"test","entries":[{{"provider":"anthropic","model":"claude-haiku-5-5","windows":[{},{}]}}]}}"#,
            fenster("always", ""),
            fenster("over_100k", r#""prompt_tokens_over":100000,"#)
        );
        let preise = kalnor_ledger::preise::laden(&text).unwrap();
        let zaehler = TokenZaehler {
            input_uncached: Wert::Bekannt(1_000),
            cache_read: Wert::Bekannt(0),
            cache_write: Wert::Bekannt(0),
            output: Wert::Bekannt(1_000),
            reasoning: Wert::Bekannt(0),
        };
        assert_eq!(
            api_gegenwert(&preise, "anthropic", "claude-haiku-5-5", &zaehler),
            Wert::Unbekannt
        );
    }
}
