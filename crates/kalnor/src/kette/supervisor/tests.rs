//! Unit-Tests fuer den Ketten-Supervisor.

use super::start::ABKUEHLUNG_STANDARD;
use super::*;
use kalnor_protocol::{FehlerKlasse, LaufFehler};

#[test]
fn budget_wird_ohne_gleitkomma_in_mikro_usd_geparst() {
    assert_eq!(budget_parsen("1").unwrap(), 1_000_000);
    assert_eq!(budget_parsen("0.5").unwrap(), 500_000);
    assert_eq!(budget_parsen("0.000001").unwrap(), 1);
    assert_eq!(budget_parsen("12.345678").unwrap(), 12_345_678);
    assert_eq!(budget_parsen(".25").unwrap(), 250_000);
    assert_eq!(budget_parsen("0").unwrap(), 0);
    for kaputt in [
        "",
        ".",
        "-1",
        "1e3",
        "1.0000001",
        "abc",
        "1,5",
        "1.2.3",
        "9999999999999",
    ] {
        assert!(budget_parsen(kaputt).is_err(), "{kaputt}");
    }
}

#[test]
fn fortschrittszeile_filtert_pruefdefinitionstext() {
    let zeile = fortschritt_zeile(
        "check: build\x1b[2J\x1b]52;c;ZXZpbA==\x07\u{9b}31m\u{202e}\nchain: erfunden\r",
    );
    assert!(
        !zeile.chars().any(|c| c.is_control() || c == '\u{202e}'),
        "{zeile:?}"
    );
    assert!(zeile.starts_with("chain: check: build"), "{zeile:?}");
    assert!(zeile.contains("\\nchain: erfunden"), "{zeile:?}");
}

#[test]
fn route_kennt_auto_und_fixed_mit_standard_auto() {
    assert_eq!(Route::default(), Route::Auto);
    assert_eq!(Route::parsen("auto"), Ok(Route::Auto));
    assert_eq!(Route::parsen("fixed"), Ok(Route::Fixed));
    assert!(Route::parsen("Auto").unwrap_err().contains("--route"));
}

#[test]
fn blockierte_entscheidung_im_lauf_endet_nach_dem_grund() {
    for grund in [
        "over_budget_usd",
        "over_budget_equiv",
        "no_reviewer_in_budget",
    ] {
        assert!(matches!(
            blockiert_ende("review", grund),
            KettenEnde::Timeout("budget", ref t) if t.contains(grund) && t.contains("review")
        ));
    }
    for grund in ["unknown_cost_usd", "unknown_cost_equiv"] {
        assert!(matches!(
            blockiert_ende("implement", grund),
            KettenEnde::Timeout("unknown_cost", _)
        ));
    }
    assert!(matches!(
        blockiert_ende("implement", "no_candidate"),
        KettenEnde::Fehler(ref t) if t.contains("kein geeigneter Eintrag")
    ));
}

#[test]
fn schrittnamen_sind_die_vertragswerte() {
    assert_eq!(schritt_name(KettenSchritt::Plan), "plan");
    assert_eq!(schritt_name(KettenSchritt::Repair), "repair");
}

#[test]
fn sperre_nach_rate_limited_haelt_mindestens_retry_after_und_abkuehlzeit() {
    let jetzt = Instant::now();
    let mut f = LaufFehler::neu(FehlerKlasse::RateLimited, "deepseek");
    f.retry_after_ms = Wert::Bekannt(120_000);
    // Retry-After 120 s gegen cooldown 60 s: das Maximum gilt.
    assert_eq!(
        sperr_ende(&f, Some(60_000), None, 1, jetzt),
        SperrBis::Zeit(jetzt + Duration::from_secs(120))
    );
    f.retry_after_ms = Wert::Bekannt(10_000);
    assert_eq!(
        sperr_ende(&f, Some(60_000), None, 1, jetzt),
        SperrBis::Zeit(jetzt + Duration::from_secs(60))
    );
    // Ohne Angabe in beiden: die Standardabkuehlzeit.
    f.retry_after_ms = Wert::Unbekannt;
    assert_eq!(
        sperr_ende(&f, None, None, 1, jetzt),
        SperrBis::Zeit(jetzt + ABKUEHLUNG_STANDARD)
    );
    // Die anderen Klassen.
    let k = |c| LaufFehler::neu(c, "x");
    assert_eq!(
        sperr_ende(&k(FehlerKlasse::Billing), None, None, 7, jetzt),
        SperrBis::Kettenende
    );
    assert_eq!(
        sperr_ende(&k(FehlerKlasse::Overloaded), None, None, 7, jetzt),
        SperrBis::Schritt(7)
    );
    assert_eq!(
        sperr_ende(&k(FehlerKlasse::QuotaWindow), None, None, 7, jetzt),
        SperrBis::Kettenende
    );
}

#[test]
fn mindest_rest_ist_fuenf_minuten_oder_ein_fuenftel_der_kettenzeit() {
    assert_eq!(
        mindest_rest_von(Duration::from_secs(600)),
        Duration::from_secs(300)
    );
    assert_eq!(
        mindest_rest_von(Duration::from_secs(1500)),
        Duration::from_secs(300)
    );
    assert_eq!(
        mindest_rest_von(Duration::from_secs(3600)),
        Duration::from_secs(720)
    );
}

#[test]
fn pre_review_gate_steuert_checkfix_statt_reviewer_bei_rotem_check() {
    // Full-Profil + roter Check -> zuerst CheckFix 1, dann CheckFix 2, dann Erschoepft
    // (kein Reviewer-LLM auf rotem Build!).
    assert_eq!(
        pre_review_gate(KettenProfil::Full, true, 0, MAX_CHECK_FIXES_STANDARD),
        PreReviewGate::CheckFix { versuch: 1 }
    );
    assert_eq!(
        pre_review_gate(KettenProfil::Full, true, 1, MAX_CHECK_FIXES_STANDARD),
        PreReviewGate::CheckFix { versuch: 2 }
    );
    assert_eq!(
        pre_review_gate(KettenProfil::Full, true, 2, MAX_CHECK_FIXES_STANDARD),
        PreReviewGate::Erschoepft
    );

    // Konfigurierbar: max_check_fixes = 0 -> bei rotem Check sofort Erschoepft ohne Reviewer.
    assert_eq!(
        pre_review_gate(KettenProfil::Full, true, 0, 0),
        PreReviewGate::Erschoepft
    );

    // Full-Profil + gruener Check -> unabhaengiger Reviewer darf laufen (auch nach CheckFix).
    assert_eq!(
        pre_review_gate(KettenProfil::Full, false, 0, MAX_CHECK_FIXES_STANDARD),
        PreReviewGate::WeiterZumReview
    );
    assert_eq!(
        pre_review_gate(KettenProfil::Full, false, 2, MAX_CHECK_FIXES_STANDARD),
        PreReviewGate::WeiterZumReview
    );

    // Fast-Profil (hat ohnehin keinen Reviewer-LLM) -> unveraendert WeiterZumReview.
    assert_eq!(
        pre_review_gate(KettenProfil::Fast, true, 0, MAX_CHECK_FIXES_STANDARD),
        PreReviewGate::WeiterZumReview
    );
}
