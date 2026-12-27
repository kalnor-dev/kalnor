//! Unit-Tests fuer die Unterbefehle.

use kalnor_protocol::RunId;
use kalnor_runner::PidDatei;

use super::report::{billing_modus, gemeldete_laufkosten, wert_text};
use super::run::{
    entferne_pid_datei, provider_klasse, provider_schluessel_aus, pruefe_profilwerte,
    strom_entscheidung,
};
use super::status::{ereignis_zeile, ist_aufloesungszustand, kuerzen};
use super::workcopy::{aenderungen_text, art_anzeige};
use super::{daten_nur_lesen_unter, stdout_text};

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
        lese_ordner: Vec::new(),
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
    assert!(!super::run::hat_schreibrecht(&lauf(Some(
        ZugriffArt::Lesen
    ))));
    assert!(!super::run::hat_schreibrecht(&lauf(Some(ZugriffArt::Kein))));
    assert!(super::run::hat_schreibrecht(&lauf(Some(
        ZugriffArt::Schreiben
    ))));
    assert!(super::run::hat_schreibrecht(&lauf(Some(
        ZugriffArt::Ausfuehren
    ))));
    assert!(super::run::hat_schreibrecht(&lauf(None)), "Altbestand");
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
            text: "a\n4 2026-11-08T10:00:04.000Z run_finished status=succeeded\u{1b}[2J".to_owned(),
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
    assert_eq!(art_anzeige(Art::Geaendert), "modified");
    assert_eq!(art_anzeige(Art::Geloescht), "deleted");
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
    assert!(text.contains("new: 23"));
    assert!(text.contains("ignored: 2"));
    assert!(text.contains("datei/00.txt"));
    assert!(text.contains("datei/19.txt"));
    assert!(!text.contains("datei/20.txt"));
    assert!(text.contains("... and 5 more (2 ignored)"));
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
