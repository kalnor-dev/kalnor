//! Metadata updates, archive/trash transitions, deletion, and retention sweep.

use super::*;

// ---------- Aktionen auf Metadaten ----------

/// `body` ist ein JSON-Objekt mit beliebigen Feldern aus `title`, `pinned`, `unread`, `project`,
/// `read`, `local_only`; `null` bei `title` und `project` nimmt den Wert zurueck.
pub(super) fn meta_setzen(
    g: &mut Gespraeche,
    projekte: &Projekte,
    id: &str,
    body: &Map<String, Value>,
    jetzt: OffsetDateTime,
) -> Ergebnis<()> {
    for schluessel in body.keys() {
        if !["title", "pinned", "unread", "project", "read", "local_only"]
            .contains(&schluessel.as_str())
        {
            return Err(Fehl::eingabe("Invalid input"));
        }
    }
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() {
        return Err(Fehl::nicht_gefunden("Conversation is permanently deleted"));
    }
    if let Some(titel) = body.get("title") {
        m.title = if titel.is_null() {
            None
        } else {
            Some(text_pruefen(titel, MAX_TITEL, "Titel ungültig")?)
        };
    }
    if let Some(wert) = body.get("pinned") {
        m.pinned = wert.as_bool().ok_or(Fehl::eingabe("Invalid input"))?;
    }
    if let Some(wert) = body.get("unread") {
        m.unread = wert.as_bool().ok_or(Fehl::eingabe("Invalid input"))?;
    }
    if body.get("read").and_then(Value::as_bool) == Some(true) {
        m.unread = false;
        m.read_at = Some(zeit_text(jetzt));
    }
    if let Some(projekt) = body.get("project") {
        m.project = match projekt.as_str() {
            _ if projekt.is_null() => None,
            Some("none") => Some("none".to_owned()),
            Some(pid) if projekte.projects.iter().any(|p| p.id == pid) => Some(pid.to_owned()),
            _ => return Err(Fehl::eingabe("Unknown project")),
        };
    }
    if let Some(wert) = body.get("local_only") {
        let sperren = wert.as_bool().ok_or(Fehl::eingabe("Invalid input"))?;
        if !sperren && m.local_only {
            return Err(Fehl::konflikt(
                "The strict local lock cannot be removed for this conversation. Start a new conversation if needed.",
            ));
        }
        if sperren {
            m.local_only = true;
        }
    }
    Ok(())
}

pub(super) fn archivieren(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) -> Ergebnis<()> {
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() || m.trashed_at.is_some() {
        return Err(Fehl::konflikt("Conversation is in the trash"));
    }
    m.archived_at = Some(zeit_text(jetzt));
    m.archived_by = None;
    m.notice = false;
    Ok(())
}

/// Aus dem Papierkorb zurueck (an den frueheren Platz) bzw. aus dem Archiv in die Liste.
pub(super) fn wiederherstellen(
    g: &mut Gespraeche,
    id: &str,
    jetzt: OffsetDateTime,
) -> Ergebnis<()> {
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() {
        return Err(Fehl::konflikt("Conversation is permanently deleted"));
    }
    m.members = None;
    if m.trashed_at.take().is_none() {
        m.archived_at = None;
        m.archived_by = None;
        m.notice = false;
    }
    m.kept_at = Some(zeit_text(jetzt));
    Ok(())
}

pub(super) fn in_papierkorb(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) -> Ergebnis<()> {
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() {
        return Err(Fehl::konflikt("Conversation is permanently deleted"));
    }
    if m.trashed_at.is_some() {
        return Err(Fehl::konflikt("Conversation is already in the trash"));
    }
    m.trashed_at = Some(zeit_text(jetzt));
    m.pinned = false;
    Ok(())
}

// ---------- Struktur der Laeufe (aus dem Ledger) ----------

pub(super) struct LaufInfo {
    pub(super) id: String,
    pub(super) vorgaenger: Option<String>,
    pub(super) ketten_eltern: Option<String>,
    pub(super) start: String,
    pub(super) letzte: Option<OffsetDateTime>,
    pub(super) terminal: bool,
    /// Schluessel von Sitzungsdatei und Arbeitskopie.
    pub(super) sitzung: Option<String>,
    pub(super) cwd: Option<String>,
    /// True nur, wenn `run_started` eindeutig das lokale Backend meldet (fail-closed).
    pub(super) ist_lokal: bool,
}

/// Ein Gespraech der Liste: Wurzel, Folgekette und Schrittlaeufe.
pub(super) struct Eintrag {
    pub(super) wurzel: String,
    pub(super) laeufe: Vec<usize>,
}

pub(super) fn laeufe_lesen(ledger: &SqliteLedger) -> Ergebnis<Vec<LaufInfo>> {
    let zustaende = ledger
        .alle_zustaende()
        .map_err(|_| Fehl::intern("Could not read ledger"))?;
    let mut ausgabe = Vec::with_capacity(zustaende.len());
    for lauf in &zustaende {
        let ereignisse = ledger
            .ereignisse(&lauf.run_id)
            .map_err(|_| Fehl::intern("Could not read ledger"))?;
        let start = crate::web::lauf_start(&ereignisse);
        let ist_lokal =
            start.is_some_and(|s| crate::web::externer_backend_name(&s.backend) == "local");
        ausgabe.push(LaufInfo {
            id: lauf.run_id.as_str().to_owned(),
            vorgaenger: crate::web::folge_vorgaenger(ledger, &ereignisse),
            ketten_eltern: crate::web::ketten_eltern(ledger, &ereignisse),
            start: ereignisse.first().map(|e| e.ts.clone()).unwrap_or_default(),
            letzte: ereignisse.last().and_then(|e| zeit_lesen(&e.ts)),
            terminal: crate::befehle::ist_terminal_zustand(&lauf.zustand),
            sitzung: start
                .and_then(|s| s.arbeitskopie_schluessel())
                .map(str::to_owned),
            cwd: start.and_then(|s| s.cwd.bekannt().cloned()),
            ist_lokal,
        });
    }
    Ok(ausgabe)
}

/// Verwendet genau die Gesprächsgrenzen, die GET /api/runs an die Oberfläche liefert.
pub(super) fn eintraege_bauen(
    laeufe: &[LaufInfo],
    meta: &BTreeMap<String, Meta>,
) -> Ergebnis<Vec<Eintrag>> {
    let knoten: Vec<_> = laeufe.iter().map(liste::Knoten::from).collect();
    liste::gruppieren(&knoten, meta)
}

/// Ordnet die sichtbaren Läufe ihrem fortsetzbaren Zweigende zu, einschließlich
/// archivierter Gruppen. Papierkorb und Grabsteine verbergen ihre festgehaltenen
/// Mitglieder. Ein Kettenschritt bleibt als eigenständiger Lauf adressierbar.
pub(crate) fn chat_laufziele(
    daten: &Path,
    ledger: &SqliteLedger,
) -> Result<HashMap<String, String>, String> {
    let g = datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)).map_err(|f| f.1.to_owned())?;
    let meta = g.map(|g| g.conversations).unwrap_or_default();
    let laeufe = laeufe_lesen(ledger).map_err(|f| f.1.to_owned())?;
    let mut ziele = HashMap::new();
    for zeile in eintraege_bauen(&laeufe, &meta).map_err(|f| f.1.to_owned())? {
        if meta
            .get(&zeile.wurzel)
            .is_some_and(|m| m.trashed_at.is_some() || m.purged_at.is_some())
        {
            continue;
        }
        let spitze = zeile
            .laeufe
            .iter()
            .rev()
            .map(|&i| &laeufe[i])
            .find(|l| l.ketten_eltern.is_none())
            .map_or(zeile.wurzel.as_str(), |l| l.id.as_str());
        for i in zeile.laeufe {
            let lauf = &laeufe[i];
            let ziel = if lauf.ketten_eltern.is_some() {
                &lauf.id
            } else {
                spitze
            };
            ziele.insert(lauf.id.clone(), ziel.to_owned());
        }
    }
    Ok(ziele)
}

/// Berechnet die Verwaltungs-ID aller gelisteten Läufe aus demselben Cache-Snapshot.
/// Fehlerhafte Verwaltungsdaten dürfen keine irreführenden Aktionsziele ergeben.
pub(in crate::web) fn listen_wurzeln(
    daten: &Path,
    index: &crate::web::KettenIndex<'_>,
) -> Result<HashMap<String, String>, String> {
    let g = datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)).map_err(|f| f.1.to_owned())?;
    let meta = g.map(|g| g.conversations).unwrap_or_default();
    let knoten: Vec<_> = index
        .cache
        .iter()
        .map(|(id, lauf)| liste::Knoten {
            id,
            start: lauf.started_at.as_deref().unwrap_or(""),
            vorgaenger: index.folge_vorgaenger(id),
            kette: index.ketten_eltern(id),
        })
        .collect();
    let mut wurzeln = HashMap::with_capacity(knoten.len());
    for e in liste::gruppieren(&knoten, &meta).map_err(|f| f.1.to_owned())? {
        for i in e.laeufe {
            wurzeln.insert(knoten[i].id.to_owned(), e.wurzel.clone());
        }
    }
    Ok(wurzeln)
}

pub(super) fn eintrag_finden<'a>(eintraege: &'a [Eintrag], id: &str) -> Option<&'a Eintrag> {
    eintraege.iter().find(|e| e.wurzel == id)
}

pub(super) fn eintrag_laeuft(laeufe: &[LaufInfo], e: &Eintrag) -> bool {
    e.laeufe.iter().any(|&i| !laeufe[i].terminal)
}

pub(super) fn eintrag_zuletzt(laeufe: &[LaufInfo], e: &Eintrag) -> Option<OffsetDateTime> {
    e.laeufe.iter().filter_map(|&i| laeufe[i].letzte).max()
}

pub(super) fn ledger_oeffnen(daten: &Path) -> Ergebnis<SqliteLedger> {
    match crate::web::ledger_lesen(daten) {
        Ok(Some(l)) => Ok(l),
        Ok(None) => Err(Fehl::nicht_gefunden("Conversation not found")),
        Err(_) => Err(Fehl::intern("Could not read ledger")),
    }
}

pub(super) fn id_pruefen(id: &str) -> Ergebnis<RunId> {
    RunId::parse(id).map_err(|_| Fehl::eingabe("Invalid input: id"))
}

// ---------- Endgueltig loeschen ----------

/// Was `endgueltig_loeschen` entfernt hat (Zahlen, keine Pfade).
#[derive(Debug, Default, Serialize, PartialEq)]
pub(in crate::web) struct Entfernt {
    raw_files: usize,
    image_dirs: usize,
    session_files: usize,
    workcopies: usize,
    workcopies_kept: usize,
}

pub(super) fn loeschfehler() -> Fehl {
    Fehl::intern("Deletion incomplete. Please try again.")
}

/// Haelt den Ablageordner bis zum Unlink offen. Symlinks auf andere Ordner
/// sind kein Loeschziel. Fehlende Dateien und Ordner erlauben einen erneuten Versuch.
pub(super) fn ablage_oeffnen(pfad: &Path) -> Ergebnis<Option<OwnedFd>> {
    match open(
        pfad,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT) => Ok(None),
        Err(_) => Err(loeschfehler()),
    }
}

/// Nur einzelne Dateinamen aus validierten IDs oder direkt aus dem Verzeichnis.
pub(super) fn datei_entfernen(ordner: &OwnedFd, name: impl rustix::path::Arg) -> Ergebnis<usize> {
    match unlinkat(ordner, name, AtFlags::empty()) {
        Ok(()) => Ok(1),
        Err(Errno::NOENT) => Ok(0),
        Err(_) => Err(loeschfehler()),
    }
}

/// Alte Grabsteine koennen noch Klartext haben. Fuer sie nur Laeufe
/// beruecksichtigen, die beim Loeschen bereits abgeschlossen waren.
pub(super) fn klartext_entfernen(
    daten: &Path,
    laeufe: &[LaufInfo],
    e: &Eintrag,
    grabstein: Option<OffsetDateTime>,
) -> Ergebnis<usize> {
    let Some(fd) = ablage_oeffnen(&daten.join("roh-text"))? else {
        return Ok(0);
    };
    let mut anzahl = 0;
    for &i in &e.laeufe {
        let lauf = &laeufe[i];
        if grabstein.is_some_and(|bis| !lauf.terminal || lauf.letzte.is_none_or(|t| t > bis)) {
            continue;
        }
        let run = RunId::parse(&lauf.id).map_err(|_| loeschfehler())?;
        anzahl += datei_entfernen(&fd, format!("{}.jsonl", run.as_str()))?;
    }
    Ok(anzahl)
}

/// Entfernt die Rohdaten eines Gespraechs. Das Ledger bleibt (siehe Moduldoku). Arbeitskopien
/// nur, wenn kein anderer Lauf ausserhalb des Gespraechs ihren Schluessel teilt und sie
/// nachweislich keine offenen Aenderungen haben; sonst bleiben sie (`workcopies_kept`).
pub(super) fn endgueltig_loeschen(
    daten: &Path,
    laeufe: &[LaufInfo],
    e: &Eintrag,
) -> Ergebnis<Entfernt> {
    let mut aus = Entfernt {
        raw_files: klartext_entfernen(daten, laeufe, e, None)?,
        ..Entfernt::default()
    };
    let eigene: HashSet<usize> = e.laeufe.iter().copied().collect();
    let fremde_sitzungen: HashSet<&str> = laeufe
        .iter()
        .enumerate()
        .filter(|(i, _)| !eigene.contains(i))
        .filter_map(|(_, l)| l.sitzung.as_deref())
        .collect();
    let roh = ablage_oeffnen(&daten.join("roh"))?;
    let mut roh_namen = Vec::new();
    if let Some(fd) = &roh {
        for eintrag in Dir::read_from(fd).map_err(|_| loeschfehler())? {
            roh_namen.push(eintrag.map_err(|_| loeschfehler())?.file_name().to_owned());
        }
    }
    let mut sitzungen: HashSet<&str> = HashSet::new();
    for &i in &e.laeufe {
        let l = &laeufe[i];
        let run = RunId::parse(&l.id).map_err(|_| loeschfehler())?;
        if let Some(fd) = &roh {
            let vorsatz = format!("{}.", run.as_str());
            for name in roh_namen
                .iter()
                .filter(|n| n.to_bytes().starts_with(vorsatz.as_bytes()))
            {
                aus.raw_files += datei_entfernen(fd, name.as_c_str())?;
            }
        }
        let bilder = crate::bilder::lauf_ordner(daten, &run);
        match std::fs::remove_dir_all(&bilder) {
            Ok(()) => aus.image_dirs += 1,
            Err(f) if f.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(loeschfehler()),
        }
        if let Some(s) = l.sitzung.as_deref() {
            sitzungen.insert(s);
        }
    }
    for sitzung in sitzungen {
        if fremde_sitzungen.contains(sitzung) {
            continue;
        }
        if kalnor_workcopy::session_id_gueltig(sitzung)
            && let Some(fd) = ablage_oeffnen(&daten.join("sessions"))?
        {
            aus.session_files += datei_entfernen(&fd, format!("{sitzung}.json"))?;
        }
        if !kalnor_workcopy::arbeitskopie_id_gueltig(sitzung) {
            continue;
        }
        let wurzel = kalnor_workcopy::arbeitskopie::arbeitskopien_verzeichnis(daten).join(sitzung);
        if !wurzel.is_dir() {
            continue;
        }
        let basis = e
            .laeufe
            .iter()
            .map(|&i| &laeufe[i])
            .find(|l| l.sitzung.as_deref() == Some(sitzung))
            .and_then(|l| l.cwd.as_deref());
        let sauber = basis
            .and_then(|b| kalnor_workcopy::Arbeitskopie::oeffnen(daten, sitzung, Path::new(b)).ok())
            .and_then(|ak| ak.aenderungen().ok())
            .is_some_and(|a| {
                a.zusammenfassung.neu + a.zusammenfassung.geaendert + a.zusammenfassung.geloescht
                    == 0
            });
        if sauber && std::fs::remove_dir_all(&wurzel).is_ok() {
            aus.workcopies += 1;
        } else {
            aus.workcopies_kept += 1;
        }
    }
    Ok(aus)
}

/// Markiert als endgueltig geloescht und entfernt persoenliche Angaben der Metadaten.
pub(super) fn grabstein_setzen(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) {
    let m = g.conversations.entry(id.to_owned()).or_default();
    *m = Meta {
        purged_at: Some(zeit_text(jetzt)),
        trashed_at: m.trashed_at.take(),
        members: m.members.take(),
        ..Meta::default()
    };
}

// ---------- Fristen (Auto-Archiv, Papierkorb) ----------

/// Ergebnis eines Durchgangs; `jetzt` ist ein Parameter, damit Tests mit fester Zeit laufen.
#[derive(Debug, Default, PartialEq)]
pub(in crate::web) struct Durchgang {
    pub(super) archiviert: Vec<String>,
    pub(super) geloescht: Vec<String>,
}

pub(super) fn durchgang(
    daten: &Path,
    laeufe: &[LaufInfo],
    jetzt: OffsetDateTime,
) -> Ergebnis<Durchgang> {
    let mut fehler = None;
    let aus = gespraeche_aendern(daten, jetzt, |g| {
        let eintraege = eintraege_bauen(laeufe, &g.conversations)?;
        let mut aus = Durchgang::default();
        let archiv_tage = g.settings.auto_archive_days;
        let papier_tage = g.settings.trash_days;
        for e in &eintraege {
            let m = g.conversations.get(&e.wurzel).cloned().unwrap_or_default();
            if let Some(ts) = m.purged_at.as_deref() {
                if let Some(bis) = zeit_lesen(ts)
                    && let Err(f) = klartext_entfernen(daten, laeufe, e, Some(bis))
                {
                    fehler = Some(f);
                }
                continue;
            }
            if let Some(ts) = m.trashed_at.as_deref().and_then(zeit_lesen) {
                if papier_tage > 0
                    && jetzt - ts >= Duration::days(i64::from(papier_tage))
                    && !eintrag_laeuft(laeufe, e)
                {
                    // Erfolgreiche Loeschungen auch bei einem anderen defekten Eintrag speichern.
                    if let Err(f) = endgueltig_loeschen(daten, laeufe, e) {
                        fehler = Some(f);
                        continue;
                    }
                    grabstein_setzen(g, &e.wurzel, jetzt);
                    aus.geloescht.push(e.wurzel.clone());
                }
                continue;
            }
            if archiv_tage == 0 || m.archived_at.is_some() || m.pinned || eintrag_laeuft(laeufe, e)
            {
                continue;
            }
            let grenze = jetzt - Duration::days(i64::from(archiv_tage));
            let Some(zuletzt) = eintrag_zuletzt(laeufe, e) else {
                continue;
            };
            let baseline = zeit_lesen(&g.baseline);
            let gehalten = m.kept_at.as_deref().and_then(zeit_lesen);
            // Nichts, was erst nach der Grenze bewegt, wiederhergestellt oder gerade eingefuehrt wurde
            let jung = zuletzt > grenze
                || gehalten.is_some_and(|k| k > grenze)
                || baseline.is_some_and(|b| b > grenze);
            if jung {
                continue;
            }
            let mm = g.conversations.entry(e.wurzel.clone()).or_default();
            mm.archived_at = Some(zeit_text(jetzt));
            mm.archived_by = Some("auto".to_owned());
            mm.notice = true;
            aus.archiviert.push(e.wurzel.clone());
        }
        Ok(aus)
    })?;
    fehler.map_or(Ok(aus), Err)
}

// ---------- HTTP ----------
